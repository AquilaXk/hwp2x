//! Clean-Room W3C Exclusive XML Canonicalization 1.0 (`Exc-C14N 1.0`).
//!
//! Implements the W3C Exclusive XML Canonicalization specification
//! (`http://www.w3.org/2001/10/xml-exc-c14n#` and
//! `http://www.w3.org/2001/10/xml-exc-c14n#WithComments`) for deterministic XML-DSig
//! digesting and HWPX package signing:
//!
//! - UTF-8 BOM stripping and XML 1.0 §2.11 line-ending normalization (`\r\n` / `\r` → `\n`)
//! - Removal of XML declaration (`<?xml ...?>`) and DOCTYPE
//! - Exclusive visibly-utilized namespace rendering (`xmlns` default first, then `xmlns:prefix`
//!   lexicographically by prefix) plus optional `InclusiveNamespaces PrefixList` (`#default` supported)
//! - Lexicographical attribute sorting by `(namespace_uri, local_name)` in Unicode code-point order
//! - Empty-element expansion (`<a/>` → `<a></a>`)
//! - Canonical entity & character-reference normalization (including CDATA → text conversion)
//! - Configurable comment strip / retain mode
//!
//! 100% WASM-safe, deterministic, zero `std::time`, zero `unsafe`.

use crate::error::{Hwp2xError, Result};
use crate::serializer::crypto_pro::hashes::{sha256_digest, sha512};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// W3C Exclusive XML Canonicalization 1.0 algorithm URI (without comments).
pub const URI_EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";

/// W3C Exclusive XML Canonicalization 1.0 algorithm URI (with comments).
pub const URI_EXC_C14N_WITH_COMMENTS: &str = "http://www.w3.org/2001/10/xml-exc-c14n#WithComments";

/// Reserved XML 1.0 namespace URI for the `xml:` prefix.
pub const XML_NAMESPACE_URI: &str = "http://www.w3.org/XML/1998/namespace";

/// Options controlling W3C Exclusive XML Canonicalization (`Exc-C14N 1.0`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcC14nOptions {
    /// Retain XML comments (`#WithComments` mode) instead of stripping them.
    pub with_comments: bool,
    /// W3C `InclusiveNamespaces PrefixList` entries (`"#default"` denotes the default namespace).
    pub inclusive_prefixes: Vec<String>,
}

impl ExcC14nOptions {
    /// Default Exc-C14N options (strip comments, no inclusive prefixes).
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable comment retention (`http://www.w3.org/2001/10/xml-exc-c14n#WithComments`).
    pub fn with_comments(mut self, retain: bool) -> Self {
        self.with_comments = retain;
        self
    }

    /// Configure `InclusiveNamespaces PrefixList` prefixes.
    pub fn with_inclusive_prefixes<I, S>(mut self, prefixes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.inclusive_prefixes = prefixes.into_iter().map(Into::into).collect();
        self
    }

    /// Return the W3C canonicalization algorithm URI matching `self.with_comments`.
    pub fn algorithm_uri(&self) -> &'static str {
        if self.with_comments {
            URI_EXC_C14N_WITH_COMMENTS
        } else {
            URI_EXC_C14N
        }
    }
}

/// Canonicalize an XML string using default W3C Exc-C14N 1.0 (comments stripped).
pub fn canonicalize_xml_exc_c14n(xml: &str) -> Result<String> {
    canonicalize_xml_exc_c14n_with_options(xml, &ExcC14nOptions::default())
}

/// Canonicalize UTF-8 XML bytes using W3C Exc-C14N 1.0 with explicit [`ExcC14nOptions`].
pub fn canonicalize_xml_exc_c14n_bytes(xml_bytes: &[u8], opts: &ExcC14nOptions) -> Result<Vec<u8>> {
    let xml = std::str::from_utf8(xml_bytes).map_err(|e| {
        Hwp2xError::InvalidFormat(format!("Exc-C14N input is not valid UTF-8: {e}"))
    })?;
    canonicalize_xml_exc_c14n_with_options(xml, opts).map(String::into_bytes)
}

