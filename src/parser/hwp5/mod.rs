pub mod controls;
pub mod crypto;
pub mod docinfo;
pub mod header;
pub mod lenient_cfb;
pub mod record;
pub mod section;
pub mod shapes;
pub mod summary;
pub mod table;

#[cfg(test)]
#[path = "tests.rs"]
mod deep_tests;

use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataBytes, BinDataCompression, BinDataItem, Document, DocumentFormat, DocumentLossless,
    Preview, PreviewImage, SourceFormat, SourceProvenance, UnknownPreservation,
};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};

pub const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

enum CfbBackend<'a> {
    Strict(cfb::CompoundFile<Cursor<&'a [u8]>>),
    Lenient(Box<lenient_cfb::LenientCfb<'a>>),
}

impl<'a> CfbBackend<'a> {
    fn open_with_limits(
        bytes: &'a [u8],
        max_entry_bytes: usize,
        max_total_bytes: usize,
    ) -> Result<Self> {
        match cfb::CompoundFile::open(Cursor::new(bytes)) {
            Ok(comp) => {
                // Fail-closed: reject cross-stream shared FAT/MiniFAT sectors even when `cfb` opens.
                lenient_cfb::validate_cfb_sector_ownership(
                    bytes,
                    max_entry_bytes,
                    max_total_bytes,
                )?;
                Ok(Self::Strict(comp))
            }
            Err(strict_err) => {
                match lenient_cfb::LenientCfb::parse_with_limits(
                    bytes,
                    max_entry_bytes,
                    max_total_bytes,
                ) {
                    Ok(lenient) => Ok(Self::Lenient(Box::new(lenient))),
                    Err(e) if e.is_limit_exceeded() => Err(e),
                    Err(e) => Err(Hwp2xError::InvalidFormat(format!(
                        "Not a valid OLE2 CFB container: {strict_err}; {e}"
                    ))),
                }
            }
        }
    }

    fn read_stream_lenient(&mut self, path: &str, max_bytes: usize) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Strict(comp) => read_strict_stream_lenient(comp, path, max_bytes),
            Self::Lenient(lcfb) => lcfb.read_stream_bounded(path, max_bytes),
        }
    }

    fn list_streams(&self) -> Vec<String> {
        match self {
            Self::Strict(comp) => comp
                .walk()
                .filter(|e| e.is_stream())
                .map(|e| e.path().to_string_lossy().into_owned())
                .collect(),
            Self::Lenient(lcfb) => lcfb.stream_paths(),
        }
    }
}

/// Backward-compatible HWP 5.0 parser entry point returning canonical [`Document`].
pub fn parse_hwp5(bytes: &[u8]) -> Result<Document> {
    parse_hwp5_with_password(bytes, None)
}

/// Parse an HWP 5.0 OLE2 document, optionally decrypting password-protected streams.
pub fn parse_hwp5_with_password(bytes: &[u8], password: Option<&str>) -> Result<Document> {
    parse_hwp5_lossless_with_password(bytes, password).map(|l| l.document)
}

/// Parse an HWP 5.0 OLE2 document into the full lossless [`DocumentLossless`] envelope.
pub fn parse_hwp5_lossless(bytes: &[u8]) -> Result<DocumentLossless> {
    parse_hwp5_lossless_with_password(bytes, None)
}

/// Parse an HWP 5.0 OLE2 document into [`DocumentLossless`], decrypting `EncryptVersion = 4`
/// or PBKDF2-AES-CBC streams when `password` is provided.
pub fn parse_hwp5_lossless_with_password(
    bytes: &[u8],
    password: Option<&str>,
) -> Result<DocumentLossless> {
    parse_hwp5_lossless_with_limits(bytes, password, &crate::parser::ParseLimits::standard())
}

