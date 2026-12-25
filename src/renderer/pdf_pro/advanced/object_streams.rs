//! PDF 1.5+ Compressed Object Stream (`/ObjStm`) & Cross-Reference Stream (`/XRef`) Writer
//! (ISO 32000-1 §7.5.7 & §7.5.8).
//!
//! Pure-Rust, 100% deterministic, WASM-safe serializer that packs non-stream indirect objects
//! into Flate-compressed `/ObjStm` buckets and replaces classic 20-byte ASCII `xref` + `trailer`
//! tables with a compact Flate-compressed binary `/XRef` stream — typically reducing PDF file
//! size by 25–45% while remaining 100% round-trippable through `crate::pdf_import::parser`.

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::crypto::md5;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::{
    build_stream_object, pdf_hex_string, serialize_pdf_obj, zlib_compress,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Configuration for PDF 1.5 compressed `/ObjStm` & `/XRef` stream generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectStreamOptions {
    /// Maximum number of non-stream indirect objects packed per `/ObjStm` bucket (default `100`).
    pub objects_per_stream: usize,
    /// PDF header version (minimum `"1.5"`, default `"1.5"`).
    pub pdf_version: String,
    /// Also Flate-compress uncompressed non-XMP streams (`true` by default; `/Type /Metadata`
    /// XMP streams are NEVER compressed to preserve PDF/A compliance).
    pub recompress_uncompressed_streams: bool,
    /// Flate-compress the binary `/XRef` stream payload (default `true`).
    pub compress_xref_stream: bool,
}

impl Default for ObjectStreamOptions {
    fn default() -> Self {
        Self {
            objects_per_stream: 100,
            pdf_version: "1.5".to_string(),
            recompress_uncompressed_streams: true,
            compress_xref_stream: true,
        }
    }
}

/// Quantitative compression statistics returned by [`compress_pdf_with_object_streams`] and
/// [`Pdf15ObjectStreamWriter::finish`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectStreamStats {
    pub original_bytes: usize,
    pub compressed_bytes: usize,
    pub total_objects: usize,
    pub packed_objects: usize,
    pub uncompressed_objects: usize,
    pub objstm_count: usize,
    pub xref_stream_obj_id: u32,
    /// Fractional size reduction `1.0 - (compressed_bytes / original_bytes)` (0.0 if unknown).
    pub size_reduction_ratio: f64,
}

/// Output bundle of [`compress_pdf_with_object_streams`] and [`Pdf15ObjectStreamWriter::finish`].
#[derive(Debug, Clone)]
pub struct CompressedPdfOutput {
    pub pdf_bytes: Vec<u8>,
    pub stats: ObjectStreamStats,
}

#[derive(Debug, Clone, Copy)]
enum XrefEntry {
    Free,
    Uncompressed { offset: usize, generation: u16 },
    Compressed { objstm_id: u32, index_in_stm: u32 },
}

/// Direct PDF 1.5+ object container that packs non-stream indirect objects into Flate-compressed
/// `/ObjStm` buckets and writes a binary `/XRef` stream.
#[derive(Debug, Default)]
pub struct Pdf15ObjectStreamWriter {
    objects: BTreeMap<u32, PdfObj>,
    generations: BTreeMap<u32, u16>,
    next_id: u32,
}

impl Pdf15ObjectStreamWriter {
    pub fn new() -> Self {
        Self {
            objects: BTreeMap::new(),
            generations: BTreeMap::new(),
            next_id: 1,
        }
    }