/// Compute the SHA-256 digest of the Exc-C14N canonical form of an XML string.
pub fn exc_c14n_sha256(xml: &str, opts: &ExcC14nOptions) -> Result<[u8; 32]> {
    let canonical = canonicalize_xml_exc_c14n_with_options(xml, opts)?;
    Ok(sha256_digest(canonical.as_bytes()))
}

/// Compute the SHA-512 digest of the Exc-C14N canonical form of an XML string.
pub fn exc_c14n_sha512(xml: &str, opts: &ExcC14nOptions) -> Result<[u8; 64]> {
    let canonical = canonicalize_xml_exc_c14n_with_options(xml, opts)?;
    Ok(sha512(canonical.as_bytes()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DocPosition {
    Before,
    Inside,
    After,
}

#[derive(Debug, Clone)]
struct ElementFrame {
    qname: String,
    in_scope_ns: BTreeMap<String, String>,
    rendered_ns: BTreeMap<String, String>,
}

/// Canonicalize an XML document using W3C Exclusive XML Canonicalization 1.0.
pub fn canonicalize_xml_exc_c14n_with_options(xml: &str, opts: &ExcC14nOptions) -> Result<String> {
    let normalized = normalize_input_utf8_newlines(xml);

    // Precompute inclusive prefix set, mapping "#default" -> ""
    let inclusive_set: BTreeSet<String> = opts
        .inclusive_prefixes
        .iter()
        .map(|p| {
            if p == "#default" {
                String::new()
            } else {
                p.clone()
            }
        })
        .collect();

    let mut base_in_scope = BTreeMap::new();
    base_in_scope.insert(String::new(), String::new());
    base_in_scope.insert("xml".to_string(), XML_NAMESPACE_URI.to_string());

    let mut base_rendered = BTreeMap::new();
    base_rendered.insert(String::new(), String::new());
    base_rendered.insert("xml".to_string(), XML_NAMESPACE_URI.to_string());

    let mut stack: Vec<ElementFrame> = Vec::new();
    let mut pos = DocPosition::Before;
    let mut out = String::with_capacity(normalized.len());

    let mut reader = Reader::from_str(&normalized);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                if pos == DocPosition::After {
                    return Err(Hwp2xError::InvalidFormat(
                        "Exc-C14N error: multiple top-level XML root elements".to_string(),
                    ));
                }
                let parent_in_scope = stack
                    .last()
                    .map(|f| &f.in_scope_ns)
                    .unwrap_or(&base_in_scope);
                let parent_rendered = stack
                    .last()
                    .map(|f| &f.rendered_ns)
                    .unwrap_or(&base_rendered);

                let frame = render_start_tag(
                    e,
                    parent_in_scope,
                    parent_rendered,
                    &inclusive_set,
                    &mut out,
                )?;
                stack.push(frame);
                pos = DocPosition::Inside;
            }
            Ok(Event::Empty(ref e)) => {
                if pos == DocPosition::After {
                    return Err(Hwp2xError::InvalidFormat(
                        "Exc-C14N error: multiple top-level XML root elements".to_string(),
                    ));
                }
                let parent_in_scope = stack
                    .last()
                    .map(|f| &f.in_scope_ns)
                    .unwrap_or(&base_in_scope);
                let parent_rendered = stack
                    .last()
                    .map(|f| &f.rendered_ns)
                    .unwrap_or(&base_rendered);

                let frame = render_start_tag(
                    e,
                    parent_in_scope,
                    parent_rendered,
                    &inclusive_set,
                    &mut out,
                )?;
                // W3C C14N 1.0 §2.3: empty elements MUST be expanded into start/end tag pairs.
                out.push_str("</");
                out.push_str(&frame.qname);
                out.push('>');

                if stack.is_empty() {
                    pos = DocPosition::After;
                }
            }
            Ok(Event::End(ref e)) => {
                let raw_end_name = e.name();
                let end_qname = std::str::from_utf8(raw_end_name.as_ref()).map_err(|err| {
                    Hwp2xError::InvalidFormat(format!("Invalid UTF-8 end tag name: {err}"))
                })?;
                let Some(frame) = stack.pop() else {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "Exc-C14N error: unexpected closing tag '</{end_qname}>'"
                    )));
                };
                if frame.qname != end_qname {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "Exc-C14N error: mismatched closing tag '</{end_qname}>', expected '</{}>'",
                        frame.qname
                    )));
                }
                out.push_str("</");
                out.push_str(&frame.qname);
                out.push('>');
                if stack.is_empty() {
                    pos = DocPosition::After;
                }
            }
            Ok(Event::Text(ref e)) => {
                if pos == DocPosition::Inside {
                    let raw = std::str::from_utf8(e.as_ref()).map_err(|err| {
                        Hwp2xError::InvalidFormat(format!("Invalid UTF-8 text node: {err}"))
                    })?;
                    let unescaped = unescape_xml_entities(raw)?;
                    escape_c14n_text(&unescaped, &mut out);
                } else {
                    // Outside root element, only whitespace is valid XML; C14N omits it.
                    let raw = std::str::from_utf8(e.as_ref()).map_err(|err| {
                        Hwp2xError::InvalidFormat(format!("Invalid UTF-8 text node: {err}"))
                    })?;
                    if !raw.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r')) {
                        return Err(Hwp2xError::InvalidFormat(
                            "Exc-C14N error: non-whitespace character data outside root element"
                                .to_string(),
                        ));
                    }
                }
            }
            Ok(Event::CData(ref e)) => {
                if pos != DocPosition::Inside {
                    return Err(Hwp2xError::InvalidFormat(
                        "Exc-C14N error: CDATA section outside root element".to_string(),
                    ));
                }
                let raw = std::str::from_utf8(e.as_ref()).map_err(|err| {
                    Hwp2xError::InvalidFormat(format!("Invalid UTF-8 CDATA section: {err}"))
                })?;
                // C14N replaces CDATA sections with their character content using canonical escaping.
                escape_c14n_text(raw, &mut out);
            }
            Ok(Event::Comment(ref e)) => {
                if opts.with_comments {
                    let body = std::str::from_utf8(e.as_ref()).map_err(|err| {
                        Hwp2xError::InvalidFormat(format!("Invalid UTF-8 XML comment: {err}"))
                    })?;
                    if pos == DocPosition::After {
                        out.push('\n');
                    }
                    out.push_str("<!--");
                    out.push_str(body);
                    out.push_str("-->");
                    if pos == DocPosition::Before {
                        out.push('\n');
                    }
                }
            }
            Ok(Event::PI(ref e)) => {
                let raw = std::str::from_utf8(e.as_ref())
                    .map_err(|err| Hwp2xError::InvalidFormat(format!("Invalid UTF-8 PI: {err}")))?;
                if pos == DocPosition::After {
                    out.push('\n');
                }
                out.push_str("<?");
                out.push_str(raw);
                out.push_str("?>");
                if pos == DocPosition::Before {
                    out.push('\n');
                }
            }
            Ok(Event::Decl(_)) | Ok(Event::DocType(_)) => {
                // C14N 1.0 §1.1 omits XML declaration and DOCTYPE.
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Exc-C14N malformed XML: {err}"
                )));
            }
        }
        buf.clear();
    }

    if !stack.is_empty() {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Exc-C14N error: unclosed XML element '<{}>'",
            stack.last().map(|f| f.qname.as_str()).unwrap_or("")
        )));
    }
    if pos == DocPosition::Before {
        return Err(Hwp2xError::InvalidFormat(
            "Exc-C14N error: XML document contains no root element".to_string(),
        ));
    }

    Ok(out)
}