/// Parse an HWP 5.0 OLE2 document into [`DocumentLossless`] with explicit fail-closed
/// [`crate::parser::ParseLimits`].
pub fn parse_hwp5_lossless_with_limits(
    bytes: &[u8],
    password: Option<&str>,
    limits: &crate::parser::ParseLimits,
) -> Result<DocumentLossless> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Hwp2xError::LimitExceeded(format!(
            "HWP 5.0 input ({} bytes) exceeds maximum allowed limit ({} bytes)",
            bytes.len(),
            limits.max_input_bytes
        )));
    }
    let max_entry = limits.max_entry_bytes;
    let max_total = limits.max_total_uncompressed_bytes;
    let mut total_bytes: usize = 0;
    let mut charge_bytes = |n: usize, label: &str| -> Result<()> {
        total_bytes = total_bytes.saturating_add(n);
        if total_bytes > max_total {
            return Err(Hwp2xError::LimitExceeded(format!(
                "HWP 5.0 cumulative decompressed bytes ({total_bytes}) exceeded ceiling ({max_total}) while reading '{label}'"
            )));
        }
        Ok(())
    };

    let mut comp = CfbBackend::open_with_limits(bytes, max_entry, max_total)?;

    let header_bytes = comp
        .read_stream_lenient("/FileHeader", max_entry)?
        .ok_or_else(|| Hwp2xError::InvalidFormat("Missing FileHeader stream".to_string()))?;
    charge_bytes(header_bytes.len(), "/FileHeader")?;

    let model_header = header::parse_model_file_header(&header_bytes)?;
    let stream_cipher: Option<crypto::Hwp5StreamCipher> = if model_header.is_encrypted() {
        let Some(pw) = password else {
            return Err(Hwp2xError::Unsupported(
                "PasswordRequired: Password-encrypted HWP 5.0 file requires a password".to_string(),
            ));
        };
        Some(resolve_password_cipher(
            &mut comp,
            &header_bytes,
            model_header.encrypt_version,
            pw,
            max_entry,
            &mut charge_bytes,
        )?)
    } else {
        None
    };

    // Parse `\x05HwpSummaryInformation` (falling back to `\x05SummaryInformation` if present).
    let summary_raw = match comp.read_stream_lenient("/\u{0005}HwpSummaryInformation", max_entry)? {
        Some(b) => {
            charge_bytes(b.len(), "/\u{0005}HwpSummaryInformation")?;
            Some(b)
        }
        None => match comp.read_stream_lenient("/\u{0005}SummaryInformation", max_entry)? {
            Some(b) => {
                charge_bytes(b.len(), "/\u{0005}SummaryInformation")?;
                Some(b)
            }
            None => None,
        },
    };
    let summary_info = summary_raw
        .and_then(|raw| summary::parse_summary_information(&raw))
        .unwrap_or_default();
    let legacy_summary = summary::to_legacy_summary(&summary_info);

    // Parse optional Preview streams (`PrvText`, `PrvImage`).
    let prv_text_raw = comp.read_stream_lenient("/PrvText", max_entry)?;
    if let Some(ref b) = prv_text_raw {
        charge_bytes(b.len(), "/PrvText")?;
    }
    let prv_text = prv_text_raw.filter(|b| !b.is_empty()).map(|b| {
        record::decode_utf16le(&b)
            .trim_end_matches('\0')
            .to_string()
    });
    let prv_image_raw = comp.read_stream_lenient("/PrvImage", max_entry)?;
    if let Some(ref b) = prv_image_raw {
        charge_bytes(b.len(), "/PrvImage")?;
    }
    let prv_image = prv_image_raw
        .filter(|b| !b.is_empty())
        .map(PreviewImage::from_bytes);
    let preview = if prv_text.is_some() || prv_image.is_some() {
        Some(Preview {
            text: prv_text,
            image: prv_image,
        })
    } else {
        None
    };

    // Parse `DocInfo` stream into both legacy `DocInfo` and lossless `DocInfoExt` + `DocProperties`.
    let parsed_docinfo = match comp.read_stream_lenient("/DocInfo", max_entry)? {
        Some(doc_info_raw) => {
            let plain = if let Some(cipher) = &stream_cipher {
                cipher.decrypt_stream(&doc_info_raw)?
            } else {
                doc_info_raw
            };
            let doc_info_bytes =
                decode_maybe_compressed(&plain, model_header.is_compressed(), max_entry)?;
            charge_bytes(doc_info_bytes.len(), "/DocInfo")?;
            docinfo::parse_doc_info_lossless(&doc_info_bytes)?
        }
        None => {
            return Err(Hwp2xError::InvalidFormat(
                "Missing DocInfo stream".to_string(),
            ));
        }
    };

    let mut doc_info = parsed_docinfo.doc_info;
    let mut doc_info_ext = parsed_docinfo.doc_info_ext;
    let doc_properties = parsed_docinfo.doc_properties;
    let section_count = parsed_docinfo.section_count;

    // Collect all CFB stream paths so we can load BinData AND preserve extra streams verbatim.
    let mut all_streams = comp.list_streams();
    if all_streams.len() > limits.max_entries {
        return Err(Hwp2xError::LimitExceeded(format!(
            "HWP 5.0 container has {} streams, exceeding limit of {}",
            all_streams.len(),
            limits.max_entries
        )));
    }
    all_streams.sort();

    let mut bin_paths: Vec<String> = Vec::new();
    let mut extra_streams: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for path in &all_streams {
        let lower = path.trim_start_matches('/').to_ascii_lowercase();
        if lower.starts_with("bindata/") {
            bin_paths.push(path.clone());
        } else if lower == "fileheader"
            || lower == "docinfo"
            || lower == "prvtext"
            || lower == "prvimage"
            || lower == "\u{0005}hwpsummaryinformation"
            || lower == "\u{0005}summaryinformation"
            || lower.starts_with("bodytext/section")
            || (model_header.is_distribution() && lower.starts_with("viewtext/section"))
        {
            // Modeled primary streams handled directly above/below.
        } else if let Some(raw) = comp.read_stream_lenient(path, max_entry)? {
            charge_bytes(raw.len(), path)?;
            // Preserve `Scripts/*`, `DocOptions/*`, non-distribution `ViewText/*`, and any custom streams!
            let normalized = path.trim_start_matches('/').to_string();
            extra_streams.insert(normalized, raw);
        }
    }

    // Read BinData streams and bind them strictly to 1-based DocInfo BinData indices.
    for path in bin_paths {
        if let Some(raw) = comp.read_stream_lenient(&path, max_entry)? {
            let maybe_plain = if let Some(cipher) = &stream_cipher {
                cipher.decrypt_stream(&raw).unwrap_or(raw)
            } else {
                raw
            };
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            let ext = name.rsplit('.').next().unwrap_or("bin").to_string();
            let stem_lower = name.split('.').next().unwrap_or(&name).to_ascii_lowercase();

            // Determine per-item compression policy from DocInfoExt.rich_bin_data if matched.
            let matched_idx = doc_info.bin_data.iter().position(|item| {
                item.data.is_empty()
                    && (item.name.eq_ignore_ascii_case(&name)
                        || item
                            .name
                            .split('.')
                            .next()
                            .unwrap_or(&item.name)
                            .eq_ignore_ascii_case(&stem_lower))
            });

            let comp_policy = matched_idx
                .and_then(|idx| doc_info_ext.rich_bin_data.get(idx))
                .map(|r| r.compression)
                .unwrap_or(BinDataCompression::Default);

            let should_decompress = match comp_policy {
                BinDataCompression::Compress => true,
                BinDataCompression::NoCompress => false,
                BinDataCompression::Default => {
                    model_header.is_compressed() && !looks_like_raw_image(&maybe_plain)
                }
            };

            let data = if should_decompress {
                match record::decompress_stream_bounded(&maybe_plain, max_entry) {
                    Ok(decoded) => decoded,
                    Err(e) if e.is_limit_exceeded() => return Err(e),
                    Err(_) => maybe_plain,
                }
            } else {
                maybe_plain
            };
            charge_bytes(data.len(), &path)?;

            if let Some(idx) = matched_idx {
                doc_info.bin_data[idx].name = name;
                doc_info.bin_data[idx].ext = ext;
                doc_info.bin_data[idx].data = data.clone();
                if let Some(rich) = doc_info_ext.rich_bin_data.get_mut(idx) {
                    rich.bytes = BinDataBytes::Loaded(data);
                }
            } else {
                let parsed_id = stem_lower
                    .strip_prefix("bin")
                    .and_then(|hex| u16::from_str_radix(hex, 16).ok())
                    .filter(|&id| id > 0 && !doc_info.bin_data.iter().any(|b| b.id == id));
                let id = parsed_id.unwrap_or_else(|| (doc_info.bin_data.len() + 1) as u16);
                doc_info.bin_data.push(BinDataItem {
                    id,
                    name,
                    ext: ext.clone(),
                    data: data.clone(),
                });
                doc_info_ext
                    .rich_bin_data
                    .push(crate::model::RichBinDataItem {
                        id,
                        storage_id: id,
                        extension: ext,
                        bytes: BinDataBytes::Loaded(data),
                        ..crate::model::RichBinDataItem::default()
                    });
            }
        }
    }

    let mut sections = Vec::new();
    let mut section_defs = BTreeMap::new();
    let mut paragraph_exts = BTreeMap::new();
    let mut rich_tables = BTreeMap::new();
    let mut next_table_id = 0u32;

    let stream_prefix = if model_header.is_distribution() {
        "/ViewText/Section"
    } else {
        "/BodyText/Section"
    };

    for s_idx in 0..usize::from(section_count) {
        let path = format!("{stream_prefix}{s_idx}");
        match comp.read_stream_lenient(&path, max_entry)? {
            Some(raw) => {
                let maybe_decrypted = if model_header.is_distribution() {
                    crypto::decrypt_distribution_stream(&raw)?
                } else if let Some(cipher) = &stream_cipher {
                    cipher.decrypt_stream(&raw)?
                } else {
                    raw
                };
                let decoded = decode_maybe_compressed(
                    &maybe_decrypted,
                    model_header.is_compressed(),
                    max_entry,
                )?;
                charge_bytes(decoded.len(), &path)?;
                let parsed_sec = section::parse_section_lossless(
                    s_idx,
                    &decoded,
                    &doc_info.bin_data,
                    &doc_info_ext.rich_border_fills,
                    &mut next_table_id,
                )?;
                sections.push(parsed_sec.section);
                section_defs.insert(s_idx, parsed_sec.section_def);
                for (p_idx, p_ext) in parsed_sec.paragraph_exts {
                    paragraph_exts.insert((s_idx, p_idx), p_ext);
                }
                rich_tables.extend(parsed_sec.rich_tables);
            }
            None if s_idx > 0 => break,
            None => {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Missing section stream {path}"
                )));
            }
        }
    }

    let layout_compat = doc_info_ext
        .compatible_document
        .as_ref()
        .and_then(|c| c.layout_compatibility);

    let document = Document {
        format: DocumentFormat::Hwp5,
        version: model_header.version,
        summary: legacy_summary,
        doc_info,
        sections,
        unsupported_elements: Vec::new(),
    };

    Ok(DocumentLossless {
        document,
        file_header: model_header.clone(),
        doc_properties,
        summary_info,
        preview,
        doc_info_ext,
        section_defs,
        paragraph_exts,
        rich_tables,
        provenance: SourceProvenance {
            original_format: SourceFormat::Hwp5,
            container_lineage: vec![SourceFormat::Hwp5],
            originating_version: Some(model_header.version),
            layout_compatibility: layout_compat,
        },
        preservation: UnknownPreservation {
            extra_streams,
            ..UnknownPreservation::default()
        },
    })
}

