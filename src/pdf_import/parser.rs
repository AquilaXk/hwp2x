//! Clean-room PDF 1.4–1.7 (and 2.0 header-tolerant) object graph, lexer, XRef/XRef-stream,
//! `/ObjStm`, decryption integration, and page tree parser (ISO 32000-1 §7.3–§7.7).

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::crypto::PdfSecurityHandler;
use std::collections::{BTreeMap, HashMap, HashSet};

// Backward-compatible re-exports for callers importing from `pdf_import::parser`.
pub use crate::pdf_import::cmap::{
    FontBaseEncoding, PdfFontInfo, ToUnicodeCMap, decode_pdf_text_string,
};
pub use crate::pdf_import::filters::{decode_ascii_hex, decode_ascii85, decode_stream_bytes};

/// Parsed PDF 1.4–1.7 object value (ISO 32000-1 §7.3).
#[derive(Debug, Clone, PartialEq)]
pub enum PdfObj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(String),
    String(Vec<u8>),
    Array(Vec<PdfObj>),
    Dict(BTreeMap<String, PdfObj>),
    Stream {
        dict: BTreeMap<String, PdfObj>,
        data: Vec<u8>,
    },
    Ref(u32, u16),
}

impl PdfObj {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(v) => Some(*v as f64),
            Self::Real(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::String(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[PdfObj]> {
        match self {
            Self::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&BTreeMap<String, PdfObj>> {
        match self {
            Self::Dict(d) | Self::Stream { dict: d, .. } => Some(d),
            _ => None,
        }
    }

    pub fn as_ref(&self) -> Option<(u32, u16)> {
        match self {
            Self::Ref(n, g) => Some((*n, *g)),
            _ => None,
        }
    }
}

/// Basic metadata extracted from the PDF `/Info` dictionary.
#[derive(Debug, Clone, Default)]
pub struct PdfMetadata {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
}

/// Extracted page specification ready for content stream interpretation.
#[derive(Debug, Clone)]
pub struct PdfPageSpec {
    pub page_index: usize,
    pub media_box: [f64; 4],
    pub rotate: i32,
    pub resources: BTreeMap<String, PdfObj>,
    pub content_streams: Vec<Vec<u8>>,
}

/// Parsed PDF 1.4–1.7 document container.
#[derive(Debug, Clone)]
pub struct PdfDocument {
    pub objects: BTreeMap<u32, PdfObj>,
    pub generations: HashMap<u32, u16>,
    pub trailer: BTreeMap<String, PdfObj>,
    pub max_stream_bytes: usize,
    pub decrypted: bool,
}

impl PdfDocument {
    /// Parse a PDF byte buffer with bounded resource limits (attempting empty password if encrypted).
    pub fn parse(bytes: &[u8], resources: &PdfResourceProfile) -> Result<Self> {
        Self::parse_with_password(bytes, resources, None)
    }

    /// Parse a PDF byte buffer with bounded resource limits and optional user/owner password.
    pub fn parse_with_password(
        bytes: &[u8],
        resources: &PdfResourceProfile,
        password: Option<&str>,
    ) -> Result<Self> {
        let header_window = &bytes[..bytes.len().min(1024)];
        if find_subslice(header_window, b"%PDF-").is_none() {
            return Err(Hwp2xError::InvalidFormat(
                "Input is not a PDF file (missing %PDF- header)".to_string(),
            ));
        }

        let mut doc = Self {
            objects: BTreeMap::new(),
            generations: HashMap::new(),
            trailer: BTreeMap::new(),
            max_stream_bytes: resources.max_stream_bytes,
            decrypted: false,
        };

        // 1. Parse classic xref tables and/or PDF 1.5+ /XRef streams along /Prev + /XRefStm chains.
        let mut xref_offsets: BTreeMap<u32, (usize, u16)> = BTreeMap::new();
        let mut seen_ids: HashSet<u32> = HashSet::new();
        let mut objstm_entries: Vec<(u32, u32, usize)> = Vec::new();
        if let Some(startxref_pos) = find_startxref(bytes) {
            let mut visited_xrefs = HashSet::new();
            let mut pending_xrefs = vec![startxref_pos];
            let mut hops = 0usize;
            while let Some(pos) = pending_xrefs.pop() {
                if hops >= 32 || !visited_xrefs.insert(pos) || pos >= bytes.len() {
                    continue;
                }
                hops += 1;
                if let Some((trailer_dict, prev_pos, xrefstm_pos)) = parse_xref_at(
                    bytes,
                    pos,
                    resources,
                    &mut seen_ids,
                    &mut xref_offsets,
                    &mut objstm_entries,
                )? {
                    for (k, v) in trailer_dict {
                        doc.trailer.entry(k).or_insert(v);
                    }
                    // Process /XRefStm before older /Prev so newer hybrid entries take precedence.
                    if let Some(prev) = prev_pos {
                        pending_xrefs.push(prev);
                    }
                    if let Some(xstm) = xrefstm_pos {
                        pending_xrefs.push(xstm);
                    }
                }
            }
        }

        // Load uncompressed indirect objects indexed by xref offsets.
        for (&obj_num, &(offset, xref_gen)) in &xref_offsets {
            if doc.objects.len() >= resources.max_objects {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "PDF exceeds maximum object limit ({})",
                    resources.max_objects
                )));
            }
            if offset < bytes.len()
                && let Some((parsed_num, parsed_gen, obj)) =
                    parse_indirect_object_at(bytes, offset, resources.max_stream_bytes)?
            {
                let key = if parsed_num > 0 { parsed_num } else { obj_num };
                doc.objects.insert(key, obj);
                doc.generations
                    .insert(key, if parsed_num > 0 { parsed_gen } else { xref_gen });
            }
        }

        // 2. Fallback / supplement via full-file object scan (handles damaged xref or missing /Root).
        if doc.objects.is_empty() || !doc.trailer.contains_key("Root") {
            scan_all_indirect_objects(
                bytes,
                resources,
                &mut doc.objects,
                &mut doc.generations,
                &mut doc.trailer,
            )?;
        }

        // 3. Authenticate and decrypt all encrypted objects BEFORE unpacking `/ObjStm` streams.
        if let Some(enc_ref) = doc.trailer.get("Encrypt").cloned() {
            let encrypt_obj_id = enc_ref.as_ref().map(|(n, _)| n);
            let encrypt_dict = doc
                .resolve(&enc_ref)
                .and_then(PdfObj::as_dict)
                .cloned()
                .ok_or_else(|| {
                    Hwp2xError::Unsupported(
                        "Encrypted PDF /Encrypt reference cannot be resolved".to_string(),
                    )
                })?;

            let handler = PdfSecurityHandler::authenticate(&doc, &encrypt_dict, password)?;
            let ids: Vec<u32> = doc.objects.keys().copied().collect();
            for obj_num in ids {
                if Some(obj_num) == encrypt_obj_id {
                    continue;
                }
                let gen_num = doc.generations.get(&obj_num).copied().unwrap_or(0);
                if let Some(obj) = doc.objects.get_mut(&obj_num) {
                    handler.decrypt_object(obj_num, gen_num, obj);
                }
            }
            doc.decrypted = true;
        }

        // 4. Unpack all PDF 1.5+ compressed object streams (`/Type /ObjStm`).
        // Collect both those referenced by /XRef type-2 entries AND any /Type /ObjStm objects found.
        let mut stm_ids: Vec<u32> = objstm_entries.iter().map(|(_, s, _)| *s).collect();
        for (&id, obj) in &doc.objects {
            if let PdfObj::Stream { dict, .. } = obj
                && dict.get("Type").and_then(PdfObj::as_name) == Some("ObjStm")
            {
                stm_ids.push(id);
            }
        }
        stm_ids.sort_unstable();
        stm_ids.dedup();

        let mut unpacked_stms: HashSet<u32> = HashSet::new();
        let mut idx = 0usize;
        while idx < stm_ids.len() {
            let stm_id = stm_ids[idx];
            idx += 1;
            if !unpacked_stms.insert(stm_id) {
                continue;
            }
            if let Some(stm_obj) = doc.objects.get(&stm_id).cloned() {
                // Follow optional `/Extends` reference on ObjStm.
                if let Some(ext_id) = stm_obj
                    .as_dict()
                    .and_then(|d| d.get("Extends"))
                    .and_then(PdfObj::as_ref)
                    .map(|(n, _)| n)
                {
                    stm_ids.push(ext_id);
                }
                if let Ok(unpacked) = doc.unpack_object_stream(&stm_obj, resources) {
                    for (n, o) in unpacked {
                        if doc.objects.len() >= resources.max_objects {
                            break;
                        }
                        // Uncompressed / newer top-level objects take precedence over ObjStm entries.
                        doc.objects.entry(n).or_insert(o);
                        doc.generations.entry(n).or_insert(0);
                    }
                }
            }
        }

        // 5. If still no /Root in trailer, locate a /Type /Catalog object directly.
        if !doc.trailer.contains_key("Root") {
            let catalog_id = doc.objects.iter().find_map(|(&id, obj)| {
                let d = obj.as_dict()?;
                if d.get("Type").and_then(PdfObj::as_name) == Some("Catalog") {
                    Some(id)
                } else {
                    None
                }
            });
            if let Some(cid) = catalog_id {
                doc.trailer.insert("Root".to_string(), PdfObj::Ref(cid, 0));
            }
        }

        if doc.objects.is_empty() && !doc.is_encrypted() {
            return Err(Hwp2xError::InvalidFormat(
                "PDF contains no readable indirect objects".to_string(),
            ));
        }

        Ok(doc)
    }

    pub fn is_encrypted(&self) -> bool {
        self.trailer.contains_key("Encrypt")
    }

    pub fn get_obj(&self, num: u32) -> Option<&PdfObj> {
        self.objects.get(&num)
    }

    pub fn resolve<'a>(&'a self, mut obj: &'a PdfObj) -> Option<&'a PdfObj> {
        for _ in 0..32 {
            match obj {
                PdfObj::Ref(num, _) => {
                    obj = self.objects.get(num)?;
                }
                other => return Some(other),
            }
        }
        None
    }

    /// Decode a PDF stream object's payload applying all `/Filter` stages safely.
    pub fn decode_stream_obj(&self, obj: &PdfObj) -> Result<Vec<u8>> {
        let Some(resolved) = self.resolve(obj) else {
            return Err(Hwp2xError::InvalidFormat(
                "Unresolvable stream object reference".to_string(),
            ));
        };
        let PdfObj::Stream { dict, data } = resolved else {
            return Err(Hwp2xError::InvalidFormat(
                "Expected PDF stream object".to_string(),
            ));
        };
        decode_stream_bytes(dict, data, self, self.max_stream_bytes)
    }

    /// Extract document metadata from `/Info` dictionary if present.
    pub fn metadata(&self) -> PdfMetadata {
        let Some(info_ref) = self.trailer.get("Info") else {
            return PdfMetadata::default();
        };
        let Some(info_dict) = self.resolve(info_ref).and_then(PdfObj::as_dict) else {
            return PdfMetadata::default();
        };
        let get_str = |key: &str| -> String {
            info_dict
                .get(key)
                .and_then(|v| self.resolve(v))
                .and_then(PdfObj::as_bytes)
                .map(decode_pdf_text_string)
                .unwrap_or_default()
        };
        PdfMetadata {
            title: get_str("Title"),
            author: get_str("Author"),
            subject: get_str("Subject"),
            keywords: get_str("Keywords"),
        }
    }

    /// Walk `/Catalog -> /Pages -> /Kids` to collect up to `max_pages` pages with inherited attributes.
    pub fn pages(&self, max_pages: usize) -> Result<Vec<PdfPageSpec>> {
        self.pages_in_range(max_pages, None)
    }

    /// Walk `/Catalog -> /Pages -> /Kids` collecting pages within optional 0-based inclusive
    /// `page_range = Some((start_idx, end_idx))`, capped at `max_pages`.
    pub fn pages_in_range(
        &self,
        max_pages: usize,
        page_range: Option<(usize, usize)>,
    ) -> Result<Vec<PdfPageSpec>> {
        let Some(root_ref) = self.trailer.get("Root") else {
            return Err(Hwp2xError::InvalidFormat(
                "PDF trailer missing /Root catalog".to_string(),
            ));
        };
        let Some(catalog) = self.resolve(root_ref).and_then(PdfObj::as_dict) else {
            return Err(Hwp2xError::InvalidFormat(
                "PDF /Root does not resolve to a Catalog dictionary".to_string(),
            ));
        };
        let Some(pages_ref) = catalog.get("Pages") else {
            return Err(Hwp2xError::InvalidFormat(
                "PDF Catalog missing /Pages entry".to_string(),
            ));
        };

        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let inherited = InheritedPageAttrs::default();
        let mut cursor_index = 0usize;
        self.collect_pages(
            pages_ref,
            &inherited,
            max_pages,
            page_range,
            &mut cursor_index,
            &mut visited,
            &mut out,
        )?;
        Ok(out)
    }

    /// Count total pages in the PDF page tree (even if exceeding `max_pages`).
    pub fn total_page_count(&self) -> usize {
        let Some(root_ref) = self.trailer.get("Root") else {
            return 0;
        };
        let Some(catalog) = self.resolve(root_ref).and_then(PdfObj::as_dict) else {
            return 0;
        };
        let Some(pages_ref) = catalog.get("Pages") else {
            return 0;
        };
        if let Some(pages_dict) = self.resolve(pages_ref).and_then(PdfObj::as_dict)
            && let Some(count) = pages_dict
                .get("Count")
                .and_then(|v| self.resolve(v))
                .and_then(PdfObj::as_i64)
            && count > 0
        {
            return count as usize;
        }
        0
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_pages(
        &self,
        node_ref: &PdfObj,
        inherited: &InheritedPageAttrs,
        max_pages: usize,
        page_range: Option<(usize, usize)>,
        cursor_index: &mut usize,
        visited: &mut HashSet<u32>,
        out: &mut Vec<PdfPageSpec>,
    ) -> Result<()> {
        if out.len() >= max_pages {
            return Ok(());
        }
        if let Some((_, end_idx)) = page_range
            && *cursor_index > end_idx
        {
            return Ok(());
        }
        if let Some((num, _)) = node_ref.as_ref()
            && !visited.insert(num)
        {
            return Ok(());
        }
        let Some(dict) = self.resolve(node_ref).and_then(PdfObj::as_dict) else {
            return Ok(());
        };

        let mut attrs = inherited.clone();
        if let Some(mb) = self.extract_rect(dict.get("MediaBox")) {
            attrs.media_box = Some(mb);
        }
        if let Some(cb) = self.extract_rect(dict.get("CropBox")) {
            attrs.crop_box = Some(cb);
        }
        if let Some(rot) = dict
            .get("Rotate")
            .and_then(|v| self.resolve(v))
            .and_then(PdfObj::as_i64)
        {
            attrs.rotate = rot as i32;
        }
        if let Some(res_dict) = dict
            .get("Resources")
            .and_then(|v| self.resolve(v))
            .and_then(PdfObj::as_dict)
        {
            attrs.resources = self.merge_resources(&attrs.resources, res_dict);
        }

        let node_type = dict.get("Type").and_then(PdfObj::as_name);
        let has_kids = dict.contains_key("Kids");

        if node_type == Some("Pages") || (node_type != Some("Page") && has_kids) {
            if let Some(kids) = dict
                .get("Kids")
                .and_then(|v| self.resolve(v))
                .and_then(PdfObj::as_array)
            {
                for kid in kids {
                    if out.len() >= max_pages {
                        break;
                    }
                    if let Some((_, end_idx)) = page_range
                        && *cursor_index > end_idx
                    {
                        break;
                    }
                    self.collect_pages(
                        kid,
                        &attrs,
                        max_pages,
                        page_range,
                        cursor_index,
                        visited,
                        out,
                    )?;
                }
            }
        } else {
            let page_index = *cursor_index;
            *cursor_index += 1;

            let in_range = match page_range {
                Some((start_idx, end_idx)) => page_index >= start_idx && page_index <= end_idx,
                None => true,
            };
            if !in_range {
                return Ok(());
            }

            let media_box = attrs
                .crop_box
                .or(attrs.media_box)
                .unwrap_or([0.0, 0.0, 595.28, 841.89]);
            let mut content_streams = Vec::new();
            if let Some(contents) = dict.get("Contents")
                && let Some(resolved) = self.resolve(contents)
            {
                match resolved {
                    PdfObj::Stream { .. } => {
                        if let Ok(decoded) = self.decode_stream_obj(resolved) {
                            content_streams.push(decoded);
                        }
                    }
                    PdfObj::Array(arr) => {
                        for item in arr {
                            if let Ok(decoded) = self.decode_stream_obj(item) {
                                content_streams.push(decoded);
                            }
                        }
                    }
                    _ => {}
                }
            }
            out.push(PdfPageSpec {
                page_index,
                media_box,
                rotate: attrs.rotate,
                resources: attrs.resources,
                content_streams,
            });
        }
        Ok(())
    }

    fn merge_resources(
        &self,
        parent: &BTreeMap<String, PdfObj>,
        child: &BTreeMap<String, PdfObj>,
    ) -> BTreeMap<String, PdfObj> {
        let mut merged = parent.clone();
        for (k, v) in child {
            let parent_dict = merged
                .get(k)
                .and_then(|pv| self.resolve(pv))
                .and_then(PdfObj::as_dict);
            let child_dict = self.resolve(v).and_then(PdfObj::as_dict);
            if let (Some(pd), Some(cd)) = (parent_dict, child_dict) {
                let mut sub = pd.clone();
                for (sk, sv) in cd {
                    sub.insert(sk.clone(), sv.clone());
                }
                merged.insert(k.clone(), PdfObj::Dict(sub));
            } else {
                merged.insert(k.clone(), v.clone());
            }
        }
        merged
    }

    pub fn extract_rect(&self, obj: Option<&PdfObj>) -> Option<[f64; 4]> {
        let arr = obj
            .and_then(|v| self.resolve(v))
            .and_then(PdfObj::as_array)?;
        if arr.len() < 4 {
            return None;
        }
        let x0 = self.resolve(&arr[0]).and_then(PdfObj::as_f64)?;
        let y0 = self.resolve(&arr[1]).and_then(PdfObj::as_f64)?;
        let x1 = self.resolve(&arr[2]).and_then(PdfObj::as_f64)?;
        let y1 = self.resolve(&arr[3]).and_then(PdfObj::as_f64)?;
        Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
    }

    /// Resolve a `/Font` dictionary into `PdfFontInfo` (delegates to `cmap::load_font_info`).
    pub fn load_font_info(&self, font_obj: &PdfObj) -> PdfFontInfo {
        crate::pdf_import::cmap::load_font_info(self, font_obj)
    }

    fn unpack_object_stream(
        &self,
        stm_obj: &PdfObj,
        resources: &PdfResourceProfile,
    ) -> Result<Vec<(u32, PdfObj)>> {
        let Some(dict) = stm_obj.as_dict() else {
            return Ok(Vec::new());
        };
        if dict.get("Type").and_then(PdfObj::as_name) != Some("ObjStm") {
            return Ok(Vec::new());
        }
        let n = dict
            .get("N")
            .and_then(|v| self.resolve(v))
            .and_then(PdfObj::as_i64)
            .unwrap_or(0)
            .max(0) as usize;
        let first = dict
            .get("First")
            .and_then(|v| self.resolve(v))
            .and_then(PdfObj::as_i64)
            .unwrap_or(0)
            .max(0) as usize;
        let decoded = self.decode_stream_obj(stm_obj)?;
        if first > decoded.len() {
            return Ok(Vec::new());
        }

        let mut header_lex = PdfLexer::new(&decoded[..first], resources.max_stream_bytes);
        let mut pairs = Vec::with_capacity(n.min(4096));
        for _ in 0..n.min(resources.max_objects) {
            let Some(PdfObj::Int(obj_num)) = header_lex.next_obj_inner(false).ok().flatten() else {
                break;
            };
            let Some(PdfObj::Int(rel_off)) = header_lex.next_obj_inner(false).ok().flatten() else {
                break;
            };
            if obj_num > 0 && rel_off >= 0 {
                pairs.push((obj_num as u32, first.saturating_add(rel_off as usize)));
            }
        }

        let mut out = Vec::with_capacity(pairs.len());
        for (obj_num, abs_off) in pairs {
            if abs_off < decoded.len() {
                let mut lex = PdfLexer::new_at(&decoded, abs_off, resources.max_stream_bytes);
                if let Ok(Some(obj)) = lex.next_obj() {
                    out.push((obj_num, obj));
                }
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default)]
struct InheritedPageAttrs {
    media_box: Option<[f64; 4]>,
    crop_box: Option<[f64; 4]>,
    rotate: i32,
    resources: BTreeMap<String, PdfObj>,
}

/// Recursive-descent lexer/parser for PDF objects and content stream tokens.
pub struct PdfLexer<'a> {
    data: &'a [u8],
    pos: usize,
    max_stream_bytes: usize,
    depth: usize,
}

impl<'a> PdfLexer<'a> {
    pub fn new(data: &'a [u8], max_stream_bytes: usize) -> Self {
        Self {
            data,
            pos: 0,
            max_stream_bytes,
            depth: 0,
        }
    }

    pub fn new_at(data: &'a [u8], pos: usize, max_stream_bytes: usize) -> Self {
        Self {
            data,
            pos: pos.min(data.len()),
            max_stream_bytes,
            depth: 0,
        }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn skip_ws_and_comments(&mut self) {
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_pdf_ws(b) {
                self.pos += 1;
            } else if b == b'%' {
                self.pos += 1;
                while self.pos < self.data.len()
                    && self.data[self.pos] != b'\n'
                    && self.data[self.pos] != b'\r'
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    pub fn peek_byte(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    /// Read next raw keyword / operator token (for content streams and keywords like `endobj`).
    pub fn next_keyword(&mut self) -> Option<String> {
        self.skip_ws_and_comments();
        let start = self.pos;
        while self.pos < self.data.len()
            && !is_pdf_ws(self.data[self.pos])
            && !is_pdf_delim(self.data[self.pos])
        {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        Some(String::from_utf8_lossy(&self.data[start..self.pos]).into_owned())
    }

    /// Parse the next PDF object value (including `N G R` indirect references and `<<>> stream`).
    pub fn next_obj(&mut self) -> Result<Option<PdfObj>> {
        self.next_obj_inner(true)
    }

    /// Parse the next PDF operand in a content stream (does not coalesce `N G R`).
    pub fn next_content_operand(&mut self) -> Result<Option<PdfObj>> {
        self.next_obj_inner(false)
    }

    fn next_obj_inner(&mut self, allow_refs: bool) -> Result<Option<PdfObj>> {
        self.skip_ws_and_comments();
        if self.pos >= self.data.len() {
            return Ok(None);
        }
        if self.depth > 64 {
            return Err(Hwp2xError::InvalidFormat(
                "PDF object nesting depth exceeded".to_string(),
            ));
        }

        let b = self.data[self.pos];
        match b {
            b'/' => Ok(Some(PdfObj::Name(self.read_name()))),
            b'(' => Ok(Some(PdfObj::String(self.read_literal_string()))),
            b'<' => {
                if self.data.get(self.pos + 1) == Some(&b'<') {
                    let dict = self.read_dict(allow_refs)?;
                    if allow_refs {
                        let save = self.pos;
                        self.skip_ws_and_comments();
                        if self.starts_with(b"stream")
                            && self
                                .data
                                .get(self.pos + 6)
                                .is_some_and(|&c| c == b'\r' || c == b'\n')
                        {
                            self.pos += 6;
                            let stream_data = self.read_stream_body(&dict)?;
                            return Ok(Some(PdfObj::Stream {
                                dict,
                                data: stream_data,
                            }));
                        }
                        self.pos = save;
                    }
                    Ok(Some(PdfObj::Dict(dict)))
                } else {
                    Ok(Some(PdfObj::String(self.read_hex_string())))
                }
            }
            b'[' => Ok(Some(PdfObj::Array(self.read_array(allow_refs)?))),
            b']' | b'>' => Ok(None),
            _ => {
                let save = self.pos;
                let Some(tok) = self.next_keyword() else {
                    return Ok(None);
                };
                match tok.as_str() {
                    "null" => Ok(Some(PdfObj::Null)),
                    "true" => Ok(Some(PdfObj::Bool(true))),
                    "false" => Ok(Some(PdfObj::Bool(false))),
                    _ => {
                        if let Ok(iv) = tok.parse::<i64>() {
                            if allow_refs && iv >= 0 {
                                let after_first = self.pos;
                                if let Some(gen_tok) = self.next_keyword()
                                    && let Ok(gv) = gen_tok.parse::<u16>()
                                    && self.next_keyword().as_deref() == Some("R")
                                {
                                    return Ok(Some(PdfObj::Ref(iv as u32, gv)));
                                }
                                self.pos = after_first;
                            }
                            return Ok(Some(PdfObj::Int(iv)));
                        }
                        if let Ok(fv) = tok.parse::<f64>()
                            && fv.is_finite()
                        {
                            return Ok(Some(PdfObj::Real(fv)));
                        }
                        self.pos = save;
                        Ok(None)
                    }
                }
            }
        }
    }

    fn starts_with(&self, needle: &[u8]) -> bool {
        self.data.get(self.pos..self.pos + needle.len()) == Some(needle)
    }

    fn read_name(&mut self) -> String {
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_pdf_ws(b) || is_pdf_delim(b) {
                break;
            }
            if b == b'#'
                && self.pos + 2 < self.data.len()
                && let (Some(hi), Some(lo)) = (
                    hex_nibble(self.data[self.pos + 1]),
                    hex_nibble(self.data[self.pos + 2]),
                )
            {
                out.push((hi << 4) | lo);
                self.pos += 3;
                continue;
            }
            out.push(b);
            self.pos += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn read_literal_string(&mut self) -> Vec<u8> {
        self.pos += 1;
        let mut out = Vec::new();
        let mut paren_depth = 1usize;

        while self.pos < self.data.len() && paren_depth > 0 {
            let b = self.data[self.pos];
            self.pos += 1;
            match b {
                b'\\' => {
                    if self.pos >= self.data.len() {
                        break;
                    }
                    let esc = self.data[self.pos];
                    self.pos += 1;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.data.get(self.pos) == Some(&b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut val = (esc - b'0') as u32;
                            for _ in 0..2 {
                                if let Some(&d) = self.data.get(self.pos)
                                    && (b'0'..=b'7').contains(&d)
                                {
                                    val = (val << 3) | ((d - b'0') as u32);
                                    self.pos += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    paren_depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    paren_depth -= 1;
                    if paren_depth > 0 {
                        out.push(b')');
                    }
                }
                b'\r' => {
                    if self.data.get(self.pos) == Some(&b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
        }
        out
    }

    fn read_hex_string(&mut self) -> Vec<u8> {
        self.pos += 1;
        let mut out = Vec::new();
        let mut high: Option<u8> = None;

        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            if b == b'>' {
                break;
            }
            if is_pdf_ws(b) {
                continue;
            }
            if let Some(n) = hex_nibble(b) {
                if let Some(h) = high.take() {
                    out.push((h << 4) | n);
                } else {
                    high = Some(n);
                }
            }
        }
        if let Some(h) = high {
            out.push(h << 4);
        }
        out
    }

    fn read_array(&mut self, allow_refs: bool) -> Result<Vec<PdfObj>> {
        self.pos += 1;
        self.depth += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.pos >= self.data.len() {
                break;
            }
            if self.data[self.pos] == b']' {
                self.pos += 1;
                break;
            }
            let before = self.pos;
            match self.next_obj_inner(allow_refs)? {
                Some(v) => items.push(v),
                None => {
                    if self.pos == before {
                        self.pos += 1;
                    }
                }
            }
        }
        self.depth -= 1;
        Ok(items)
    }

    fn read_dict(&mut self, allow_refs: bool) -> Result<BTreeMap<String, PdfObj>> {
        self.pos += 2;
        self.depth += 1;
        let mut map = BTreeMap::new();
        loop {
            self.skip_ws_and_comments();
            if self.pos >= self.data.len() {
                break;
            }
            if self.starts_with(b">>") {
                self.pos += 2;
                break;
            }
            if self.data[self.pos] != b'/' {
                self.pos += 1;
                continue;
            }
            let key = self.read_name();
            if let Some(val) = self.next_obj_inner(allow_refs)? {
                map.insert(key, val);
            }
        }
        self.depth -= 1;
        Ok(map)
    }

    fn read_stream_body(&mut self, dict: &BTreeMap<String, PdfObj>) -> Result<Vec<u8>> {
        if self.starts_with(b"\r\n") {
            self.pos += 2;
        } else if self.peek_byte() == Some(b'\n') || self.peek_byte() == Some(b'\r') {
            self.pos += 1;
        }
        let start = self.pos;

        // Prefer exact direct /Length when it lands right before `endstream`.
        if let Some(PdfObj::Int(len)) = dict.get("Length")
            && *len >= 0
        {
            let ulen = *len as usize;
            if ulen > self.max_stream_bytes {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "PDF stream length {ulen} exceeds max_stream_bytes ({})",
                    self.max_stream_bytes
                )));
            }
            if start.saturating_add(ulen) <= self.data.len() {
                let mut end_check = start + ulen;
                while end_check < self.data.len()
                    && (self.data[end_check] == b'\r'
                        || self.data[end_check] == b'\n'
                        || self.data[end_check] == b' ')
                {
                    end_check += 1;
                }
                if self.data.get(end_check..end_check + 9) == Some(b"endstream") {
                    let out = self.data[start..start + ulen].to_vec();
                    self.pos = end_check + 9;
                    return Ok(out);
                }
            }
        }

        // Fallback: scan forward for `endstream`.
        let Some(rel_end) = find_subslice(&self.data[start..], b"endstream") else {
            return Err(Hwp2xError::InvalidFormat(
                "Unterminated PDF stream (missing endstream)".to_string(),
            ));
        };
        let mut raw_end = start + rel_end;
        if raw_end >= start + 2 && &self.data[raw_end - 2..raw_end] == b"\r\n" {
            raw_end -= 2;
        } else if raw_end > start
            && (self.data[raw_end - 1] == b'\n' || self.data[raw_end - 1] == b'\r')
        {
            raw_end -= 1;
        }
        let stream_len = raw_end - start;
        if stream_len > self.max_stream_bytes {
            return Err(Hwp2xError::InvalidFormat(format!(
                "PDF stream length {stream_len} exceeds max_stream_bytes ({})",
                self.max_stream_bytes
            )));
        }
        let out = self.data[start..raw_end].to_vec();
        self.pos = start + rel_end + 9;
        Ok(out)
    }
}

fn find_startxref(bytes: &[u8]) -> Option<usize> {
    let tail_start = bytes.len().saturating_sub(4096);
    let tail = &bytes[tail_start..];
    let rel = rfind_subslice(tail, b"startxref")?;
    let mut lex = PdfLexer::new_at(bytes, tail_start + rel + 9, 0);
    match lex.next_obj().ok().flatten() {
        Some(PdfObj::Int(v)) if v >= 0 => Some(v as usize),
        _ => None,
    }
}

type XrefParseResult = Option<(BTreeMap<String, PdfObj>, Option<usize>, Option<usize>)>;

fn parse_xref_at(
    bytes: &[u8],
    pos: usize,
    resources: &PdfResourceProfile,
    seen_ids: &mut HashSet<u32>,
    offsets: &mut BTreeMap<u32, (usize, u16)>,
    objstm_entries: &mut Vec<(u32, u32, usize)>,
) -> Result<XrefParseResult> {
    let mut lex = PdfLexer::new_at(bytes, pos, resources.max_stream_bytes);
    lex.skip_ws_and_comments();

    if bytes.get(lex.pos()..lex.pos() + 4) == Some(b"xref") {
        let _ = lex.next_keyword();
        loop {
            lex.skip_ws_and_comments();
            if bytes.get(lex.pos()..lex.pos() + 7) == Some(b"trailer") {
                let _ = lex.next_keyword();
                let trailer = match lex.next_obj()? {
                    Some(PdfObj::Dict(d)) => d,
                    _ => BTreeMap::new(),
                };
                let prev = trailer
                    .get("Prev")
                    .and_then(PdfObj::as_i64)
                    .filter(|&v| v >= 0)
                    .map(|v| v as usize);
                let xrefstm = trailer
                    .get("XRefStm")
                    .and_then(PdfObj::as_i64)
                    .filter(|&v| v >= 0)
                    .map(|v| v as usize);
                return Ok(Some((trailer, prev, xrefstm)));
            }
            let Some(PdfObj::Int(first)) = lex.next_obj_inner(false)? else {
                break;
            };
            let Some(PdfObj::Int(count)) = lex.next_obj_inner(false)? else {
                break;
            };
            if first < 0 || count < 0 {
                break;
            }
            for idx in 0..(count as usize).min(resources.max_objects) {
                let Some(PdfObj::Int(off)) = lex.next_obj_inner(false)? else {
                    break;
                };
                let Some(PdfObj::Int(gen_num)) = lex.next_obj_inner(false)? else {
                    break;
                };
                let Some(flag) = lex.next_keyword() else {
                    break;
                };
                let obj_num = (first as u32).saturating_add(idx as u32);
                if seen_ids.insert(obj_num) && flag == "n" && off > 0 {
                    offsets.insert(obj_num, (off as usize, gen_num.clamp(0, 65535) as u16));
                }
            }
        }
        return Ok(None);
    }

    // PDF 1.5+ Cross-Reference Stream (`N G obj << /Type /XRef ... >> stream ... endstream`)
    if let Some((_, _, PdfObj::Stream { dict, data })) =
        parse_indirect_object_at(bytes, pos, resources.max_stream_bytes)?
        && dict.get("Type").and_then(PdfObj::as_name) == Some("XRef")
    {
        let dummy_doc = PdfDocument {
            objects: BTreeMap::new(),
            generations: HashMap::new(),
            trailer: BTreeMap::new(),
            max_stream_bytes: resources.max_stream_bytes,
            decrypted: false,
        };
        if let Ok(decoded) =
            decode_stream_bytes(&dict, &data, &dummy_doc, resources.max_stream_bytes)
            && let Some(w_arr) = dict.get("W").and_then(PdfObj::as_array)
            && w_arr.len() == 3
        {
            let w0 = w_arr[0].as_i64().unwrap_or(0).max(0) as usize;
            let w1 = w_arr[1].as_i64().unwrap_or(0).max(0) as usize;
            let w2 = w_arr[2].as_i64().unwrap_or(0).max(0) as usize;
            let stride = w0 + w1 + w2;
            if stride > 0 {
                let size = dict
                    .get("Size")
                    .and_then(PdfObj::as_i64)
                    .unwrap_or(0)
                    .max(0) as u32;
                let ranges: Vec<(u32, u32)> =
                    if let Some(idx_arr) = dict.get("Index").and_then(PdfObj::as_array) {
                        idx_arr
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .filter_map(|c| {
                                let a = c[0].as_i64()?;
                                let b = c[1].as_i64()?;
                                if a >= 0 && b >= 0 {
                                    Some((a as u32, b as u32))
                                } else {
                                    None
                                }
                            })
                            .collect()
                    } else {
                        vec![(0, size)]
                    };

                let mut cursor = 0usize;
                for (start_id, count) in ranges {
                    for i in 0..count.min(resources.max_objects as u32) {
                        if cursor + stride > decoded.len() {
                            break;
                        }
                        let f0 = if w0 == 0 {
                            1u64
                        } else {
                            read_be_uint(&decoded[cursor..cursor + w0])
                        };
                        let f1 = read_be_uint(&decoded[cursor + w0..cursor + w0 + w1]);
                        let f2 = read_be_uint(&decoded[cursor + w0 + w1..cursor + stride]);
                        cursor += stride;
                        let obj_id = start_id.saturating_add(i);
                        if !seen_ids.insert(obj_id) {
                            continue;
                        }
                        match f0 {
                            0 => {
                                // Free entry: already recorded in seen_ids so /Prev won't revive it.
                            }
                            1 => {
                                offsets.insert(obj_id, (f1 as usize, f2.min(65535) as u16));
                            }
                            2 => {
                                objstm_entries.push((obj_id, f1 as u32, f2 as usize));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        let prev = dict
            .get("Prev")
            .and_then(PdfObj::as_i64)
            .filter(|&v| v >= 0)
            .map(|v| v as usize);
        return Ok(Some((dict, prev, None)));
    }

    Ok(None)
}

fn parse_indirect_object_at(
    bytes: &[u8],
    offset: usize,
    max_stream_bytes: usize,
) -> Result<Option<(u32, u16, PdfObj)>> {
    let mut lex = PdfLexer::new_at(bytes, offset, max_stream_bytes);
    let Some(PdfObj::Int(obj_num)) = lex.next_obj_inner(false)? else {
        return Ok(None);
    };
    let Some(PdfObj::Int(gen_num)) = lex.next_obj_inner(false)? else {
        return Ok(None);
    };
    if lex.next_keyword().as_deref() != Some("obj") {
        return Ok(None);
    }
    let Some(val) = lex.next_obj()? else {
        return Ok(None);
    };
    Ok(Some((
        obj_num.max(0) as u32,
        gen_num.clamp(0, 65535) as u16,
        val,
    )))
}

fn scan_all_indirect_objects(
    bytes: &[u8],
    resources: &PdfResourceProfile,
    objects: &mut BTreeMap<u32, PdfObj>,
    generations: &mut HashMap<u32, u16>,
    trailer: &mut BTreeMap<String, PdfObj>,
) -> Result<()> {
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes.get(i..i + 7) == Some(b"trailer")
            && (i == 0 || is_pdf_ws(bytes[i - 1]))
            && bytes.get(i + 7).is_some_and(|&b| is_pdf_ws(b) || b == b'<')
        {
            let mut lex = PdfLexer::new_at(bytes, i + 7, resources.max_stream_bytes);
            if let Ok(Some(PdfObj::Dict(d))) = lex.next_obj() {
                for (k, v) in d {
                    trailer.insert(k, v);
                }
                i = lex.pos();
                continue;
            }
        }

        if bytes[i].is_ascii_digit() && (i == 0 || is_pdf_ws(bytes[i - 1])) {
            let mut lex = PdfLexer::new_at(bytes, i, resources.max_stream_bytes);
            if let Ok(Some(PdfObj::Int(obj_num))) = lex.next_obj_inner(false)
                && obj_num > 0
                && let Ok(Some(PdfObj::Int(gen_num))) = lex.next_obj_inner(false)
                && lex.next_keyword().as_deref() == Some("obj")
                && let Ok(Some(obj)) = lex.next_obj()
            {
                if objects.len() >= resources.max_objects {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "PDF exceeds maximum object limit ({})",
                        resources.max_objects
                    )));
                }
                if let PdfObj::Stream { dict, .. } = &obj
                    && dict.get("Type").and_then(PdfObj::as_name) == Some("XRef")
                {
                    for key in ["Root", "Encrypt", "Info", "ID"] {
                        if let Some(v) = dict.get(key) {
                            trailer.entry(key.to_string()).or_insert_with(|| v.clone());
                        }
                    }
                }
                objects.insert(obj_num as u32, obj);
                generations.insert(obj_num as u32, gen_num.clamp(0, 65535) as u16);
                i = lex.pos().max(i + 1);
                continue;
            }
        }
        i += 1;
    }
    Ok(())
}

fn read_be_uint(slice: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in slice {
        v = (v << 8) | u64::from(b);
    }
    v
}

#[inline]
fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

#[inline]
fn is_pdf_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}