/// Strip leading UTF-8 BOM and normalize `\r\n` and standalone `\r` line breaks to `\n`.
fn normalize_input_utf8_newlines(xml: &str) -> String {
    let stripped = xml.strip_prefix('\u{FEFF}').unwrap_or(xml);
    let mut out = String::with_capacity(stripped.len());
    let mut chars = stripped.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

fn split_qname(qname: &str) -> (&str, &str) {
    match qname.split_once(':') {
        Some((prefix, local)) => (prefix, local),
        None => ("", qname),
    }
}

struct CanonicalAttr {
    ns_uri: String,
    local_name: String,
    qname: String,
    value: String,
}

fn render_start_tag(
    e: &BytesStart<'_>,
    parent_in_scope: &BTreeMap<String, String>,
    parent_rendered: &BTreeMap<String, String>,
    inclusive_prefixes: &BTreeSet<String>,
    out: &mut String,
) -> Result<ElementFrame> {
    let qname = std::str::from_utf8(e.name().as_ref())
        .map_err(|err| Hwp2xError::InvalidFormat(format!("Invalid UTF-8 element name: {err}")))?
        .to_string();

    let mut in_scope_ns = parent_in_scope.clone();
    let mut rendered_ns = parent_rendered.clone();

    // First pass: collect namespace declarations and raw non-namespace attributes.
    let mut raw_attrs: Vec<(String, String)> = Vec::new();
    for attr_res in e.attributes() {
        let attr = attr_res.map_err(|err| {
            Hwp2xError::InvalidFormat(format!("Malformed XML attribute on '<{qname}>': {err}"))
        })?;
        let key = std::str::from_utf8(attr.key.as_ref()).map_err(|err| {
            Hwp2xError::InvalidFormat(format!("Invalid UTF-8 attribute key: {err}"))
        })?;
        let raw_val = std::str::from_utf8(attr.value.as_ref()).map_err(|err| {
            Hwp2xError::InvalidFormat(format!("Invalid UTF-8 attribute value: {err}"))
        })?;
        let norm_val = unescape_xml_attr_value(raw_val)?;

        if key == "xmlns" {
            in_scope_ns.insert(String::new(), norm_val);
        } else if let Some(prefix) = key.strip_prefix("xmlns:") {
            if prefix.is_empty() {
                return Err(Hwp2xError::InvalidFormat(
                    "Exc-C14N error: empty prefix in 'xmlns:' declaration".to_string(),
                ));
            }
            in_scope_ns.insert(prefix.to_string(), norm_val);
        } else {
            raw_attrs.push((key.to_string(), norm_val));
        }
    }

    // Determine visibly utilized prefixes (element prefix + prefixed attribute prefixes + inclusive list).
    let (elem_prefix, _) = split_qname(&qname);
    if !elem_prefix.is_empty() && !in_scope_ns.contains_key(elem_prefix) {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Exc-C14N error: unbound namespace prefix '{elem_prefix}' on element '<{qname}>'"
        )));
    }

    let mut utilized_prefixes: BTreeSet<String> = BTreeSet::new();
    utilized_prefixes.insert(elem_prefix.to_string());

    // Resolve non-namespace attributes against in_scope_ns and detect duplicates.
    let mut resolved_attrs: Vec<CanonicalAttr> = Vec::with_capacity(raw_attrs.len());
    let mut seen_attr_keys: BTreeSet<(String, String)> = BTreeSet::new();

    for (attr_qname, attr_value) in raw_attrs {
        let (attr_prefix, attr_local) = split_qname(&attr_qname);
        let ns_uri = if attr_prefix.is_empty() {
            // Unprefixed attributes do NOT inherit the default namespace per XML Namespaces 1.0.
            String::new()
        } else {
            let Some(uri) = in_scope_ns.get(attr_prefix) else {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Exc-C14N error: unbound namespace prefix '{attr_prefix}' on attribute '{attr_qname}'"
                )));
            };
            utilized_prefixes.insert(attr_prefix.to_string());
            uri.clone()
        };

        let dedup_key = (ns_uri.clone(), attr_local.to_string());
        if !seen_attr_keys.insert(dedup_key) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Exc-C14N error: duplicate expanded attribute '{{{ns_uri}}}{attr_local}' on '<{qname}>'"
            )));
        }

        resolved_attrs.push(CanonicalAttr {
            ns_uri,
            local_name: attr_local.to_string(),
            qname: attr_qname,
            value: attr_value,
        });
    }

    // Add InclusiveNamespaces PrefixList prefixes that are bound in scope.
    for inc_prefix in inclusive_prefixes {
        if in_scope_ns.contains_key(inc_prefix) {
            utilized_prefixes.insert(inc_prefix.clone());
        }
    }

    // Decide which namespace declarations to emit on this element.
    // BTreeSet yields "" first (default namespace), followed by prefixes in lexicographical order.
    let mut emit_ns: Vec<(String, String)> = Vec::new();
    for prefix in utilized_prefixes {
        if prefix == "xml" {
            continue;
        }
        let current_uri = in_scope_ns.get(&prefix).map(String::as_str).unwrap_or("");
        let prev_uri = rendered_ns.get(&prefix).map(String::as_str).unwrap_or("");
        if current_uri != prev_uri {
            emit_ns.push((prefix.clone(), current_uri.to_string()));
            rendered_ns.insert(prefix, current_uri.to_string());
        }
    }

    // Sort attributes lexicographically by (namespace_uri, local_name).
    resolved_attrs.sort_by(|a, b| {
        a.ns_uri
            .as_bytes()
            .cmp(b.ns_uri.as_bytes())
            .then_with(|| a.local_name.as_bytes().cmp(b.local_name.as_bytes()))
    });

    // Emit canonical start tag.
    out.push('<');
    out.push_str(&qname);

    for (prefix, uri) in emit_ns {
        if prefix.is_empty() {
            out.push_str(" xmlns=\"");
        } else {
            out.push_str(" xmlns:");
            out.push_str(&prefix);
            out.push_str("=\"");
        }
        escape_c14n_attr(&uri, out);
        out.push('"');
    }

    for attr in resolved_attrs {
        out.push(' ');
        out.push_str(&attr.qname);
        out.push_str("=\"");
        escape_c14n_attr(&attr.value, out);
        out.push('"');
    }

    out.push('>');

    Ok(ElementFrame {
        qname,
        in_scope_ns,
        rendered_ns,
    })
}

