//! Complete HML `<TAIL>` parser (`BINDATASTORAGE` with bounded Base64 + deflate/zlib, and opaque `SCRIPTCODE`).

use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataBytes, BinDataCompression, BinDataItem, BinDataStatus, BinDataType, DocInfo, DocInfoExt,
    RichBinDataItem, UnknownPreservation,
};
use crate::parser::hml::common::{
    attr_bool, attr_str, attr_u16, capture_unknown_element, read_element_text, tag_upper,
};
use base64::Engine;
use flate2::read::{DeflateDecoder, ZlibDecoder};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::io::Read;

/// Mutable target context populated by `<TAIL>`.
pub struct TailOutput<'a> {
    pub doc_info: &'a mut DocInfo,
    pub doc_info_ext: &'a mut DocInfoExt,
    pub preservation: &'a mut UnknownPreservation,
    pub max_depth: usize,
    pub max_bin_data_bytes: usize,
}

/// Parse `<TAIL>...</TAIL>` (or empty `<TAIL/>`).
pub fn parse_tail(
    reader: &mut Reader<&[u8]>,
    is_empty: bool,
    out: &mut TailOutput<'_>,
    depth: usize,
) -> Result<()> {
    if is_empty {
        return Ok(());
    }
    if depth > out.max_depth {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HML XML nesting depth exceeds limit ({})",
            out.max_depth
        )));
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "BINDATASTORAGE" => parse_bin_data_storage(reader, out, depth + 1)?,
                    "SCRIPTCODE" => {
                        let captured =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation
                            .extra_streams
                            .insert("HML/SCRIPTCODE".to_string(), captured.raw_xml.into_bytes());
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "BINDATASTORAGE" => {}
                    "SCRIPTCODE" => {
                        let captured =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation
                            .extra_streams
                            .insert("HML/SCRIPTCODE".to_string(), captured.raw_xml.into_bytes());
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "TAIL" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_bin_data_storage(
    reader: &mut Reader<&[u8]>,
    out: &mut TailOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "BINDATA" {
                    let payload = read_element_text(reader, "BINDATA", depth + 1, out.max_depth)?;
                    process_bin_data(&e, &payload, out)?;
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "BINDATA" {
                    process_bin_data(&e, "", out)?;
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "BINDATASTORAGE" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn process_bin_data(e: &BytesStart<'_>, payload: &str, out: &mut TailOutput<'_>) -> Result<()> {
    let id = attr_u16(e, "Id").unwrap_or((out.doc_info.bin_data.len() + 1) as u16);
    let encoding = attr_str(e, "Encoding").unwrap_or_else(|| "Base64".to_string());
    let compress = attr_bool(e, "Compress").unwrap_or(false);

    if !encoding.eq_ignore_ascii_case("Base64") && !encoding.is_empty() {
        return Err(Hwp2xError::Unsupported(format!(
            "Unsupported HML BINDATA encoding: {encoding}"
        )));
    }

    let cleaned: String = payload
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    // Bounded pre-check before base64 decoding (base64 expands 3 bytes -> 4 chars)
    let estimated_decoded = (cleaned.len() / 4).saturating_mul(3) + 3;
    if !compress && estimated_decoded > out.max_bin_data_bytes.saturating_add(4) {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HML BINDATA id={id} exceeds maximum allowed payload size ({} bytes)",
            out.max_bin_data_bytes
        )));
    }

    let raw_decoded = if cleaned.is_empty() {
        Vec::new()
    } else {
        base64::engine::general_purpose::STANDARD
            .decode(cleaned.as_bytes())
            .or_else(|_| {
                base64::engine::general_purpose::STANDARD_NO_PAD.decode(cleaned.as_bytes())
            })
            .map_err(|err| {
                Hwp2xError::InvalidFormat(format!("Invalid Base64 in HML BINDATA id={id}: {err}"))
            })?
    };

    let data = if compress && !raw_decoded.is_empty() {
        bounded_decompress(&raw_decoded, out.max_bin_data_bytes, id)?
    } else {
        if raw_decoded.len() > out.max_bin_data_bytes {
            return Err(Hwp2xError::InvalidFormat(format!(
                "HML BINDATA id={id} exceeds maximum allowed payload size ({} bytes)",
                out.max_bin_data_bytes
            )));
        }
        raw_decoded
    };

    let detected_ext = detect_binary_ext(&data);

    // Update existing rich_bin_data entry or insert new one
    if let Some(rich) = out
        .doc_info_ext
        .rich_bin_data
        .iter_mut()
        .find(|item| item.storage_id == id || item.id == id)
    {
        if rich.extension.is_empty() {
            rich.extension = detected_ext.to_string();
        }
        rich.compression = if compress {
            BinDataCompression::Compress
        } else {
            BinDataCompression::NoCompress
        };
        rich.status = BinDataStatus::Success;
        rich.bytes = BinDataBytes::Loaded(data.clone());
    } else {
        out.doc_info_ext.rich_bin_data.push(RichBinDataItem {
            id,
            data_type: BinDataType::Embedding,
            compression: if compress {
                BinDataCompression::Compress
            } else {
                BinDataCompression::NoCompress
            },
            status: BinDataStatus::Success,
            abs_path: None,
            rel_path: None,
            storage_id: id,
            extension: detected_ext.to_string(),
            bytes: BinDataBytes::Loaded(data.clone()),
            raw_data: None,
        });
    }

    // Update existing legacy doc_info.bin_data entry or insert new one
    if let Some(item) = out.doc_info.bin_data.iter_mut().find(|item| item.id == id) {
        if item.ext.is_empty() {
            item.ext = detected_ext.to_string();
        }
        item.data = data;
    } else {
        let ext = detected_ext.to_string();
        let name = if ext.is_empty() {
            format!("BIN{id:04X}")
        } else {
            format!("BIN{id:04X}.{ext}")
        };
        out.doc_info.bin_data.push(BinDataItem {
            id,
            name,
            ext,
            data,
        });
    }

    Ok(())
}

/// Bounded decompression: tries raw deflate first (Hancom HML standard), falling back to zlib.
fn bounded_decompress(compressed: &[u8], max_bytes: usize, id: u16) -> Result<Vec<u8>> {
    let try_raw = || -> std::result::Result<Vec<u8>, std::io::Error> {
        let mut decoder =
            DeflateDecoder::new(compressed).take((max_bytes as u64).saturating_add(1));
        let mut out = Vec::new();
        decoder.read_to_end(&mut out)?;
        Ok(out)
    };
    let try_zlib = || -> std::result::Result<Vec<u8>, std::io::Error> {
        let mut decoder = ZlibDecoder::new(compressed).take((max_bytes as u64).saturating_add(1));
        let mut out = Vec::new();
        decoder.read_to_end(&mut out)?;
        Ok(out)
    };

    let bytes = try_raw().or_else(|_| try_zlib()).map_err(|err| {
        Hwp2xError::InvalidFormat(format!(
            "Failed to decompress HML BINDATA id={id} (raw-deflate/zlib): {err}"
        ))
    })?;

    if bytes.len() > max_bytes {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Decompressed HML BINDATA id={id} exceeds maximum size limit ({max_bytes} bytes)"
        )));
    }
    Ok(bytes)
}

fn detect_binary_ext(data: &[u8]) -> &'static str {
    if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        "png"
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        "gif"
    } else if data.starts_with(b"BM") {
        "bmp"
    } else if data.len() >= 44 && &data[40..44] == b" EMF" {
        "emf"
    } else if data.starts_with(&[0xD7, 0xCD, 0xC6, 0x9A]) {
        "wmf"
    } else {
        "bin"
    }
}