/// Resolve password stream cipher from either `EncryptVersion = 4` verifier block
/// (`/EncryptionInfo` or `FileHeader[48..]`) or compact PBKDF2-SHA256 `FileHeader[44..80]`.
fn resolve_password_cipher<F>(
    comp: &mut CfbBackend<'_>,
    header_bytes: &[u8],
    encrypt_version: u32,
    password: &str,
    max_entry_bytes: usize,
    charge_bytes: &mut F,
) -> Result<crypto::Hwp5StreamCipher>
where
    F: FnMut(usize, &str) -> Result<()>,
{
    if encrypt_version == 4 {
        // Check dedicated `/EncryptionInfo` stream first, then inline `FileHeader[48..]`.
        if let Some(enc_stream) = comp.read_stream_lenient("/EncryptionInfo", max_entry_bytes)? {
            charge_bytes(enc_stream.len(), "/EncryptionInfo")?;
            if let Some(params) = crypto::EncryptV4Params::from_bytes(&enc_stream) {
                return params.unlock(password);
            }
        }
        if header_bytes.len() >= 112
            && let Some(params) = crypto::EncryptV4Params::from_bytes(&header_bytes[48..])
        {
            return params.unlock(password);
        }
        return Err(Hwp2xError::Unsupported(
            "HWP 5.0 EncryptVersion=4 stream lacks supported PBKDF2 verifier block".to_string(),
        ));
    }

    // Legacy / compact FileHeader [44..80] PBKDF2-SHA256 AES-128-CBC parameters.
    let (iterations, salt, iv) = extract_hwp5_password_params(header_bytes)?;
    if iterations > crypto::DEFAULT_MAX_PBKDF2_ITERATIONS {
        return Err(Hwp2xError::LimitExceeded(format!(
            "HWP 5.0 PBKDF2 iteration count ({iterations}) exceeds maximum allowed limit ({})",
            crypto::DEFAULT_MAX_PBKDF2_ITERATIONS
        )));
    }
    let key = crypto::derive_password_key_sha256(password, &salt, iterations);
    Ok(crypto::Hwp5StreamCipher::Aes128Cbc { key, iv })
}

/// Extract embedded OOXML `<c:chartSpace>` XML from an HWP 5.0 `BinData/*.OLE` stream.
pub fn extract_ooxml_chart_from_ole(raw_ole: &[u8]) -> Option<String> {
    if let Ok(ext) = crate::ooxml_chart::extract_chart_from_ole(raw_ole)
        && let Some(xml) = ext.ooxml_xml
    {
        return Some(xml);
    }
    // Hancom wraps embedded OLE CFB containers with a 4-byte little-endian length prefix.
    let candidates: [&[u8]; 2] = if raw_ole.len() > 12 && raw_ole[4..12] == OLE2_MAGIC {
        [&raw_ole[4..], raw_ole]
    } else {
        [raw_ole, &[]]
    };
    for cand in candidates {
        if cand.len() < 8 || !cand.starts_with(&OLE2_MAGIC) {
            continue;
        }
        if let Ok(mut inner) = CfbBackend::open_with_limits(
            cand,
            record::MAX_DECOMPRESSED_STREAM_BYTES,
            record::MAX_DECOMPRESSED_STREAM_BYTES,
        ) && let Ok(Some(bytes)) =
            inner.read_stream_lenient("/OOXMLChartContents", record::MAX_DECOMPRESSED_STREAM_BYTES)
            && let Ok(xml) = String::from_utf8(bytes)
            && xml.contains("chartSpace")
        {
            return Some(xml);
        }
    }
    // Lenient fallback: scan raw bytes for an embedded `<c:chartSpace>...</c:chartSpace>` payload.
    let start = raw_ole
        .windows(5)
        .position(|w| w == b"<?xml")
        .or_else(|| raw_ole.windows(13).position(|w| w == b"<c:chartSpace"))?;
    let end_rel = raw_ole[start..]
        .windows(15)
        .position(|w| w == b"</c:chartSpace>")?;
    let end = start + end_rel + 15;
    std::str::from_utf8(&raw_ole[start..end])
        .ok()
        .map(str::to_string)
}

/// Extract PBKDF2-SHA256 iterations, 16-byte salt, and 16-byte IV from HWP5 `FileHeader` bytes `[44..80]`.
fn extract_hwp5_password_params(header_bytes: &[u8]) -> Result<(u32, [u8; 16], [u8; 16])> {
    if header_bytes.len() < 80 {
        return Err(Hwp2xError::Unsupported(
            "Encrypted HWP 5.0 FileHeader lacks password encryption parameters".to_string(),
        ));
    }
    let iterations = u32::from_le_bytes([
        header_bytes[44],
        header_bytes[45],
        header_bytes[46],
        header_bytes[47],
    ]);
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&header_bytes[48..64]);
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&header_bytes[64..80]);

    if salt == [0u8; 16] && iv == [0u8; 16] {
        return Err(Hwp2xError::Unsupported(
            "Unsupported legacy HWP 5.0 encryption scheme (missing PBKDF2 salt/IV)".to_string(),
        ));
    }
    Ok((iterations.max(1), salt, iv))
}

fn looks_like_raw_image(raw: &[u8]) -> bool {
    raw.starts_with(b"\x89PNG\r\n\x1a\n")
        || raw.starts_with(&[0xFF, 0xD8, 0xFF])
        || raw.starts_with(b"GIF8")
        || raw.starts_with(b"BM")
}