/// Normalize literal XML attribute whitespace (`\t`, `\n`, `\r` -> `' '`) per XML 1.0 §3.3.3,
/// then decode entity and numeric character references (preserving `&#x9;`, `&#xA;`, `&#xD;`).
fn unescape_xml_attr_value(raw: &str) -> Result<String> {
    let mut normalized = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\t' | '\n' | '\r' => normalized.push(' '),
            other => normalized.push(other),
        }
    }
    unescape_xml_entities(&normalized)
}

/// Decode standard XML predefined entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`)
/// and decimal/hexadecimal numeric character references (`&#...;`, `&#x...;`).
fn unescape_xml_entities(input: &str) -> Result<String> {
    if !input.contains('&') {
        return Ok(input.to_string());
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        let Some(semi_idx) = after_amp.find(';') else {
            return Err(Hwp2xError::InvalidFormat(
                "Exc-C14N error: unterminated XML entity reference".to_string(),
            ));
        };
        let entity = &after_amp[..semi_idx];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                let Some(num) = entity.strip_prefix('#') else {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "Exc-C14N error: unsupported XML entity '&{entity};'"
                    )));
                };
                let code =
                    if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                        u32::from_str_radix(hex, 16).map_err(|_| {
                            Hwp2xError::InvalidFormat(format!(
                                "Exc-C14N error: invalid hex character reference '&{entity};'"
                            ))
                        })?
                    } else {
                        num.parse::<u32>().map_err(|_| {
                            Hwp2xError::InvalidFormat(format!(
                                "Exc-C14N error: invalid decimal character reference '&{entity};'"
                            ))
                        })?
                    };
                let ch = char::from_u32(code).ok_or_else(|| {
                    Hwp2xError::InvalidFormat(format!(
                        "Exc-C14N error: invalid Unicode scalar value U+{code:04X}"
                    ))
                })?;
                out.push(ch);
            }
        }
        rest = &after_amp[semi_idx + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// W3C C14N 1.0 §2.3 text-node escaping: `&`, `<`, `>`, and `\r` (`&#xD;`).
fn escape_c14n_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            other => out.push(other),
        }
    }
}

/// W3C C14N 1.0 §2.3 attribute-value escaping: `&`, `<`, `"`, `\t`, `\n`, `\r`.
fn escape_c14n_attr(val: &str, out: &mut String) {
    for ch in val.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            other => out.push(other),
        }
    }
}