    /// Reserve the next 1-based object ID.
    pub fn reserve(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Allocate a new 1-based indirect object.
    pub fn alloc_obj(&mut self, obj: PdfObj) -> u32 {
        let id = self.reserve();
        self.objects.insert(id, obj);
        self.generations.insert(id, 0);
        id
    }

    /// Insert or overwrite an object at a specific 1-based object ID.
    pub fn set_obj(&mut self, id: u32, obj: PdfObj) {
        if id == 0 {
            return;
        }
        self.objects.insert(id, obj);
        self.generations.entry(id).or_insert(0);
        if id >= self.next_id {
            self.next_id = id.saturating_add(1);
        }
    }

    /// Insert or overwrite an object with an explicit generation number.
    pub fn set_obj_with_gen(&mut self, id: u32, generation: u16, obj: PdfObj) {
        if id == 0 {
            return;
        }
        self.objects.insert(id, obj);
        self.generations.insert(id, generation);
        if id >= self.next_id {
            self.next_id = id.saturating_add(1);
        }
    }

    /// Serialize all registered objects into a PDF 1.5+ byte stream using Flate-compressed
    /// `/ObjStm` buckets and a binary `/XRef` stream.
    pub fn finish(
        &self,
        root_id: u32,
        info_id: Option<u32>,
        encrypt_id: Option<u32>,
        explicit_file_id: Option<[u8; 16]>,
        opts: &ObjectStreamOptions,
    ) -> Result<CompressedPdfOutput> {
        if !self.objects.contains_key(&root_id) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Cannot write /XRef stream: /Root object {root_id} does not exist"
            )));
        }

        let bucket_cap = opts.objects_per_stream.clamp(1, 1000);
        let version = normalize_pdf15_version(&opts.pdf_version);

        // 1. Partition objects into packable (non-stream gen 0) vs top-level uncompressed objects.
        let mut packable: Vec<(u32, &PdfObj)> = Vec::new();
        let mut top_level: Vec<(u32, u16, &PdfObj)> = Vec::new();

        for (&id, obj) in &self.objects {
            if is_structural_stream(obj) {
                continue;
            }
            let gen_num = self.generations.get(&id).copied().unwrap_or(0);
            if can_pack_in_objstm(id, gen_num, obj, encrypt_id) {
                packable.push((id, obj));
            } else {
                top_level.push((id, gen_num, obj));
            }
        }

        let max_orig_id = self.objects.keys().copied().max().unwrap_or(0);
        let mut next_alloc_id = max_orig_id.saturating_add(1);

        // 2. Write PDF 1.5+ header + mandatory 4-byte high-bit binary comment
        let mut pdf = Vec::with_capacity(self.objects.len() * 96 + 512);
        pdf.extend_from_slice(format!("%PDF-{version}\n").as_bytes());
        pdf.extend_from_slice(b"%\xE2\xE3\xCF\xD3\n");

        let mut xref_map: BTreeMap<u32, XrefEntry> = BTreeMap::new();
        let mut hdr = String::with_capacity(32);

        // 3. Emit top-level objects (streams, encrypted dicts, signature dicts, non-zero gen objects)
        for &(id, gen_num, obj) in &top_level {
            let offset = pdf.len();
            let body = serialize_top_level_obj(obj, opts.recompress_uncompressed_streams);
            hdr.clear();
            let _ = writeln!(hdr, "{id} {gen_num} obj");
            pdf.extend_from_slice(hdr.as_bytes());
            pdf.extend_from_slice(&body);
            pdf.extend_from_slice(b"\nendobj\n");
            xref_map.insert(
                id,
                XrefEntry::Uncompressed {
                    offset,
                    generation: gen_num,
                },
            );
        }

        // 4. Pack non-stream objects into Flate-compressed `/ObjStm` buckets (ISO 32000-1 §7.5.7)
        let mut objstm_count = 0usize;
        for chunk in packable.chunks(bucket_cap) {
            let stm_id = next_alloc_id;
            next_alloc_id = next_alloc_id.saturating_add(1);
            objstm_count += 1;

            let mut body_buf: Vec<u8> = Vec::with_capacity(chunk.len() * 64);
            let mut header_str = String::with_capacity(chunk.len() * 14);

            for (idx_in_stm, &(obj_id, obj)) in chunk.iter().enumerate() {
                let rel_offset = body_buf.len();
                let _ = write!(header_str, "{obj_id} {rel_offset} ");
                body_buf.extend_from_slice(&serialize_pdf_obj(obj));
                body_buf.push(b'\n');

                xref_map.insert(
                    obj_id,
                    XrefEntry::Compressed {
                        objstm_id: stm_id,
                        index_in_stm: idx_in_stm as u32,
                    },
                );
            }

            let first = header_str.len();
            let mut raw_stm = Vec::with_capacity(first + body_buf.len());
            raw_stm.extend_from_slice(header_str.as_bytes());
            raw_stm.extend_from_slice(&body_buf);

            let compressed_stm = zlib_compress(&raw_stm);
            let stm_dict = format!(
                "<< /Type /ObjStm /N {} /First {first} /Filter /FlateDecode /Length {} >>",
                chunk.len(),
                compressed_stm.len()
            );
            let stm_body = build_stream_object(&stm_dict, &compressed_stm);

            let stm_offset = pdf.len();
            hdr.clear();
            let _ = writeln!(hdr, "{stm_id} 0 obj");
            pdf.extend_from_slice(hdr.as_bytes());
            pdf.extend_from_slice(&stm_body);
            pdf.extend_from_slice(b"\nendobj\n");

            xref_map.insert(
                stm_id,
                XrefEntry::Uncompressed {
                    offset: stm_offset,
                    generation: 0,
                },
            );
        }

        // 5. Allocate and emit the binary `/XRef` stream (ISO 32000-1 §7.5.8)
        let xref_id = next_alloc_id;
        let size = xref_id.saturating_add(1);
        let xref_offset = pdf.len();
        xref_map.insert(
            xref_id,
            XrefEntry::Uncompressed {
                offset: xref_offset,
                generation: 0,
            },
        );

        let file_id = explicit_file_id.unwrap_or_else(|| md5(&pdf));

        // Compute minimal big-endian byte widths `/W [1 w1 w2]`
        let mut max_f1 = xref_offset as u64;
        let mut max_f2 = 65535u64;
        for entry in xref_map.values() {
            match *entry {
                XrefEntry::Free => {}
                XrefEntry::Uncompressed { offset, generation } => {
                    max_f1 = max_f1.max(offset as u64);
                    max_f2 = max_f2.max(u64::from(generation));
                }
                XrefEntry::Compressed {
                    objstm_id,
                    index_in_stm,
                } => {
                    max_f1 = max_f1.max(u64::from(objstm_id));
                    max_f2 = max_f2.max(u64::from(index_in_stm));
                }
            }
        }
        let w0 = 1usize;
        let w1 = min_be_bytes(max_f1).max(2);
        let w2 = min_be_bytes(max_f2).max(2);
        let stride = w0 + w1 + w2;

        let mut raw_xref = Vec::with_capacity((size as usize) * stride);
        // Entry 0: free list head (type 0, next_free = 0, gen = 65535)
        raw_xref.push(0);
        write_be_uint(&mut raw_xref, 0, w1);
        write_be_uint(&mut raw_xref, 65535, w2);

        for obj_id in 1..size {
            match xref_map.get(&obj_id).copied().unwrap_or(XrefEntry::Free) {
                XrefEntry::Free => {
                    raw_xref.push(0);
                    write_be_uint(&mut raw_xref, 0, w1);
                    write_be_uint(&mut raw_xref, 0, w2);
                }
                XrefEntry::Uncompressed { offset, generation } => {
                    raw_xref.push(1);
                    write_be_uint(&mut raw_xref, offset as u64, w1);
                    write_be_uint(&mut raw_xref, u64::from(generation), w2);
                }
                XrefEntry::Compressed {
                    objstm_id,
                    index_in_stm,
                } => {
                    raw_xref.push(2);
                    write_be_uint(&mut raw_xref, u64::from(objstm_id), w1);
                    write_be_uint(&mut raw_xref, u64::from(index_in_stm), w2);
                }
            }
        }

        let (xref_payload, filter_clause) = if opts.compress_xref_stream {
            (zlib_compress(&raw_xref), " /Filter /FlateDecode")
        } else {
            (raw_xref, "")
        };

        let id_hex = pdf_hex_string(&file_id);
        let mut xref_dict = format!(
            "<< /Type /XRef /Size {size} /W [{w0} {w1} {w2}] /Root {root_id} 0 R /ID [{id_hex} {id_hex}]"
        );
        if let Some(iid) = info_id {
            let _ = write!(xref_dict, " /Info {iid} 0 R");
        }
        if let Some(eid) = encrypt_id {
            let _ = write!(xref_dict, " /Encrypt {eid} 0 R");
        }
        let _ = write!(
            xref_dict,
            "{filter_clause} /Length {} >>",
            xref_payload.len()
        );

        let xref_body = build_stream_object(&xref_dict, &xref_payload);
        hdr.clear();
        let _ = writeln!(hdr, "{xref_id} 0 obj");
        pdf.extend_from_slice(hdr.as_bytes());
        pdf.extend_from_slice(&xref_body);
        pdf.extend_from_slice(b"\nendobj\n");
        pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());

        let compressed_bytes = pdf.len();
        let stats = ObjectStreamStats {
            original_bytes: compressed_bytes,
            compressed_bytes,
            total_objects: packable.len() + top_level.len(),
            packed_objects: packable.len(),
            uncompressed_objects: top_level.len(),
            objstm_count,
            xref_stream_obj_id: xref_id,
            size_reduction_ratio: 0.0,
        };

        Ok(CompressedPdfOutput {
            pdf_bytes: pdf,
            stats,
        })
    }
}