/// Read a CFB stream leniently with a fail-closed `max_bytes` ceiling, trying exact path,
/// trimmed leading `/`, and case-insensitive lookup.
fn read_strict_stream_lenient<T: Read + std::io::Seek>(
    comp: &mut cfb::CompoundFile<T>,
    path: &str,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>> {
    let cap_plus_one = (max_bytes as u64).saturating_add(1);
    let trimmed = path.trim_start_matches('/');
    if let Ok(stream) = comp
        .open_stream(path)
        .or_else(|_| comp.open_stream(trimmed))
    {
        let mut buf = Vec::new();
        // Leniently keep bytes read even if the underlying CFB stream hits unexpected EOF,
        // while strictly rejecting streams exceeding `max_bytes`.
        let _ = stream.take(cap_plus_one).read_to_end(&mut buf);
        if buf.len() > max_bytes {
            return Err(Hwp2xError::LimitExceeded(format!(
                "HWP 5.0 stream '{path}' exceeds safety ceiling of {max_bytes} bytes"
            )));
        }
        return Ok(Some(buf));
    }

    let target_lower = trimmed.to_ascii_lowercase();
    let Some(matched_path) = comp
        .walk()
        .filter(|e| e.is_stream())
        .map(|e| e.path().to_string_lossy().into_owned())
        .find(|p| p.trim_start_matches('/').to_ascii_lowercase() == target_lower)
    else {
        return Ok(None);
    };

    let Ok(stream) = comp.open_stream(&matched_path) else {
        return Ok(None);
    };
    let mut buf = Vec::new();
    let _ = stream.take(cap_plus_one).read_to_end(&mut buf);
    if buf.len() > max_bytes {
        return Err(Hwp2xError::LimitExceeded(format!(
            "HWP 5.0 stream '{matched_path}' exceeds safety ceiling of {max_bytes} bytes"
        )));
    }
    Ok(Some(buf))
}

/// Decompress a stream when `compressed` is set, falling back to raw bytes if a quirky
/// producer wrote an uncompressed record stream despite the header flag.
fn decode_maybe_compressed(raw: &[u8], compressed: bool, max_bytes: usize) -> Result<Vec<u8>> {
    if !compressed {
        if raw.len() > max_bytes {
            return Err(Hwp2xError::LimitExceeded(format!(
                "HWP 5.0 stream ({} bytes) exceeds safety ceiling of {max_bytes} bytes",
                raw.len()
            )));
        }
        return Ok(raw.to_vec());
    }
    match record::decompress_stream_bounded(raw, max_bytes) {
        Ok(decoded) => Ok(decoded),
        Err(err) if err.is_limit_exceeded() => Err(err),
        Err(err) => {
            if record::looks_like_record_stream(raw) {
                Ok(raw.to_vec())
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        BorderLineStyle, BreakLatinWord, BreakNonLatinWord, CompatibleTargetProgram,
        CurveSegmentType, DiagonalShape, Document, DrawingGeometry, FillBrush, FormControlKind,
        GradientKind, HatchStyle, ImageFillMode, InlineControl, OutlineType, Paragraph,
        ParameterValue, PreviewImageFormat, RichInlineControl, ScriptGroup, ShadowType, SymMark,
        TrackChangeKind, VideoType,
    };
    use crate::parser::hwp5::record::{encode_utf16le, tags, write_record};
    use crate::serializer::hwp5::serialize_hwp5;
    use crate::units::{ColorRef, HwpUnit};
    use std::io::Write;
    use std::path::PathBuf;

    #[test]
    fn p0_tag_id_constants_are_fixed_and_complete() {
        assert_eq!(tags::SHAPE_COMPONENT_CONTAINER, 86);
        assert_eq!(tags::CTRL_DATA, 87);
        assert_eq!(tags::EQEDIT, 88);
        assert_eq!(tags::SHAPE_COMPONENT_TEXTART, 90);
        assert_eq!(tags::FORM_OBJECT, 91);
        assert_eq!(tags::MEMO_SHAPE, 92);
        assert_eq!(tags::MEMO_LIST, 93);
        assert_eq!(tags::FORBIDDEN_CHAR, 94);
        assert_eq!(tags::CHART_DATA, 95);
        assert_eq!(tags::TRACK_CHANGE, 96);
        assert_eq!(tags::TRACK_CHANGE_AUTHOR, 97);
        assert_eq!(tags::VIDEO_DATA, 98);
        assert_eq!(tags::SHAPE_COMPONENT_UNKNOWN, 99);
        assert_eq!(tags::DOC_DATA, 27);
        assert_eq!(tags::DISTRIBUTE_DOC_DATA, 28);
        assert_eq!(tags::COMPATIBLE_DOCUMENT, 30);
        assert_eq!(tags::LAYOUT_COMPATIBILITY, 31);
        assert_eq!(tags::TRACKCHANGE, 32);
    }

    #[test]
    fn encrypted_hwp5_password_roundtrip() {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs = vec![Paragraph::from_text("암호화 HWP5 테스트 본문")];
        let plain_bytes = serialize_hwp5(&doc).expect("serialize plain hwp5");

        let mut src = cfb::CompoundFile::open(Cursor::new(&plain_bytes)).unwrap();
        let mut hdr = Vec::new();
        src.open_stream("/FileHeader")
            .unwrap()
            .read_to_end(&mut hdr)
            .unwrap();
        let mut docinfo = Vec::new();
        src.open_stream("/DocInfo")
            .unwrap()
            .read_to_end(&mut docinfo)
            .unwrap();
        let mut sec0 = Vec::new();
        src.open_stream("/BodyText/Section0")
            .unwrap()
            .read_to_end(&mut sec0)
            .unwrap();

        let password = "hwp5-secret-password";
        let iterations: u32 = 1024;
        let salt = *b"hwp5-salt-16byte";
        let iv = *b"hwp5-init-vec-16";
        let key = crypto::derive_password_key_sha256(password, &salt, iterations);

        // Set FLAG_ENCRYPTED and write iterations/salt/iv into FileHeader [44..80]
        let old_flags = u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]);
        let new_flags = old_flags | header::Hwp5FileHeader::FLAG_ENCRYPTED;
        hdr[36..40].copy_from_slice(&new_flags.to_le_bytes());
        hdr[44..48].copy_from_slice(&iterations.to_le_bytes());
        hdr[48..64].copy_from_slice(&salt);
        hdr[64..80].copy_from_slice(&iv);

        let enc_docinfo = crypto::encrypt_aes128_cbc_pkcs7(&docinfo, &key, &iv).unwrap();
        let enc_sec0 = crypto::encrypt_aes128_cbc_pkcs7(&sec0, &key, &iv).unwrap();

        let mut out_comp = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        out_comp
            .create_stream("/FileHeader")
            .unwrap()
            .write_all(&hdr)
            .unwrap();
        out_comp
            .create_stream("/DocInfo")
            .unwrap()
            .write_all(&enc_docinfo)
            .unwrap();
        out_comp.create_storage("/BodyText").unwrap();
        out_comp
            .create_stream("/BodyText/Section0")
            .unwrap()
            .write_all(&enc_sec0)
            .unwrap();
        let enc_bytes = out_comp.into_inner().into_inner();

        // Without password -> Unsupported
        let err = parse_hwp5(&enc_bytes).unwrap_err();
        assert!(matches!(err.root_cause(), Hwp2xError::Unsupported(_)));

        // Wrong password -> error
        assert!(parse_hwp5_with_password(&enc_bytes, Some("wrong")).is_err());

        // Correct password via router -> exact recovery
        let parsed = crate::parser::parse_bytes_with_password(&enc_bytes, Some(password))
            .expect("decrypt and parse encrypted HWP5");
        assert_eq!(
            parsed.sections[0].paragraphs[0].plain_text(),
            "암호화 HWP5 테스트 본문"
        );
    }

    #[test]
    fn encrypt_version_4_aes256_utf16le_password_verification_and_decryption() {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs = vec![Paragraph::from_text("EncryptVersion=4 AES-256 본문")];
        let plain_bytes = serialize_hwp5(&doc).expect("serialize plain hwp5");

        let mut src = cfb::CompoundFile::open(Cursor::new(&plain_bytes)).unwrap();
        let mut hdr = Vec::new();
        src.open_stream("/FileHeader")
            .unwrap()
            .read_to_end(&mut hdr)
            .unwrap();
        let mut docinfo = Vec::new();
        src.open_stream("/DocInfo")
            .unwrap()
            .read_to_end(&mut docinfo)
            .unwrap();
        let mut sec0 = Vec::new();
        src.open_stream("/BodyText/Section0")
            .unwrap()
            .read_to_end(&mut sec0)
            .unwrap();

        let password = "한글비밀번호!2026";
        let salt = *b"v4-salt-16-bytes";
        let iv = *b"v4-iv-16-bytes!!";
        let (v4_params, cipher) = crypto::EncryptV4Params::create(
            password,
            salt,
            iv,
            512,
            256,
            crypto::EncryptV4Hash::Sha256,
        )
        .unwrap();

        let old_flags = u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]);
        hdr[36..40]
            .copy_from_slice(&(old_flags | header::Hwp5FileHeader::FLAG_ENCRYPTED).to_le_bytes());
        hdr[44..48].copy_from_slice(&4u32.to_le_bytes()); // EncryptVersion = 4
        let v4_bytes = v4_params.to_bytes();
        hdr[48..48 + v4_bytes.len()].copy_from_slice(&v4_bytes);

        let enc_docinfo = cipher.encrypt_stream(&docinfo).unwrap();
        let enc_sec0 = cipher.encrypt_stream(&sec0).unwrap();

        let mut out_comp = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        out_comp
            .create_stream("/FileHeader")
            .unwrap()
            .write_all(&hdr)
            .unwrap();
        out_comp
            .create_stream("/DocInfo")
            .unwrap()
            .write_all(&enc_docinfo)
            .unwrap();
        out_comp.create_storage("/BodyText").unwrap();
        out_comp
            .create_stream("/BodyText/Section0")
            .unwrap()
            .write_all(&enc_sec0)
            .unwrap();
        let enc_bytes = out_comp.into_inner().into_inner();

        // Missing password -> PasswordRequired (Unsupported)
        let missing = parse_hwp5_lossless(&enc_bytes).unwrap_err();
        assert!(missing.to_string().contains("PasswordRequired"));

        // Wrong password -> explicit WrongPassword error
        let wrong = parse_hwp5_lossless_with_password(&enc_bytes, Some("wrong-pw")).unwrap_err();
        assert!(wrong.to_string().contains("WrongPassword"));

        // Correct password -> full recovery
        let lossless =
            parse_hwp5_lossless_with_password(&enc_bytes, Some(password)).expect("decrypt v4");
        assert_eq!(lossless.file_header.encrypt_version, 4);
        assert_eq!(
            lossless.document.sections[0].paragraphs[0].plain_text(),
            "EncryptVersion=4 AES-256 본문"
        );
    }

    #[test]
    fn lossless_docinfo_parses_all_rich_records_and_seals() {
        let mut raw = Vec::new();

        // 1. DOCUMENT_PROPERTIES (26B)
        let mut props = [0u8; 26];
        props[0..2].copy_from_slice(&2u16.to_le_bytes()); // 2 sections
        props[2..4].copy_from_slice(&3u16.to_le_bytes()); // page_start=3
        props[14..18].copy_from_slice(&7u32.to_le_bytes()); // caret_list=7
        write_record(&mut raw, tags::DOCUMENT_PROPERTIES, 0, &props);

        // 2. ID_MAPPINGS (18 i32s: 1 bin, [1 Hangul, 1 Latin, 0..], 2 border_fills, 1 cs, 1 tab, 1 num, 1 bul, 1 ps, 1 style, 1 memo, 1 tca, 1 tc)
        let mut idm = vec![0u8; 72];
        idm[0..4].copy_from_slice(&1i32.to_le_bytes());
        idm[4..8].copy_from_slice(&1i32.to_le_bytes()); // Hangul=1
        idm[8..12].copy_from_slice(&1i32.to_le_bytes()); // Latin=1
        write_record(&mut raw, tags::ID_MAPPINGS, 0, &idm);

        // 3. FACE_NAME (Hangul with alt + PANOSE + default; Latin plain)
        let mut fn_kr = Vec::new();
        fn_kr.push(0xE1); // has_alt | has_panose | has_default | TTF(1)
        let n1 = encode_utf16le("함초롬바탕");
        fn_kr.extend_from_slice(&((n1.len() / 2) as u16).to_le_bytes());
        fn_kr.extend_from_slice(&n1);
        fn_kr.push(1); // alt TTF
        let a1 = encode_utf16le("Noto Serif KR");
        fn_kr.extend_from_slice(&((a1.len() / 2) as u16).to_le_bytes());
        fn_kr.extend_from_slice(&a1);
        fn_kr.extend_from_slice(&[2, 3, 5, 4, 2, 2, 3, 2, 2, 4]); // 10B PANOSE
        let d1 = encode_utf16le("바탕");
        fn_kr.extend_from_slice(&((d1.len() / 2) as u16).to_le_bytes());
        fn_kr.extend_from_slice(&d1);
        write_record(&mut raw, tags::FACE_NAME, 1, &fn_kr);

        let mut fn_en = Vec::new();
        fn_en.push(0x01);
        let n2 = encode_utf16le("Times New Roman");
        fn_en.extend_from_slice(&((n2.len() / 2) as u16).to_le_bytes());
        fn_en.extend_from_slice(&n2);
        write_record(&mut raw, tags::FACE_NAME, 1, &fn_en);

        // 4. BORDER_FILL with Wave border, diagonal, BreakCellSeparateLine bit 10, Hatch + Alpha!
        let mut bf1 = Vec::new();
        let bf_attr: u16 = (1 << 0) | (1 << 1) | (2 << 2) | (1 << 10); // 3D | shadow | slash | breakCellSeparateLine
        bf1.extend_from_slice(&bf_attr.to_le_bytes());
        for style in [12u8, 13, 14, 17] {
            bf1.push(style); // Wave, DoubleWave, Thick3D, Slim3DReverse
            bf1.push(4); // 0.25mm
            bf1.extend_from_slice(&0x0011_2233u32.to_le_bytes());
        }
        // Diagonal edge
        bf1.extend_from_slice(&[1, 1, 0, 0, 0, 0]);
        // Solid fill with hatch=3 (Slash) + extra_size=0 + alpha=180
        bf1.extend_from_slice(&1u32.to_le_bytes());
        bf1.extend_from_slice(&0x00FF_EECCu32.to_le_bytes());
        bf1.extend_from_slice(&0x0010_2030u32.to_le_bytes());
        bf1.extend_from_slice(&3i32.to_le_bytes()); // HatchStyle::Slash
        bf1.extend_from_slice(&0u32.to_le_bytes()); // extra_size = 0
        bf1.push(180u8); // alpha
        write_record(&mut raw, tags::BORDER_FILL, 1, &bf1);

        // 5. BORDER_FILL with Gradient (Radial) + ImageFill (CenterZoom) composite
        let mut bf2 = vec![0u8; 32];
        bf2.extend_from_slice(&(FillBrush::FLAG_GRADIENT | FillBrush::FLAG_IMAGE).to_le_bytes());
        // Gradient: Radial(2), angle=45, cx=50, cy=50, blur=10, color_count=2, colors
        bf2.push(2);
        bf2.extend_from_slice(&45i16.to_le_bytes());
        bf2.extend_from_slice(&50i16.to_le_bytes());
        bf2.extend_from_slice(&50i16.to_le_bytes());
        bf2.extend_from_slice(&10u16.to_le_bytes());
        bf2.extend_from_slice(&2u16.to_le_bytes());
        bf2.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        bf2.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        // Image: CenterZoom(17), brightness=70, contrast=-50, effect=0, bin_id=1
        bf2.push(17);
        bf2.push(70i8 as u8);
        bf2.push((-50i8) as u8);
        bf2.push(0);
        bf2.extend_from_slice(&1u16.to_le_bytes());
        bf2.extend_from_slice(&1u32.to_le_bytes()); // extra_size = 1 (step_center)
        bf2.push(65);
        bf2.push(200); // grad alpha
        bf2.push(128); // image alpha
        write_record(&mut raw, tags::BORDER_FILL, 1, &bf2);

        // 6. CHAR_SHAPE with 7-script ratios/spacings/rel_sizes/offsets + outline + shadow + symmark + kerning + strikeout
        let mut cs = vec![0u8; 74];
        cs[14..21].copy_from_slice(&[95, 100, 105, 100, 100, 100, 100]);
        cs[21..28].copy_from_slice(&[(-5i8) as u8, 2, 0, 0, 0, 0, 0]);
        cs[28..35].copy_from_slice(&[100, 90, 100, 100, 100, 100, 100]);
        cs[35..42].copy_from_slice(&[0, 5, 0, 0, 0, 0, 0]);
        cs[42..46].copy_from_slice(&1200i32.to_le_bytes());
        let cs_attr: u32 = (1 << 1) // bold
            | (3 << 8) // OutlineType::Thick
            | (2 << 11) // ShadowType::Continuous
            | (1 << 18) // strike flag
            | (1 << 26) // strike shape Solid (<= 12)
            | (2 << 21) // SymMark::RingAbove
            | (1 << 25) // use_font_space
            | (1 << 30); // use_kerning
        cs[46..50].copy_from_slice(&cs_attr.to_le_bytes());
        cs[68..70].copy_from_slice(&2u16.to_le_bytes()); // border_fill_id
        cs[70..74].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // red strikeout
        write_record(&mut raw, tags::CHAR_SHAPE, 1, &cs);

        // 7. PARA_SHAPE with Divide align, BreakLatinWord::BreakWord, BreakNonLatinWord::Char, widow_orphan, auto_space, condense=15
        let mut ps = vec![0u8; 54];
        let ps_attr1: u32 = (5 << 2) // DistributeSpace/Divide
            | (2 << 5) // BreakWord
            | (1 << 7) // NonLatin Char
            | (15 << 9) // condense = 15%
            | (1 << 16) // widow_orphan
            | (1 << 28); // border_connect
        ps[0..4].copy_from_slice(&ps_attr1.to_le_bytes());
        ps[32..34].copy_from_slice(&2u16.to_le_bytes()); // border_fill_id
        ps[42..46].copy_from_slice(&((1u32 << 4) | (1u32 << 5)).to_le_bytes()); // auto_space_ea_en | num
        ps[46..50].copy_from_slice(&1u32.to_le_bytes()); // Fixed
        ps[50..54].copy_from_slice(&2000i32.to_le_bytes());
        write_record(&mut raw, tags::PARA_SHAPE, 1, &ps);

        // 8. MEMO_SHAPE, FORBIDDEN_CHAR, COMPATIBLE_DOCUMENT, LAYOUT_COMPATIBILITY, TRACK_CHANGE, TRACK_CHANGE_AUTHOR, unknown tag 0x25
        let mut ms = vec![0u8; 22];
        ms[0..4].copy_from_slice(&12000u32.to_le_bytes());
        ms[4] = 1;
        write_record(&mut raw, tags::MEMO_SHAPE, 1, &ms);

        let mut fc = Vec::new();
        let l_u = encode_utf16le(".,)");
        fc.extend_from_slice(&((l_u.len() / 2) as u16).to_le_bytes());
        fc.extend_from_slice(&l_u);
        let f_u = encode_utf16le("(");
        fc.extend_from_slice(&((f_u.len() / 2) as u16).to_le_bytes());
        fc.extend_from_slice(&f_u);
        write_record(&mut raw, tags::FORBIDDEN_CHAR, 1, &fc);

        write_record(&mut raw, tags::COMPATIBLE_DOCUMENT, 0, &2u32.to_le_bytes()); // MsWord
        write_record(&mut raw, tags::LAYOUT_COMPATIBILITY, 1, &[0xAAu8; 20]);

        let mut tc = vec![0u8; 12];
        tc[0..4].copy_from_slice(&1u32.to_le_bytes()); // Delete
        tc[4..8].copy_from_slice(&0u32.to_le_bytes());
        let dt = encode_utf16le("2026-12-21");
        tc.extend_from_slice(&((dt.len() / 2) as u16).to_le_bytes());
        tc.extend_from_slice(&dt);
        write_record(&mut raw, tags::TRACK_CHANGE, 1, &tc);

        let mut tca = Vec::new();
        let an = encode_utf16le("검토자");
        tca.extend_from_slice(&((an.len() / 2) as u16).to_le_bytes());
        tca.extend_from_slice(&an);
        tca.extend_from_slice(&1u32.to_le_bytes());
        tca.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        write_record(&mut raw, tags::TRACK_CHANGE_AUTHOR, 1, &tca);

        write_record(&mut raw, tags::DOC_INFO_EXT_25, 1, b"opaque-ext");

        let parsed = docinfo::parse_doc_info_lossless(&raw).expect("parse lossless docinfo");
        assert_eq!(parsed.section_count, 2);
        assert_eq!(parsed.doc_properties.page_start_num, 3);
        assert_eq!(parsed.doc_properties.caret_list_id, 7);

        assert_eq!(
            parsed
                .doc_info_ext
                .fonts_by_script
                .bucket(ScriptGroup::Hangul)
                .len(),
            1
        );
        assert_eq!(
            parsed
                .doc_info_ext
                .fonts_by_script
                .bucket(ScriptGroup::Latin)
                .len(),
            1
        );
        let kr_font = &parsed
            .doc_info_ext
            .fonts_by_script
            .bucket(ScriptGroup::Hangul)[0];
        assert_eq!(kr_font.name, "함초롬바탕");
        assert!(kr_font.panose.is_some());
        assert_eq!(kr_font.subst_font.as_ref().unwrap().face, "Noto Serif KR");
        assert_eq!(kr_font.default_name.as_deref(), Some("바탕"));

        let rbf1 = &parsed.doc_info_ext.rich_border_fills[0];
        assert!(rbf1.three_d && rbf1.shadow && rbf1.break_cell_separate_line);
        assert_eq!(rbf1.slash_diagonal.shape, DiagonalShape::Slash);
        assert_eq!(rbf1.left.style, BorderLineStyle::Wave);
        assert_eq!(rbf1.bottom.style, BorderLineStyle::Slim3DReverse);
        if let FillBrush::Solid(sf) = &rbf1.fill {
            assert_eq!(sf.hatch_style, Some(HatchStyle::Slash));
            assert_eq!(sf.alpha, 180);
        } else {
            panic!("expected Solid fill with hatch");
        }

        let rbf2 = &parsed.doc_info_ext.rich_border_fills[1];
        if let FillBrush::Composite {
            gradient: Some(g),
            image: Some(img),
            ..
        } = &rbf2.fill
        {
            assert_eq!(g.kind, GradientKind::Radial);
            assert_eq!(g.step_center, 65);
            assert_eq!(g.alpha, 200);
            assert_eq!(img.mode, ImageFillMode::CenterZoom);
            assert_eq!(img.alpha, 128);
            assert!(img.is_watermark_preset());
        } else {
            panic!("expected Composite gradient+image fill");
        }

        let parsed_cs = &parsed.doc_info.char_shapes[0];
        assert_eq!(parsed_cs.ratios[0], 95);
        assert_eq!(parsed_cs.spacings[0], -5);
        assert_eq!(parsed_cs.rel_sizes[1], 90);
        assert_eq!(parsed_cs.char_offsets[1], 5);
        assert_eq!(parsed_cs.outline_type, OutlineType::Thick);
        assert_eq!(parsed_cs.shadow_type, ShadowType::Continuous);
        assert_eq!(parsed_cs.sym_mark, SymMark::RingAbove);
        assert!(parsed_cs.use_font_space && parsed_cs.use_kerning && parsed_cs.strikeout);
        assert_eq!(parsed_cs.border_fill_id, Some(2));
        assert_eq!(parsed_cs.strikeout_color, ColorRef::rgb(255, 0, 0));

        let parsed_ps = &parsed.doc_info.para_shapes[0];
        assert_eq!(parsed_ps.break_latin_word, BreakLatinWord::BreakWord);
        assert_eq!(parsed_ps.break_non_latin_word, BreakNonLatinWord::Char);
        assert!(parsed_ps.widow_orphan);
        assert!(parsed_ps.auto_space_ea_en && parsed_ps.auto_space_ea_num);
        assert_eq!(parsed_ps.condense, 15);
        assert_eq!(parsed_ps.border_fill_id, 2);

        assert_eq!(parsed.doc_info_ext.memo_shapes.len(), 1);
        assert_eq!(
            parsed
                .doc_info_ext
                .forbidden_chars
                .as_ref()
                .unwrap()
                .leading_forbidden,
            ".,)"
        );
        assert_eq!(
            parsed
                .doc_info_ext
                .compatible_document
                .as_ref()
                .unwrap()
                .target_program,
            CompatibleTargetProgram::MsWord
        );
        assert_eq!(
            parsed.doc_info_ext.track_changes[0].kind,
            TrackChangeKind::Delete
        );
        assert_eq!(parsed.doc_info_ext.track_change_authors[0].name, "검토자");
        assert_eq!(parsed.doc_info_ext.extra_records.len(), 1);
        assert_eq!(
            parsed.doc_info_ext.extra_records[0].tag_id,
            tags::DOC_INFO_EXT_25
        );
        assert!(
            parsed
                .doc_info_ext
                .raw_provenance
                .as_ref()
                .unwrap()
                .stream_seal
                .sealed
        );
    }

    #[test]
    fn parses_container_curve_ctrl_data_form_video_and_all_inline_codes() {
        let mut raw = Vec::new();
        let mut ph = vec![0u8; 22];
        ph[0..4].copy_from_slice(&(0x8000_0000u32 | 30u32).to_le_bytes()); // MSB last flag set
        write_record(&mut raw, tags::PARA_HEADER, 0, &ph);

        // PARA_TEXT containing: text + TAB(9 + 7 units) + HYPHEN(24) + NBSPACE(30) + FWSPACE(31) + LINE_BREAK(10) + PARA_BREAK(13)
        let mut pt_u16: Vec<u16> = "AB".encode_utf16().collect();
        pt_u16.extend_from_slice(&[9, 4000, 0, 1, 2, 3, 4, 9]); // 8-unit TAB with 7-unit payload
        pt_u16.push(24); // HYPHEN
        pt_u16.push(30); // NBSPACE
        pt_u16.push(31); // FWSPACE
        pt_u16.push(10); // LINE_BREAK
        pt_u16.push(13); // PARA_BREAK
        let pt_bytes: Vec<u8> = pt_u16.iter().flat_map(|u| u.to_le_bytes()).collect();
        write_record(&mut raw, tags::PARA_TEXT, 1, &pt_bytes);
        write_record(&mut raw, tags::PARA_CHAR_SHAPE, 1, &[0u8; 8]);

        // PARA_RANGE_TAG (bookmark 0..2)
        let mut rt = [0u8; 12];
        rt[0..4].copy_from_slice(&0u32.to_le_bytes());
        rt[4..8].copy_from_slice(&2u32.to_le_bytes());
        rt[8..12].copy_from_slice(&(0x01u32 << 24).to_le_bytes());
        write_record(&mut raw, tags::PARA_RANGE_TAG, 1, &rt);

        // CTRL_DATA (tag 87!) with ParameterSet(set_id=1, 1 BStr item 0x4000="FieldAlpha")
        let mut cd = Vec::new();
        cd.extend_from_slice(&1u16.to_le_bytes());
        cd.extend_from_slice(&1i16.to_le_bytes());
        cd.extend_from_slice(&0x4000u16.to_le_bytes());
        cd.extend_from_slice(&0x0001u16.to_le_bytes()); // PIT_BSTR
        let fstr = encode_utf16le("FieldAlpha");
        cd.extend_from_slice(&((fstr.len() / 2) as u16).to_le_bytes());
        cd.extend_from_slice(&fstr);
        write_record(&mut raw, tags::CTRL_DATA, 1, &cd);

        // CONTAINER group (`gso ` -> SHAPE_COMPONENT `$con` -> SHAPE_COMPONENT_CONTAINER tag 86 -> child Curve!)
        let mut gso_ch = vec![0u8; 44];
        gso_ch[0..4].copy_from_slice(b" osg");
        gso_ch[16..20].copy_from_slice(&20000u32.to_le_bytes());
        gso_ch[20..24].copy_from_slice(&10000u32.to_le_bytes());
        write_record(&mut raw, tags::CTRL_HEADER, 1, &gso_ch);

        let mut sc_con = vec![0u8; 50];
        sc_con[0..4].copy_from_slice(b"noc$"); // "$con" wire LE
        sc_con[4..8].copy_from_slice(b"noc$");
        write_record(&mut raw, tags::SHAPE_COMPONENT, 2, &sc_con);
        write_record(
            &mut raw,
            tags::SHAPE_COMPONENT_CONTAINER,
            2,
            &[1, 0, b'r', b'u', b'c', b'$'],
        );

        // Child curve inside container at level 3 (signed negative current_height = -5000!)
        let mut sc_cur = vec![0u8; 50];
        sc_cur[0..4].copy_from_slice(b"ruc$");
        sc_cur[24..28].copy_from_slice(&10000i32.to_le_bytes()); // cur_w
        sc_cur[28..32].copy_from_slice(&(-5000i32).to_le_bytes()); // cur_h negative!
        write_record(&mut raw, tags::SHAPE_COMPONENT, 3, &sc_cur);
        let mut cur_data = Vec::new();
        cur_data.extend_from_slice(&4i32.to_le_bytes());
        for (x, y) in [(0i32, 0i32), (1000, 2000), (3000, 2000), (4000, 0)] {
            cur_data.extend_from_slice(&x.to_le_bytes());
            cur_data.extend_from_slice(&y.to_le_bytes());
        }
        cur_data.extend_from_slice(&[1u8, 1, 1]); // 3 cubic bezier segments
        cur_data.extend_from_slice(&0u32.to_le_bytes());
        write_record(&mut raw, tags::SHAPE_COMPONENT_CURVE, 4, &cur_data);

        // FORM_OBJECT (`form` -> CheckBox)
        let mut form_ch = vec![0u8; 44];
        form_ch[0..4].copy_from_slice(b"mrof");
        write_record(&mut raw, tags::CTRL_HEADER, 1, &form_ch);
        let mut form_rec = Vec::new();
        form_rec.extend_from_slice(b" bc+"); // "+cb " wire LE
        form_rec.extend_from_slice(b" bc+");
        let props_u = encode_utf16le("Name=agree;Caption=동의함;Value=1;");
        form_rec.extend_from_slice(&((props_u.len() / 2) as u16).to_le_bytes());
        form_rec.extend_from_slice(&props_u);
        write_record(&mut raw, tags::FORM_OBJECT, 2, &form_rec);

        // VIDEO (`vid ` -> Web URL)
        let mut vid_ch = vec![0u8; 44];
        vid_ch[0..4].copy_from_slice(b" div");
        write_record(&mut raw, tags::CTRL_HEADER, 1, &vid_ch);
        let mut vid_rec = Vec::new();
        vid_rec.extend_from_slice(&1i32.to_le_bytes()); // Web
        let url_u = encode_utf16le("https://example.org/demo.mp4");
        vid_rec.extend_from_slice(&((url_u.len() / 2) as u16).to_le_bytes());
        vid_rec.extend_from_slice(&url_u);
        vid_rec.extend_from_slice(&3u16.to_le_bytes()); // poster_bin_data_id
        write_record(&mut raw, tags::VIDEO_DATA, 2, &vid_rec);

        let mut next_tid = 0u32;
        let parsed = section::parse_section_lossless(0, &raw, &[], &[], &mut next_tid)
            .expect("parse lossless section");
        let p_ext = &parsed.paragraph_exts[&0];

        assert!(p_ext.char_count_msb);
        assert_eq!(p_ext.tab_extended.len(), 1);
        assert_eq!(p_ext.tab_extended[0].extra_units[0], 4000);
        assert_eq!(p_ext.range_tags.len(), 1);
        assert_eq!(p_ext.range_tags[0].tag_type, 0x01);
        assert_eq!(p_ext.ctrl_data_records.len(), 1);
        assert_eq!(
            p_ext.ctrl_data_records[0].get_by_id(0x4000),
            Some(&ParameterValue::BStr("FieldAlpha".to_string()))
        );
        assert!(
            parsed.section.paragraphs[0]
                .plain_text()
                .contains("-\u{00A0} ")
        );

        // Verify Container -> child Curve (with signed negative height)
        let container = p_ext
            .rich_controls
            .iter()
            .find_map(|c| match c {
                RichInlineControl::Shape(s) => match &s.geometry {
                    DrawingGeometry::Container(cont) => Some(cont),
                    _ => None,
                },
                _ => None,
            })
            .expect("container shape");
        assert_eq!(container.children.len(), 1);
        assert_eq!(container.children[0].component.current_height, -5000);
        assert_eq!(
            container.children[0].component.effective_size(),
            (HwpUnit::new(10000), HwpUnit::new(5000))
        );
        if let DrawingGeometry::Curve(curve) = &container.children[0].geometry {
            assert_eq!(curve.points.len(), 4);
            assert_eq!(curve.segment_types, vec![CurveSegmentType::Curve; 3]);
        } else {
            panic!("expected Curve child inside Container");
        }

        // Verify FormObject CheckBox
        let form = p_ext
            .rich_controls
            .iter()
            .find_map(|c| match c {
                RichInlineControl::Shape(s) => match &s.geometry {
                    DrawingGeometry::Form(f) => Some(f),
                    _ => None,
                },
                _ => None,
            })
            .expect("form object");
        assert_eq!(form.kind, FormControlKind::CheckBox);
        assert_eq!(form.name, "agree");
        assert_eq!(form.caption, "동의함");
        assert_eq!(form.check_state, crate::model::CheckState::Checked);

        // Verify VideoObject Web
        let vid = p_ext
            .rich_controls
            .iter()
            .find_map(|c| match c {
                RichInlineControl::Shape(s) => match &s.geometry {
                    DrawingGeometry::Video(v) => Some(v),
                    _ => None,
                },
                _ => None,
            })
            .expect("video object");
        assert_eq!(vid.video_type, VideoType::Web);
        assert_eq!(vid.web_url.as_deref(), Some("https://example.org/demo.mp4"));
        assert_eq!(vid.poster_bin_data_id, Some(3));
        assert!(
            parsed
                .section_def
                .raw_provenance
                .as_ref()
                .unwrap()
                .stream_seal
                .sealed
        );
    }

    #[test]
    fn preserves_prvtext_prvimage_scripts_and_docoptions_streams() {
        let doc = Document::sample_demo();
        let base = serialize_hwp5(&doc).expect("serialize base");

        // Rebuild CFB adding PrvText, PrvImage (PNG), Scripts/DefaultJScript, DocOptions/_LinkDoc
        let mut src = cfb::CompoundFile::open(Cursor::new(&base)).unwrap();
        let mut out = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        out.create_storage("/BodyText").unwrap();
        for path in ["/FileHeader", "/DocInfo", "/BodyText/Section0"] {
            let mut buf = Vec::new();
            src.open_stream(path)
                .unwrap()
                .read_to_end(&mut buf)
                .unwrap();
            out.create_stream(path).unwrap().write_all(&buf).unwrap();
        }
        out.create_stream("/PrvText")
            .unwrap()
            .write_all(&encode_utf16le("미리보기 텍스트"))
            .unwrap();
        out.create_stream("/PrvImage")
            .unwrap()
            .write_all(b"\x89PNG\r\n\x1a\nFAKEPNG")
            .unwrap();
        out.create_storage("/Scripts").unwrap();
        out.create_stream("/Scripts/DefaultJScript")
            .unwrap()
            .write_all(&encode_utf16le("// script stub"))
            .unwrap();
        out.create_storage("/DocOptions").unwrap();
        out.create_stream("/DocOptions/_LinkDoc")
            .unwrap()
            .write_all(&[1, 2, 3, 4])
            .unwrap();

        let bytes = out.into_inner().into_inner();
        let lossless = parse_hwp5_lossless(&bytes).expect("parse lossless with aux streams");
        let prv = lossless.preview.as_ref().expect("preview present");
        assert_eq!(prv.text.as_deref(), Some("미리보기 텍스트"));
        assert_eq!(prv.image.as_ref().unwrap().format, PreviewImageFormat::Png);
        assert!(
            lossless
                .preservation
                .extra_streams
                .contains_key("Scripts/DefaultJScript")
        );
        assert_eq!(
            lossless
                .preservation
                .extra_streams
                .get("DocOptions/_LinkDoc")
                .map(Vec::as_slice),
            Some(&[1u8, 2, 3, 4][..])
        );
    }

    #[test]
    fn blackbox_real_hwp5_samples_parse_equations_groups_fields_tables_and_charts() {
        let Some(samples_dir) = std::env::var_os("HWP2X_SAMPLES_DIR")
            .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
            .map(PathBuf::from)
            .filter(|p| p.exists())
        else {
            return;
        };

        fn count_eqs(paras: &[Paragraph]) -> usize {
            let mut n = 0usize;
            for p in paras {
                for r in &p.runs {
                    match &r.control {
                        Some(InlineControl::Equation(eq)) if !eq.script.is_empty() => n += 1,
                        Some(InlineControl::Table(t)) => {
                            for row in &t.rows {
                                for cell in &row.cells {
                                    n += count_eqs(&cell.paragraphs);
                                }
                            }
                        }
                        Some(InlineControl::TextBox(tb)) => n += count_eqs(&tb.paragraphs),
                        Some(InlineControl::Shape(sh)) => n += count_eqs(&sh.paragraphs),
                        _ => {}
                    }
                }
            }
            n
        }

        // 1. Equations (verifying P0 tag ID 88 fix on real Hancom `.hwp` equation files!)
        for eq_file in ["eq-01.hwp", "equation-lim.hwp", "atop-equation-01.hwp"] {
            let p = samples_dir.join(eq_file);
            if p.exists() {
                let bytes = std::fs::read(&p).unwrap();
                let lossless = parse_hwp5_lossless(&bytes)
                    .unwrap_or_else(|e| panic!("failed to parse {eq_file}: {e}"));
                let eq_count: usize = lossless
                    .document
                    .sections
                    .iter()
                    .map(|s| count_eqs(&s.paragraphs))
                    .sum();
                assert!(
                    eq_count >= 1,
                    "real Hancom file {eq_file} must decode non-empty EQEDIT (tag 88) script!"
                );
            }
        }

        // 2. General real-world HWP5 corpus smoke & lossless integrity check
        for file in [
            "draw-group.hwp",
            "field-01.hwp",
            "field-01-memo.hwp",
            "footnote-01.hwp",
            "endnote-01.hwp",
            "form-01.hwp",
            "form-02.hwp",
            "inner-table-01.hwp",
            "pic-crop-01.hwp",
            "landscape-001.hwp",
            "hwpers_test4_complex_table.hwp",
            "hwp_table_test.hwp",
            "biz_plan.hwp",
            "issue5169_viewtext_changetracking.hwp",
            "loading-fail-01.hwp",
        ] {
            let p = samples_dir.join(file);
            if !p.exists() {
                continue;
            }
            let bytes = std::fs::read(&p).unwrap();
            let lossless = parse_hwp5_lossless(&bytes)
                .unwrap_or_else(|e| panic!("failed to parse real sample {file}: {e}"));
            assert!(
                !lossless.document.sections.is_empty(),
                "{file} must produce at least one section"
            );
            assert!(
                lossless
                    .doc_info_ext
                    .raw_provenance
                    .as_ref()
                    .is_some_and(|s| s.stream_seal.sealed),
                "{file} must seal DocInfo"
            );
            assert!(
                lossless
                    .section_defs
                    .get(&0)
                    .and_then(|d| d.raw_provenance.as_ref())
                    .is_some_and(|s| s.stream_seal.sealed),
                "{file} must seal Section0"
            );
        }

        // 3. Verify `landscape-001.hwp` landscape flag and `inner-table-01.hwp` nested tables
        let landscape_p = samples_dir.join("landscape-001.hwp");
        if landscape_p.exists() {
            let bytes = std::fs::read(&landscape_p).unwrap();
            let lossless = parse_hwp5_lossless(&bytes).expect("landscape-001");
            assert!(lossless.document.sections[0].page_def.landscape);
        }

        let inner_tbl_p = samples_dir.join("inner-table-01.hwp");
        if inner_tbl_p.exists() {
            let bytes = std::fs::read(&inner_tbl_p).unwrap();
            let lossless = parse_hwp5_lossless(&bytes).expect("inner-table-01");
            let has_nested = lossless
                .document
                .sections
                .iter()
                .flat_map(|s| &s.paragraphs)
                .flat_map(|p| p.tables())
                .flat_map(|t| &t.rows)
                .flat_map(|r| &r.cells)
                .any(|c| c.nested_tables().next().is_some());
            assert!(has_nested, "inner-table-01.hwp must decode nested tables");
        }
    }
}