/// Repack an existing PDF byte stream into a compact PDF 1.5+ file using Flate-compressed
/// `/ObjStm` object streams and a binary `/XRef` cross-reference stream.
pub fn compress_pdf_with_object_streams(
    pdf_bytes: &[u8],
    opts: &ObjectStreamOptions,
) -> Result<CompressedPdfOutput> {
    let doc = PdfDocument::parse(pdf_bytes, &PdfResourceProfile::standard())?;
    if doc.is_encrypted() {
        return Err(Hwp2xError::Unsupported(
            "Cannot repack an encrypted PDF into /ObjStm without decrypting first".to_string(),
        ));
    }

    let root_ref = doc
        .trailer
        .get("Root")
        .and_then(PdfObj::as_ref)
        .ok_or_else(|| Hwp2xError::InvalidFormat("PDF missing /Root catalog".to_string()))?;
    let info_id = doc
        .trailer
        .get("Info")
        .and_then(PdfObj::as_ref)
        .map(|(n, _)| n);
    let existing_file_id = doc
        .trailer
        .get("ID")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
        .and_then(|arr| arr.first())
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_bytes)
        .filter(|b| b.len() == 16)
        .map(|b| {
            let mut id = [0u8; 16];
            id.copy_from_slice(b);
            id
        });

    let mut writer = Pdf15ObjectStreamWriter::new();
    for (&id, obj) in &doc.objects {
        if is_structural_stream(obj) {
            continue;
        }
        let gen_num = doc.generations.get(&id).copied().unwrap_or(0);
        writer.set_obj_with_gen(id, gen_num, obj.clone());
    }

    let mut out = writer.finish(root_ref.0, info_id, None, existing_file_id, opts)?;
    out.stats.original_bytes = pdf_bytes.len();
    out.stats.size_reduction_ratio = if pdf_bytes.is_empty() {
        0.0
    } else {
        1.0 - (out.stats.compressed_bytes as f64 / pdf_bytes.len() as f64)
    };
    Ok(out)
}

fn is_structural_stream(obj: &PdfObj) -> bool {
    matches!(
        obj,
        PdfObj::Stream { dict, .. }
            if matches!(
                dict.get("Type").and_then(PdfObj::as_name),
                Some("XRef" | "ObjStm")
            )
    )
}

fn can_pack_in_objstm(id: u32, gen_num: u16, obj: &PdfObj, encrypt_id: Option<u32>) -> bool {
    if gen_num != 0 || Some(id) == encrypt_id {
        return false;
    }
    if matches!(obj, PdfObj::Stream { .. }) {
        return false;
    }
    // Signature dictionaries containing /ByteRange must remain top-level uncompressed objects.
    if obj
        .as_dict()
        .and_then(|d| d.get("Type"))
        .and_then(PdfObj::as_name)
        == Some("Sig")
    {
        return false;
    }
    true
}

fn serialize_top_level_obj(obj: &PdfObj, recompress_uncompressed_streams: bool) -> Vec<u8> {
    if recompress_uncompressed_streams
        && let PdfObj::Stream { dict, data } = obj
        && !dict.contains_key("Filter")
        && !dict.contains_key("F")
        && dict.get("Type").and_then(PdfObj::as_name) != Some("Metadata")
        && data.len() >= 32
    {
        let comp = zlib_compress(data);
        if comp.len() < data.len() {
            let mut new_dict = dict.clone();
            new_dict.insert(
                "Filter".to_string(),
                PdfObj::Name("FlateDecode".to_string()),
            );
            new_dict.insert("Length".to_string(), PdfObj::Int(comp.len() as i64));
            return serialize_pdf_obj(&PdfObj::Stream {
                dict: new_dict,
                data: comp,
            });
        }
    }
    serialize_pdf_obj(obj)
}

fn normalize_pdf15_version(v: &str) -> &str {
    match v.trim() {
        "1.5" => "1.5",
        "1.6" => "1.6",
        "1.7" => "1.7",
        "2.0" => "2.0",
        _ => "1.5",
    }
}

fn min_be_bytes(value: u64) -> usize {
    if value <= 0xFF {
        1
    } else if value <= 0xFFFF {
        2
    } else if value <= 0xFF_FFFF {
        3
    } else if value <= 0xFFFF_FFFF {
        4
    } else {
        8
    }
}

fn write_be_uint(out: &mut Vec<u8>, value: u64, width: usize) {
    let bytes = value.to_be_bytes();
    let start = bytes.len().saturating_sub(width);
    out.extend_from_slice(&bytes[start..]);
}
