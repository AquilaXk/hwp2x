use super::*;
use crate::model::{
    ApplyPageTarget, BinDataBytes, BinDataItem, CommonObjAttr, Document, DocumentLossless,
    DrawingGeometry, EmfObject, FillBrush, FootnoteObject, HeaderFooter, ImageFill, ImageFillMode,
    InlineControl, MasterPage, OleObject, Paragraph, ParagraphExt, PictureObject, RectShape,
    RichBinDataItem, RichBorderFill, RichBulletDef, RichInlineControl, RichPictureObject,
    RichShapeObject, Run, ShapeComponentAttr, ShapeKind, ShapeObject, Table, TextBoxObject,
    TextWrapMode, UnknownXmlElement, VideoObject, WatermarkSpec,
};
use crate::parser::hwp5::parse_hwp5;
use crate::parser::hwpx::parse_hwpx;
use crate::serializer::hwp5::serialize_hwp5;
use crate::serializer::hwpx::serialize_hwpx;
use crate::serializer::pro::crc32_ieee;
use crate::units::HwpUnit;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use zip::ZipArchive;

/// Deterministic xorshift64 pseudo-random byte generator for incompressible-data tests.
fn deterministic_prng_bytes(len: usize, mut seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.push((seed & 0xFF) as u8);
    }
    out
}

/// Build a valid minimal PNG image (uncompressed zlib level 0 IDAT + optional tEXt/tIME chunks)
/// so lossless re-packing tests operate on a 100% spec-valid PNG binary.
fn build_synthetic_png(width: u32, height: u32, add_metadata: bool) -> Vec<u8> {
    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let crc_start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let crc = crc32_ieee(&out[crc_start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    // IHDR: 8-bit RGB (color type 2)
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(2); // RGB
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_chunk(&mut out, b"IHDR", &ihdr);

    if add_metadata {
        let mut text = b"Comment\0".to_vec();
        text.extend_from_slice(&[b'X'; 128]);
        push_chunk(&mut out, b"tEXt", &text);
        push_chunk(&mut out, b"tIME", &[0x07, 0xEA, 12, 21, 14, 0, 0]);
    }

    // Raw scanlines: filter byte 0 + repeating RGB gradient pixels
    let row_len = 1 + (width as usize) * 3;
    let mut raw_pixels = Vec::with_capacity(row_len * (height as usize));
    for y in 0..height {
        raw_pixels.push(0); // None filter
        for x in 0..width {
            raw_pixels.push(((x + y) & 0x0F) as u8 * 16);
            raw_pixels.push(((y * 2) & 0x0F) as u8 * 16);
            raw_pixels.push(64);
        }
    }

    // Store with Compression::none() (level 0) split into two IDAT chunks so best-level recompression shrinks dramatically.
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::none());
    enc.write_all(&raw_pixels).expect("zlib none");
    let zbytes = enc.finish().expect("zlib finish");
    let split = zbytes.len() / 2;
    push_chunk(&mut out, b"IDAT", &zbytes[..split]);
    push_chunk(&mut out, b"IDAT", &zbytes[split..]);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

/// Build a valid 24-bit BI_RGB BMP image with optional trailing forensic slack bytes.
fn build_synthetic_bmp(width: u32, height: u32, trailing_slack: &[u8]) -> Vec<u8> {
    let stride = (width as usize * 3).div_ceil(4) * 4;
    let pixel_bytes = stride * (height as usize);
    let file_size = 54 + pixel_bytes;

    let mut out = Vec::with_capacity(file_size + trailing_slack.len());
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bpp
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    // Pixel data
    out.resize(file_size, 0x3C);
    // Optional trailing slack
    out.extend_from_slice(trailing_slack);
    out
}

/// Construct a deliberately dirty ZIP archive containing non-epoch timestamps, `0x5455` UT &
/// `0x7875` ux UID/GID extra fields, non-0644 permissions, non-canonical entry order, and a
/// non-empty EOCD comment.
fn build_dirty_hwpx_zip() -> Vec<u8> {
    let entries: Vec<(&str, &[u8], u16)> = vec![
        ("Preview/PrvText.txt", b"preview text", 8),
        ("Contents/section0.xml", b"<hs:sec><hp:p merged=\"0\" id=\"1\"><hp:run charPrIDRef=\"0\"><hp:t>Hello</hp:t></hp:run></hp:p></hs:sec>", 8),
        ("mimetype", b"application/hwp+zip", 0),
        ("version.xml", b"<hv:HCFVersion minor=\"1\" major=\"5\"/>", 8),
        ("META-INF/container.xml", b"<ocf:container/>", 8),
        ("Contents/header.xml", b"<hh:head secCnt=\"1\" version=\"1.4\"/>", 8),
    ];

    // Extra field with UT (0x5455, 5 bytes) + ux UID/GID (0x7875, 11 bytes)
    let mut dirty_extra = Vec::new();
    dirty_extra.extend_from_slice(&0x5455u16.to_le_bytes());
    dirty_extra.extend_from_slice(&5u16.to_le_bytes());
    dirty_extra.extend_from_slice(&[0x01, 0x78, 0x56, 0x34, 0x12]);
    dirty_extra.extend_from_slice(&0x7875u16.to_le_bytes());
    dirty_extra.extend_from_slice(&11u16.to_le_bytes());
    dirty_extra.extend_from_slice(&[
        0x01, 0x04, 0xE8, 0x03, 0x00, 0x00, 0x04, 0xE8, 0x03, 0x00, 0x00,
    ]);

    let mut out = Vec::new();
    let mut cd_records = Vec::new();

    for (name, data, method) in entries {
        let offset = out.len() as u32;
        let crc = crc32_ieee(data);
        let payload = if method == 8 {
            let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data).unwrap();
            enc.finish().unwrap()
        } else {
            data.to_vec()
        };

        // LFH with non-epoch DOS time 0x5A21, date 0x5891 (2024-04-17) and dirty extra fields
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0x5A21u16.to_le_bytes());
        out.extend_from_slice(&0x5891u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(dirty_extra.len() as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&dirty_extra);
        out.extend_from_slice(&payload);

        cd_records.push((
            name,
            method,
            crc,
            payload.len() as u32,
            data.len() as u32,
            offset,
        ));
    }

    let cd_offset = out.len() as u32;
    let count = cd_records.len() as u16;
    for (name, method, crc, comp_len, uncomp_len, lfh_off) in cd_records {
        out.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // DOS host instead of Unix
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0x5A21u16.to_le_bytes());
        out.extend_from_slice(&0x5891u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&comp_len.to_le_bytes());
        out.extend_from_slice(&uncomp_len.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(dirty_extra.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(0o100755u32 << 16).to_le_bytes()); // 0755 instead of 0644
        out.extend_from_slice(&lfh_off.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&dirty_extra);
    }

    let cd_size = (out.len() as u32) - cd_offset;
    let comment = b"host-leaked-comment";
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);
    out
}

/// Build a synthetic fragmented MS-CFB v3 container with interleaved/reversed sector chains,
/// freed sectors holding forensic secrets, orphan allocated sectors, and deleted dir entries.
fn build_fragmented_leaky_cfb(
    regular_a: &[u8],
    regular_b: &[u8],
    mini_a: &[u8],
    secret_free: &[u8],
    secret_deleted_name: &str,
) -> Vec<u8> {
    // Sector layout (all 512 bytes):
    // 0: regular_a[1024..1536]  (fragmented out of order!)
    // 1: FREESECT with secret_free forensic leak
    // 2: regular_b[512..1024]
    // 3: regular_a[0..512]
    // 4: ORPHAN sector (marked ENDOFCHAIN in FAT but unreachable) with forensic leak
    // 5: regular_b[0..512]
    // 6: regular_a[512..1024]
    // 7: regular_a[1536..2048] + tail slack bytes!
    // 8..=13: rest of regular_a / regular_b (to exceed 4096 bytes each!)
    // Let's construct general interleaved chains cleanly for arbitrary regular_a/regular_b >= 4096 bytes.
    let sec_sz = CFB_V3_SECTOR_SIZE;
    let chunks_a: Vec<[u8; 512]> = regular_a
        .chunks(sec_sz)
        .enumerate()
        .map(|(i, c)| {
            let mut s = [0u8; 512];
            s[..c.len()].copy_from_slice(c);
            if i + 1 == regular_a.len().div_ceil(sec_sz) && c.len() < sec_sz {
                // Inject non-zero tail slack into last sector of regular_a!
                for b in &mut s[c.len()..] {
                    *b = 0xAA;
                }
            }
            s
        })
        .collect();
    let chunks_b: Vec<[u8; 512]> = regular_b
        .chunks(sec_sz)
        .map(|c| {
            let mut s = [0u8; 512];
            s[..c.len()].copy_from_slice(c);
            s
        })
        .collect();

    let mut sectors: Vec<[u8; 512]> = Vec::new();
    let mut fat: Vec<u32> = Vec::new();

    // Interleave regular_a (in reverse chunk order!) with FREESECT & regular_b chunks!
    let mut a_sids = vec![0u32; chunks_a.len()];
    let mut b_sids = vec![0u32; chunks_b.len()];

    // Inject 1 FREESECT with forensic secret first.
    let mut leak_sec = [0u8; 512];
    let copy_len = secret_free.len().min(512);
    leak_sec[..copy_len].copy_from_slice(&secret_free[..copy_len]);
    sectors.push(leak_sec);
    fat.push(FREESECT);

    // Inject 1 ORPHAN sector (marked ENDOFCHAIN, unreachable).
    let mut orphan_sec = [0u8; 512];
    orphan_sec[..16].copy_from_slice(b"ORPHAN_SECRET_99");
    sectors.push(orphan_sec);
    fat.push(ENDOFCHAIN);

    let max_chunks = chunks_a.len().max(chunks_b.len());
    for i in 0..max_chunks {
        // Place chunks_a in reverse order so every hop is non-contiguous!
        if i < chunks_a.len() {
            let rev_idx = chunks_a.len() - 1 - i;
            let sid = sectors.len() as u32;
            sectors.push(chunks_a[rev_idx]);
            fat.push(ENDOFCHAIN);
            a_sids[rev_idx] = sid;
        }
        if i < chunks_b.len() {
            let sid = sectors.len() as u32;
            sectors.push(chunks_b[i]);
            fat.push(ENDOFCHAIN);
            b_sids[i] = sid;
        }
    }

    // Wire FAT chains for regular_a and regular_b.
    for w in a_sids.windows(2) {
        fat[w[0] as usize] = w[1];
    }
    for w in b_sids.windows(2) {
        fat[w[0] as usize] = w[1];
    }

    // MiniStream containing mini_a + an unreferenced leaky mini-sector #2 + tail slack.
    let mut mini_stream = [0u8; 512];
    let mlen = mini_a.len().min(128);
    mini_stream[..mlen].copy_from_slice(&mini_a[..mlen]);
    // Inject forensic bytes into mini_a tail slack (if mlen < 64 or < 128) and mini-sector 3.
    let mini_used = mlen.div_ceil(64).max(1);
    if mlen < mini_used * 64 {
        for b in &mut mini_stream[mlen..mini_used * 64] {
            *b = 0xCC;
        }
    }
    mini_stream[192..210].copy_from_slice(b"MINI_LEAK_PAYLOAD!");
    let ms_sid = sectors.len() as u32;
    sectors.push(mini_stream);
    fat.push(ENDOFCHAIN);

    // MiniFAT sector
    let mut mf_sec = [0u8; 512];
    let mut mf_entries = vec![FREESECT; 128];
    for (i, entry) in mf_entries.iter_mut().enumerate().take(mini_used) {
        *entry = if i + 1 < mini_used {
            (i + 1) as u32
        } else {
            ENDOFCHAIN
        };
    }
    for (i, &v) in mf_entries.iter().enumerate() {
        mf_sec[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let mf_sid = sectors.len() as u32;
    sectors.push(mf_sec);
    fat.push(ENDOFCHAIN);

    // Directory sector (4 entries):
    // 0: Root Entry (child = 2)
    // 1: StreamA (left = NOSTREAM, right = NOSTREAM)
    // 2: StreamB (left = 1, right = 3)
    // 3: MiniStreamSmall (left = NOSTREAM, right = NOSTREAM)
    // Directory sector 2 (entry 4): DELETED entry with residual secret name!
    let make_dir =
        |name: &str, obj_type: u8, left: u32, right: u32, child: u32, start: u32, size: u32| {
            let mut rec = [0u8; 128];
            let u16s: Vec<u16> = name.encode_utf16().take(31).collect();
            for (i, &cu) in u16s.iter().enumerate() {
                rec[i * 2..i * 2 + 2].copy_from_slice(&cu.to_le_bytes());
            }
            rec[64..66].copy_from_slice(&(((u16s.len() + 1) * 2) as u16).to_le_bytes());
            rec[66] = obj_type;
            rec[67] = 1;
            rec[68..72].copy_from_slice(&left.to_le_bytes());
            rec[72..76].copy_from_slice(&right.to_le_bytes());
            rec[76..80].copy_from_slice(&child.to_le_bytes());
            rec[116..120].copy_from_slice(&start.to_le_bytes());
            rec[120..124].copy_from_slice(&size.to_le_bytes());
            rec
        };

    // Note MS-CFB BST order by UTF-16 length then uppercase:
    // "MiniS" (len 5) < "StreamA" (len 7) < "StreamB" (len 7)
    let mut dir_sec0 = [0u8; 512];
    dir_sec0[0..128].copy_from_slice(&make_dir(
        "Root Entry",
        5,
        NOSTREAM,
        NOSTREAM,
        1,
        ms_sid,
        256,
    ));
    dir_sec0[128..256].copy_from_slice(&make_dir(
        "StreamA",
        2,
        3,
        2,
        NOSTREAM,
        a_sids[0],
        regular_a.len() as u32,
    ));
    dir_sec0[256..384].copy_from_slice(&make_dir(
        "StreamB",
        2,
        NOSTREAM,
        NOSTREAM,
        NOSTREAM,
        b_sids[0],
        regular_b.len() as u32,
    ));
    dir_sec0[384..512].copy_from_slice(&make_dir(
        "MiniS",
        2,
        NOSTREAM,
        NOSTREAM,
        NOSTREAM,
        0,
        mini_a.len() as u32,
    ));

    let mut dir_sec1 = [0u8; 512];
    // Entry 4: deleted entry (obj_type = 0) with lingering secret name bytes!
    let mut deleted_rec = make_dir(secret_deleted_name, 0, NOSTREAM, NOSTREAM, NOSTREAM, 0, 0);
    deleted_rec[66] = 0; // Unallocated / deleted
    dir_sec1[0..128].copy_from_slice(&deleted_rec);
    for slot in 1..4 {
        let off = slot * 128;
        dir_sec1[off + 68..off + 72].copy_from_slice(&NOSTREAM.to_le_bytes());
        dir_sec1[off + 72..off + 76].copy_from_slice(&NOSTREAM.to_le_bytes());
        dir_sec1[off + 76..off + 80].copy_from_slice(&NOSTREAM.to_le_bytes());
    }

    let dir_sid0 = sectors.len() as u32;
    let dir_sid1 = dir_sid0 + 1;
    sectors.push(dir_sec0);
    fat.push(dir_sid1);
    sectors.push(dir_sec1);
    fat.push(ENDOFCHAIN);

    // Emit single FAT sector (total sectors << 128).
    let fat_sid = sectors.len() as u32;
    fat.push(FATSECT);
    while fat.len() < 128 {
        fat.push(FREESECT);
    }
    let mut fat_sec = [0u8; 512];
    for (i, &v) in fat.iter().enumerate() {
        fat_sec[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    sectors.push(fat_sec);

    // Header
    let mut hdr = [0u8; 512];
    hdr[0..8].copy_from_slice(&CFB_MAGIC);
    hdr[24..26].copy_from_slice(&0x003Eu16.to_le_bytes());
    hdr[26..28].copy_from_slice(&0x0003u16.to_le_bytes());
    hdr[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
    hdr[30..32].copy_from_slice(&9u16.to_le_bytes());
    hdr[32..34].copy_from_slice(&6u16.to_le_bytes());
    hdr[44..48].copy_from_slice(&1u32.to_le_bytes());
    hdr[48..52].copy_from_slice(&dir_sid0.to_le_bytes());
    hdr[56..60].copy_from_slice(&4096u32.to_le_bytes());
    hdr[60..64].copy_from_slice(&mf_sid.to_le_bytes());
    hdr[64..68].copy_from_slice(&1u32.to_le_bytes());
    hdr[68..72].copy_from_slice(&ENDOFCHAIN.to_le_bytes());
    hdr[72..76].copy_from_slice(&0u32.to_le_bytes());
    for slot in 0..109 {
        let v = if slot == 0 { fat_sid } else { FREESECT };
        hdr[76 + slot * 4..80 + slot * 4].copy_from_slice(&v.to_le_bytes());
    }

    let mut out = Vec::with_capacity((1 + sectors.len()) * 512);
    out.extend_from_slice(&hdr);
    for s in sectors {
        out.extend_from_slice(&s);
    }
    out
}

// ── Test 1: Bit-Identical Reproducible HWPX Across Shuffled Input Orders ────

#[test]
fn t01_reproducible_hwpx_bit_identical_across_shuffled_entry_order() {
    let base_entries = vec![
        ReproducibleZipEntry::new("Preview/PrvText.txt", b"Preview text".to_vec()),
        ReproducibleZipEntry::new("BinData/BIN0002.bin", vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01]),
        ReproducibleZipEntry::new(
            "Contents/section10.xml",
            b"<hs:sec><hp:p id=\"10\"><hp:run charPrIDRef=\"0\"><hp:t>Ten</hp:t></hp:run></hp:p></hs:sec>".to_vec(),
        ),
        ReproducibleZipEntry::new("META-INF/manifest.xml", b"<odf:manifest/>".to_vec()),
        ReproducibleZipEntry::new("Contents/header.xml", b"<hh:head version=\"1.4\" secCnt=\"11\"/>".to_vec()),
        ReproducibleZipEntry::new("mimetype", HWPX_MIMETYPE_BYTES.to_vec()),
        ReproducibleZipEntry::new(
            "Contents/section2.xml",
            b"<hs:sec><hp:p id=\"2\"><hp:run charPrIDRef=\"0\"><hp:t>Two</hp:t></hp:run></hp:p></hs:sec>".to_vec(),
        ),
        ReproducibleZipEntry::new("version.xml", b"<hv:HCFVersion major=\"5\" minor=\"1\"/>".to_vec()),
        ReproducibleZipEntry::new("META-INF/container.xml", b"<ocf:container/>".to_vec()),
        ReproducibleZipEntry::new("BinData/BIN0001.bin", vec![1, 2, 3, 4, 5, 6, 7, 8]),
        ReproducibleZipEntry::new(
            "Contents/section0.xml",
            b"<hs:sec><hp:p id=\"0\"><hp:run charPrIDRef=\"0\"><hp:t>Zero</hp:t></hp:run></hp:p></hs:sec>".to_vec(),
        ),
    ];

    let opts = ReproducibleZipOptions::default();
    let out_a = build_reproducible_hwpx(base_entries.clone(), &opts).expect("build A");

    // Reverse order
    let mut rev_entries = base_entries.clone();
    rev_entries.reverse();
    let out_b = build_reproducible_hwpx(rev_entries, &opts).expect("build B");

    // Deterministic rotated/interleaved permutation
    let mut perm_entries = Vec::with_capacity(base_entries.len());
    for step in [3usize, 7, 1, 9, 0, 5, 10, 2, 8, 4, 6] {
        perm_entries.push(base_entries[step].clone());
    }
    let out_c = build_reproducible_hwpx(perm_entries, &opts).expect("build C");

    assert_eq!(
        out_a.bytes, out_b.bytes,
        "reversed input must produce bit-identical HWPX"
    );
    assert_eq!(
        out_a.bytes, out_c.bytes,
        "permuted input must produce bit-identical HWPX"
    );
    assert_eq!(out_a.report.archive_sha256, out_c.report.archive_sha256);

    let names: Vec<&str> = out_a
        .report
        .entries
        .iter()
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "mimetype",
            "version.xml",
            "META-INF/container.xml",
            "META-INF/manifest.xml",
            "Contents/header.xml",
            "Contents/section0.xml",
            "Contents/section2.xml",
            "Contents/section10.xml",
            "BinData/BIN0001.bin",
            "BinData/BIN0002.bin",
            "Preview/PrvText.txt",
        ]
    );

    let verify = verify_reproducible_hwpx(&out_a.bytes).expect("verify");
    assert!(
        verify.is_reproducible,
        "violations: {:?}",
        verify.violations
    );
    assert!(verify.repack_bit_identical);
}

// ── Test 2: Dirty ZIP Hygiene Detection & Stripping ─────────────────────────

#[test]
fn t02_reproducible_hwpx_strips_timestamps_uid_gid_extra_fields_and_enforces_perms() {
    let dirty = build_dirty_hwpx_zip();

    // Verifier MUST catch every single hygiene defect on the dirty ZIP.
    let dirty_check = verify_reproducible_hwpx(&dirty).expect("verify dirty");
    assert!(!dirty_check.is_reproducible);
    let kinds: Vec<DeterminismViolationKind> =
        dirty_check.violations.iter().map(|v| v.kind).collect();
    assert!(kinds.contains(&DeterminismViolationKind::MimetypeNotFirst));
    assert!(kinds.contains(&DeterminismViolationKind::NonCanonicalEntryOrder));
    assert!(kinds.contains(&DeterminismViolationKind::NonCanonicalTimestamp));
    assert!(kinds.contains(&DeterminismViolationKind::ForbiddenExtraField));
    assert!(kinds.contains(&DeterminismViolationKind::NonCanonicalPermissions));
    assert!(kinds.contains(&DeterminismViolationKind::NonCanonicalHostOs));
    assert!(kinds.contains(&DeterminismViolationKind::NonEmptyComment));

    // Repacking cleans every violation and passes byte-level verification cleanly.
    let repacked = repack_hwpx_reproducible(&dirty).expect("repack dirty");
    let clean_check = verify_reproducible_hwpx(&repacked.bytes).expect("verify clean");
    assert!(
        clean_check.is_reproducible,
        "violations: {:?}",
        clean_check.violations
    );
    assert!(clean_check.repack_bit_identical);
    for e in &clean_check.entries {
        assert_eq!(e.lfh_dos_date, CANONICAL_DOS_DATE);
        assert_eq!(e.lfh_dos_time, CANONICAL_DOS_TIME);
        assert_eq!(e.cd_dos_date, CANONICAL_DOS_DATE);
        assert_eq!(e.cd_dos_time, CANONICAL_DOS_TIME);
        assert_eq!(e.unix_mode, CANONICAL_UNIX_PERMS);
        assert!(e.lfh_extra_tags.is_empty());
        assert!(e.cd_extra_tags.is_empty());
    }
}

// ── Test 3: XML Attribute Order, BOM, and CRLF Normalization ────────────────

#[test]
fn t03_reproducible_hwpx_normalizes_xml_attribute_order_and_line_endings() {
    let xml_variant_1 = "\u{FEFF}<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\r\n\
<hs:sec xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\" xmlns:hs=\"http://www.hancom.co.kr/hwpml/2011/section\">\r\n\
  <hp:p merged=\"0\" styleIDRef=\"0\" paraPrIDRef=\"1\" id=\"42\"><hp:run charPrIDRef=\"2\"><hp:t>안녕하세요 &amp; hello</hp:t></hp:run></hp:p>\r\n\
</hs:sec>\r\n";

    let xml_variant_2 = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<hs:sec xmlns:hs=\"http://www.hancom.co.kr/hwpml/2011/section\" xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\">\n\
  <hp:p id=\"42\" merged=\"0\" paraPrIDRef=\"1\" styleIDRef=\"0\"><hp:run charPrIDRef=\"2\"><hp:t>안녕하세요 &amp; hello</hp:t></hp:run></hp:p>\n\
</hs:sec>\n";

    let (norm1, stats1) = normalize_hwpx_xml(xml_variant_1).expect("norm 1");
    let (norm2, stats2) = normalize_hwpx_xml(xml_variant_2).expect("norm 2");
    assert_eq!(norm1, norm2);
    assert!(stats1.bom_stripped);
    assert_eq!(stats1.line_endings_normalized, 4);
    assert!(stats1.attributes_sorted_elements >= 1);
    assert!(!stats2.bom_stripped);
    assert_eq!(stats2.line_endings_normalized, 0);

    let opts = ReproducibleZipOptions::default();
    let zip1 = build_reproducible_hwpx(
        vec![
            ReproducibleZipEntry::new("mimetype", HWPX_MIMETYPE_BYTES.to_vec()),
            ReproducibleZipEntry::new("Contents/section0.xml", xml_variant_1.as_bytes().to_vec()),
        ],
        &opts,
    )
    .expect("zip1");
    let zip2 = build_reproducible_hwpx(
        vec![
            ReproducibleZipEntry::new("Contents/section0.xml", xml_variant_2.as_bytes().to_vec()),
            ReproducibleZipEntry::new("mimetype", HWPX_MIMETYPE_BYTES.to_vec()),
        ],
        &opts,
    )
    .expect("zip2");

    assert_eq!(zip1.bytes, zip2.bytes);
    let check = verify_reproducible_hwpx(&zip1.bytes).expect("verify");
    assert!(check.is_reproducible);
}

// ── Test 4: Full HWPX Round-Trip Through Repacker & Parser ──────────────────

#[test]
fn t04_reproducible_hwpx_roundtrips_real_document_and_parse_hwpx() {
    let doc = Document::sample_demo();
    let raw_hwpx = serialize_hwpx(&doc).expect("serialize hwpx");
    let repacked = repack_hwpx_reproducible(&raw_hwpx).expect("repack hwpx");

    let check = verify_reproducible_hwpx(&repacked.bytes).expect("verify");
    assert!(check.is_reproducible, "violations: {:?}", check.violations);
    assert_eq!(check.entries[0].path, "mimetype");
    assert_eq!(check.entries[0].local_header_offset, 0);
    assert_eq!(check.entries[0].compression_method, 0);

    // Ensure standard ZipArchive and hwp2x HWPX parser read the repacked archive losslessly.
    let mut za = ZipArchive::new(Cursor::new(&repacked.bytes)).expect("open zip");
    assert_eq!(za.len(), check.entry_count);
    let mut mime = String::new();
    za.by_index(0).unwrap().read_to_string(&mut mime).unwrap();
    assert_eq!(mime, "application/hwp+zip");

    let parsed = parse_hwpx(&repacked.bytes).expect("parse repacked hwpx");
    assert_eq!(parsed.sections.len(), doc.sections.len());
    assert!(
        parsed.sections[0]
            .paragraphs
            .iter()
            .any(|p| p.plain_text().contains("공공 문서 표준 보고서"))
    );
}

// ── Test 5: xxHash32 Official Vectors & Streaming Chunk Invariance ──────────

#[test]
fn t05_xxhash32_official_reference_vectors_and_streaming_invariance() {
    assert_eq!(xxhash32(b"", 0), 0x02CC_5D05);
    assert_eq!(xxhash32(b"", 0x9E37_79B1), 0x36B7_8AE7);
    assert_eq!(xxhash32(b"a", 0), 0x550D_7456);
    assert_eq!(xxhash32(b"abc", 0), 0x32D1_53FF);
    let msg = b"Nobody inspects the spammish repetition";
    assert_eq!(xxhash32(msg, 0), 0xE229_3B2F);
    assert_eq!(xxhash32(msg, 0x9E37_79B1), 0xC9E8_9E68);

    // Verify streaming invariance across every tricky chunk boundary.
    let payload = deterministic_prng_bytes(313, 0xCAFE_BABE_1234_5678);
    let expected = xxhash32(&payload, 0x1234_5678);
    for chunk_size in [1usize, 2, 3, 5, 7, 15, 16, 17, 31, 32, 64] {
        let mut h = XxHash32::new(0x1234_5678);
        for chunk in payload.chunks(chunk_size) {
            h.update(chunk);
        }
        assert_eq!(h.finalize(), expected, "chunk_size={chunk_size}");
    }
}

// ── Test 6: LZ4 Block Round-Trip (Empty, Tiny, Incompressible Random) ───────

#[test]
fn t06_lz4_block_roundtrip_empty_tiny_and_incompressible_random() {
    let modes = [
        Lz4CompressionMode::fast(),
        Lz4CompressionMode::Fast { acceleration: 4 },
        Lz4CompressionMode::hc(1),
        Lz4CompressionMode::hc(9),
    ];

    for mode in modes {
        // Empty input
        let enc_empty = lz4_compress_block(b"", mode, &[]);
        assert!(enc_empty.is_empty());
        assert_eq!(lz4_decompress_block(&enc_empty, 1024).unwrap(), b"");

        // Every tiny length 1..=32
        for len in 1..=32 {
            let input: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let comp = lz4_compress_block(&input, mode, &[]);
            let dec = lz4_decompress_block(&comp, 1024).expect("decode tiny");
            assert_eq!(dec, input, "mode={mode:?}, len={len}");
        }

        // Incompressible 16 KiB pseudo-random payload
        let rand_data = deterministic_prng_bytes(16 * 1024, 0x9876_5432_10FE_DCBA);
        let comp = lz4_compress_block(&rand_data, mode, &[]);
        let dec = lz4_decompress_block(&comp, 64 * 1024).expect("decode random");
        assert_eq!(
            dec, rand_data,
            "incompressible roundtrip failed for {mode:?}"
        );
    }
}

// ── Test 7: LZ4 Block Repetitive XML, Overlapping RLE, and HC vs Fast ───────

#[test]
fn t07_lz4_block_roundtrip_repetitive_xml_rle_and_hc_outperforms_fast() {
    // Test overlapping RLE patterns (offset=1, offset=2, offset=3)
    let mut rle_payload = Vec::new();
    rle_payload.extend(std::iter::repeat_n(b'A', 4096));
    for _ in 0..1024 {
        rle_payload.extend_from_slice(b"XY");
    }
    for _ in 0..1024 {
        rle_payload.extend_from_slice(b"123");
    }

    let fast_rle = lz4_compress_block_fast(&rle_payload, 1);
    let hc_rle = lz4_compress_block_hc(&rle_payload, 9);
    assert!(fast_rle.len() < 128, "RLE should compress dramatically");
    assert!(hc_rle.len() < 128);
    assert_eq!(
        lz4_decompress_block(&fast_rle, 32 * 1024).unwrap(),
        rle_payload
    );
    assert_eq!(
        lz4_decompress_block(&hc_rle, 32 * 1024).unwrap(),
        rle_payload
    );

    // Rich repetitive HWPX XML payload where HC lazy/chain search finds strictly longer matches
    let mut xml = String::new();
    for i in 0..120 {
        xml.push_str(&format!(
            "<hp:p id=\"{i}\" paraPrIDRef=\"{}\" styleIDRef=\"0\" pageBreak=\"0\" columnBreak=\"0\" merged=\"0\">\
             <hp:run charPrIDRef=\"{}\"><hp:t>문단 번호 {i}: 공통 보고서 항목 및 표준 레이아웃 테스트</hp:t></hp:run></hp:p>\n",
            i % 4,
            i % 3
        ));
    }
    let xml_bytes = xml.as_bytes();
    let comp_fast = lz4_compress_block_fast(xml_bytes, 1);
    let comp_hc = lz4_compress_block_hc(xml_bytes, 9);

    assert_eq!(
        lz4_decompress_block(&comp_fast, 128 * 1024).unwrap(),
        xml_bytes
    );
    assert_eq!(
        lz4_decompress_block(&comp_hc, 128 * 1024).unwrap(),
        xml_bytes
    );
    assert!(
        comp_hc.len() <= comp_fast.len(),
        "HC ({}) should be <= Fast ({})",
        comp_hc.len(),
        comp_fast.len()
    );
    assert!(
        comp_hc.len() * 4 < xml_bytes.len(),
        "XML should achieve >4x LZ4 compression"
    );
}

// ── Test 8: LZ4 Frame Options, Linked Blocks, Checksums & Corruption Checks ─

#[test]
fn t08_lz4_frame_roundtrip_all_options_checksums_and_corruption_detection() {
    // 150 KiB payload spanning 3x 64 KiB blocks (mix of repetitive XML + random bytes).
    let mut payload = Vec::with_capacity(150 * 1024);
    for i in 0..900 {
        payload.extend_from_slice(
            format!("<hp:p id=\"{i}\" paraPrIDRef=\"0\"><hp:run charPrIDRef=\"1\"><hp:t>Block test line {i}</hp:t></hp:run></hp:p>\n").as_bytes()
        );
    }
    payload.extend_from_slice(&deterministic_prng_bytes(70 * 1024, 0x1122_3344_5566_7788));

    for (indep, blk_chk, cnt_chk, bsz) in [
        (true, false, true, Lz4BlockMaxSize::Kb64),
        (false, true, true, Lz4BlockMaxSize::Kb64),
        (true, true, false, Lz4BlockMaxSize::Kb256),
        (false, false, true, Lz4BlockMaxSize::Kb64),
    ] {
        let opts = Lz4FrameOptions {
            mode: Lz4CompressionMode::hc(6),
            block_max_size: bsz,
            block_independence: indep,
            block_checksum: blk_chk,
            content_checksum: cnt_chk,
            include_content_size: true,
            dict_id: None,
        };
        let (frame, stats) = lz4_compress_frame(&payload, &opts).expect("encode frame");
        assert_eq!(stats.raw_bytes, payload.len());
        assert!(stats.block_count >= 1);

        let hdr = inspect_lz4_frame_header(&frame).expect("inspect header");
        assert_eq!(hdr.block_independence, indep);
        assert_eq!(hdr.block_checksum, blk_chk);
        assert_eq!(hdr.content_checksum, cnt_chk);
        assert_eq!(hdr.content_size, Some(payload.len() as u64));

        let decoded = lz4_decompress_frame(&frame).expect("decode frame");
        assert_eq!(decoded, payload);

        // Flip header checksum -> MUST fail.
        let mut bad_hc = frame.clone();
        bad_hc[hdr.header_byte_len - 1] ^= 0xFF;
        assert!(lz4_decompress_frame(&bad_hc).is_err());

        // Flip content checksum -> MUST fail when enabled.
        if cnt_chk {
            let mut bad_cc = frame.clone();
            let last = bad_cc.len() - 1;
            bad_cc[last] ^= 0x01;
            assert!(lz4_decompress_frame(&bad_cc).is_err());
        }
    }
}

// ── Test 9: HWPX XML Dictionary Pre-Warming Compression Gain ────────────────

#[test]
fn t09_lz4_hwpx_xml_dictionary_prewarming_achieves_major_compression_gain() {
    let dict = HwpxXmlDictionary::build_default();
    assert!(!dict.is_empty());
    assert!(dict.len() <= LZ4_MAX_DICT_SIZE);

    // Small realistic HWPX section XML snippet (~1.1 KiB) where plain LZ4 has little local history.
    let small_hwpx_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<hs:sec xmlns:ha=\"http://www.hancom.co.kr/hwpml/2011/app\" xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\" xmlns:hs=\"http://www.hancom.co.kr/hwpml/2011/section\" xmlns:hc=\"http://www.hancom.co.kr/hwpml/2011/core\" xmlns:hh=\"http://www.hancom.co.kr/hwpml/2011/head\">\
<hp:p id=\"0\" paraPrIDRef=\"0\" styleIDRef=\"0\" pageBreak=\"0\" columnBreak=\"0\" merged=\"0\">\
<hp:run charPrIDRef=\"0\"><hp:secPr id=\"\" textDirection=\"HORIZONTAL\" spaceColumns=\"1134\" tabStop=\"8000\" tabStopVal=\"4000\" tabStopUnit=\"HWPUNIT\" outlineShapeIDRef=\"1\" memoShapeIDRef=\"0\" textVerticalWidthHead=\"0\" masterPageCnt=\"0\">\
<hp:pagePr landscape=\"WIDELY\" width=\"59528\" height=\"84188\" gutterType=\"LEFT_ONLY\"><hp:margin header=\"4252\" footer=\"4252\" gutter=\"0\" left=\"8504\" right=\"8504\" top=\"5668\" bottom=\"4252\"/></hp:pagePr></hp:secPr><hp:t>공공 보고서 요약</hp:t></hp:run></hp:p>\
<hp:p id=\"1\" paraPrIDRef=\"1\" styleIDRef=\"0\" pageBreak=\"0\" columnBreak=\"0\" merged=\"0\"><hp:run charPrIDRef=\"1\"><hp:t>핵심 결재 항목</hp:t></hp:run></hp:p>\
</hs:sec>\n"
        .as_bytes();

    let cmp = benchmark_dict_gain(small_hwpx_xml, &dict, Lz4CompressionMode::hc(9))
        .expect("benchmark dict gain");
    assert!(
        cmp.dict_compressed_bytes < cmp.plain_compressed_bytes,
        "Dictionary-prewarmed LZ4 ({}) must beat plain LZ4 ({})",
        cmp.dict_compressed_bytes,
        cmp.plain_compressed_bytes
    );
    assert!(
        cmp.space_reduction_percent > 35.0,
        "Expected >35% reduction on HWPX XML snippet, got {:.1}%",
        cmp.space_reduction_percent
    );

    let (encoded, stats) =
        compress_hwpx_xml_with_dict(small_hwpx_xml, Lz4CompressionMode::hc(9)).expect("compress");
    assert_eq!(stats.dict_id, Some(dict.dict_id()));
    let decoded = decompress_hwpx_xml_with_dict(&encoded).expect("decompress");
    assert_eq!(decoded, small_hwpx_xml);
}

// ── Test 10: Custom Corpus Dictionary Training & DictID Mismatch Rejection ──

#[test]
fn t10_lz4_custom_dictionary_training_and_dict_id_mismatch_rejection() {
    let s1 = b"<invoice company=\"AcmeKoreaCorp\" currency=\"KRW\" taxRate=\"10\"><item code=\"SRV-2026\" amount=\"150000\"/></invoice>";
    let s2 = b"<invoice company=\"AcmeKoreaCorp\" currency=\"KRW\" taxRate=\"10\"><item code=\"SUP-2026\" amount=\"250000\"/></invoice>";
    let s3 = b"<invoice company=\"AcmeKoreaCorp\" currency=\"KRW\" taxRate=\"10\"><item code=\"MNT-2026\" amount=\"350000\"/></invoice>";
    let custom_dict = HwpxXmlDictionary::train_from_samples(&[s1, s2, s3], 4096);
    assert!(!custom_dict.is_empty());

    let target = b"<invoice company=\"AcmeKoreaCorp\" currency=\"KRW\" taxRate=\"10\"><item code=\"NEW-2026\" amount=\"990000\"/></invoice>";
    let cmp = benchmark_dict_gain(target, &custom_dict, Lz4CompressionMode::hc(6)).expect("bench");
    assert!(cmp.dict_compressed_bytes < cmp.plain_compressed_bytes);

    let (frame, _) = custom_dict
        .compress_frame(target, &Lz4FrameOptions::default())
        .expect("compress custom");
    assert_eq!(custom_dict.decompress_frame(&frame).unwrap(), target);

    // Wrong dictionary MUST be rejected via DictID verification!
    let wrong_dict = HwpxXmlDictionary::build_default();
    assert_ne!(wrong_dict.dict_id(), custom_dict.dict_id());
    assert!(wrong_dict.decompress_frame(&frame).is_err());
}

// ── Test 11: CFB Defrag Scrubs Freed/Orphan Sectors, Tail Slack & Deleted Dir ─

#[test]
fn t11_cfb_defrag_scrubs_freed_sectors_orphan_chains_tail_slack_and_deleted_entries() {
    let regular_a: Vec<u8> = (0..5200).map(|i| ((i * 13 + 7) & 0xFF) as u8).collect();
    let regular_b: Vec<u8> = (0..4608).map(|i| ((i * 29 + 3) & 0xFF) as u8).collect();
    let mini_a = b"SHORT_MINI_STREAM_PAYLOAD_42".to_vec();
    let secret_free = b"TOP_SECRET_DELETED_SALARY_DATA_999999";
    let secret_deleted_name = "SecretDraft9";

    let leaky_cfb = build_fragmented_leaky_cfb(
        &regular_a,
        &regular_b,
        &mini_a,
        secret_free,
        secret_deleted_name,
    );

    // Confirm raw leaky file actually contains the forensic secrets before compaction.
    assert!(
        leaky_cfb
            .windows(secret_free.len())
            .any(|w| w == secret_free)
    );
    assert!(leaky_cfb.windows(16).any(|w| w == b"ORPHAN_SECRET_99"));
    assert!(leaky_cfb.windows(18).any(|w| w == b"MINI_LEAK_PAYLOAD!"));

    let audit_before = inspect_cfb_slack(&leaky_cfb).expect("audit leaky");
    assert!(audit_before.free_sectors >= 1);
    assert!(audit_before.orphan_sectors >= 1);
    assert!(audit_before.deleted_dir_entries >= 1);
    assert!(audit_before.free_sector_nonzero_bytes >= secret_free.len());
    assert!(audit_before.orphan_sector_nonzero_bytes >= 16);
    assert!(audit_before.stream_tail_slack_nonzero_bytes > 0);
    assert!(audit_before.mini_stream_tail_slack_nonzero_bytes >= 18);
    assert!(audit_before.dir_slack_nonzero_bytes > 0);
    assert!(audit_before.total_leaked_slack_bytes > 100);
    assert!(audit_before.fragmented_streams >= 1);

    // Defragment & scrub.
    let compacted = defragment_cfb(&leaky_cfb).expect("defrag");
    assert!(compacted.report.bytes_reclaimed > 0);
    assert!(compacted.report.leaked_slack_bytes_scrubbed >= audit_before.total_leaked_slack_bytes);
    assert_eq!(compacted.report.audit_after.total_leaked_slack_bytes, 0);
    assert_eq!(compacted.report.audit_after.free_sectors, 0);
    assert_eq!(compacted.report.audit_after.orphan_sectors, 0);
    assert_eq!(compacted.report.audit_after.deleted_dir_entries, 0);
    assert!(compacted.report.all_streams_contiguous);
    assert!(compacted.report.stream_parity_verified);
    assert!(verify_cfb_contiguous_and_clean(&compacted.bytes).unwrap());

    // Forensic secrets MUST be 100% absent from the compacted output bytes!
    assert!(
        !compacted
            .bytes
            .windows(secret_free.len())
            .any(|w| w == secret_free)
    );
    assert!(
        !compacted
            .bytes
            .windows(16)
            .any(|w| w == b"ORPHAN_SECRET_99")
    );
    assert!(
        !compacted
            .bytes
            .windows(18)
            .any(|w| w == b"MINI_LEAK_PAYLOAD!")
    );

    // Standard `cfb::CompoundFile` crate MUST read back every live stream bit-identically!
    let mut cf = cfb::CompoundFile::open(Cursor::new(&compacted.bytes)).expect("cfb open");
    let mut got_a = Vec::new();
    cf.open_stream("/StreamA")
        .unwrap()
        .read_to_end(&mut got_a)
        .unwrap();
    let mut got_b = Vec::new();
    cf.open_stream("/StreamB")
        .unwrap()
        .read_to_end(&mut got_b)
        .unwrap();
    let mut got_m = Vec::new();
    cf.open_stream("/MiniS")
        .unwrap()
        .read_to_end(&mut got_m)
        .unwrap();
    assert_eq!(got_a, regular_a);
    assert_eq!(got_b, regular_b);
    assert_eq!(got_m, mini_a);
}

// ── Test 12: CFB MiniStream Cutoff Boundary & Sector Contiguity ─────────────

#[test]
fn t12_cfb_defrag_enforces_4096_mini_cutoff_and_strict_sector_contiguity() {
    let mut tree = CfbExtractedTree {
        root_clsid: [
            0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 9, 10, 11, 12, 13, 14, 15, 16,
        ],
        storages: BTreeMap::new(),
        streams: BTreeMap::new(),
    };
    tree.storages.insert("BodyText".to_string(), [0u8; 16]);
    tree.storages.insert("BinData".to_string(), [0u8; 16]);
    tree.streams
        .insert("FileHeader".to_string(), vec![0x01; 256]);
    tree.streams.insert("DocInfo".to_string(), vec![0x02; 4095]); // strictly < 4096 -> MiniStream
    tree.streams
        .insert("BodyText/Section0".to_string(), vec![0x03; 4096]); // >= 4096 -> Regular FAT
    tree.streams
        .insert("BinData/BIN0001.png".to_string(), vec![0x04; 9000]);

    let bytes = emit_compacted_cfb_v3(&tree, &CfbDefragOptions::default()).expect("emit");
    let audit = inspect_cfb_slack(&bytes).expect("audit");

    assert_eq!(audit.fragmented_streams, 0);
    assert_eq!(audit.total_discontinuities, 0);
    assert_eq!(audit.total_leaked_slack_bytes, 0);

    let docinfo_layout = audit
        .stream_layouts
        .iter()
        .find(|s| s.path == "DocInfo")
        .unwrap();
    assert!(
        docinfo_layout.uses_mini_stream,
        "4095-byte stream must use MiniStream"
    );
    assert!(docinfo_layout.is_contiguous);

    let sec0_layout = audit
        .stream_layouts
        .iter()
        .find(|s| s.path == "BodyText/Section0")
        .unwrap();
    assert!(
        !sec0_layout.uses_mini_stream,
        "4096-byte stream must use regular FAT"
    );
    assert!(sec0_layout.is_contiguous);

    // Re-extract verifies CLSID preservation and exact bytes.
    let extracted = extract_live_cfb_streams(&bytes).expect("extract");
    assert_eq!(extracted.root_clsid, tree.root_clsid);
    assert_eq!(extracted.streams, tree.streams);
}

// ── Test 13: Real HWP 5.0 Document Compaction & Parse Round-Trip ────────────

#[test]
fn t13_cfb_defrag_real_hwp5_document_roundtrip_and_determinism() {
    let doc = Document::sample_demo();
    let raw_hwp5 = serialize_hwp5(&doc).expect("serialize hwp5");

    let defrag1 = defragment_cfb(&raw_hwp5).expect("defrag 1");
    let defrag2 = defragment_cfb(&defrag1.bytes).expect("defrag 2");

    assert_eq!(
        defrag1.bytes, defrag2.bytes,
        "CFB compaction must be idempotent & bit-identical"
    );
    assert!(defrag1.report.all_streams_contiguous);
    assert!(defrag1.report.stream_parity_verified);
    assert!(verify_cfb_contiguous_and_clean(&defrag1.bytes).unwrap());

    let parsed = parse_hwp5(&defrag1.bytes).expect("parse compacted hwp5");
    assert_eq!(parsed.sections.len(), doc.sections.len());
    assert!(
        parsed.sections[0]
            .paragraphs
            .iter()
            .any(|p| p.plain_text().contains("공공 문서 표준 보고서"))
    );
}

// ── Test 14: Document BinData SHA-256 Deduplication Across All Containers ───

#[test]
fn t14_asset_dedup_document_collapses_duplicates_and_rewrites_all_refs() {
    let mut doc = Document::new_blank();
    let img_a = build_synthetic_png(8, 8, false);
    let img_b = b"UNIQUE_EMF_PAYLOAD_0123456789ABCDEF".to_vec();

    // 4 BinData entries: IDs 1, 3, 4 are identical copies of img_a; ID 2 is img_b.
    doc.doc_info.bin_data = vec![
        BinDataItem {
            id: 1,
            name: "BIN0001.png".into(),
            ext: "png".into(),
            data: img_a.clone(),
        },
        BinDataItem {
            id: 2,
            name: "BIN0002.emf".into(),
            ext: "emf".into(),
            data: img_b,
        },
        BinDataItem {
            id: 3,
            name: "BIN0003.png".into(),
            ext: "PNG".into(),
            data: img_a.clone(),
        },
        BinDataItem {
            id: 4,
            name: "BIN0004.png".into(),
            ext: ".png".into(),
            data: img_a.clone(),
        },
    ];

    let make_pic = |id: u16| {
        InlineControl::Picture(PictureObject {
            bin_item_id: id,
            width: HwpUnit::from_mm(20.0),
            height: HwpUnit::from_mm(20.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: format!("pic-{id}"),
        })
    };

    let sec = &mut doc.sections[0];
    sec.paragraphs.clear();
    // Body paragraph referencing pic 1 and duplicate pic 3
    sec.paragraphs.push(Paragraph {
        runs: vec![
            Run::control(0, make_pic(1)),
            Run::control(0, make_pic(3)),
            Run::control(
                0,
                InlineControl::Emf(EmfObject {
                    bin_item_id: 2,
                    width: HwpUnit::from_mm(10.0),
                    height: HwpUnit::from_mm(10.0),
                }),
            ),
        ],
        ..Paragraph::default()
    });
    // Table cell referencing duplicate pic 4
    let mut tbl = Table::new_grid(1, 1, 1, HwpUnit::from_mm(100.0));
    if let Some(cell) = tbl.cell_mut(0, 0) {
        cell.paragraphs = vec![Paragraph {
            runs: vec![Run::control(0, make_pic(4))],
            ..Paragraph::default()
        }];
    }
    sec.paragraphs.push(Paragraph::with_table(tbl));
    // Shape, TextBox, Footnote, Header, Footer, MasterPage referencing duplicates 3 & 4
    sec.paragraphs.push(Paragraph {
        runs: vec![
            Run::control(
                0,
                InlineControl::Shape(Box::new(ShapeObject {
                    kind: ShapeKind::Rectangle,
                    paragraphs: vec![Paragraph {
                        runs: vec![Run::control(0, make_pic(3))],
                        ..Paragraph::default()
                    }],
                    ..ShapeObject::default()
                })),
            ),
            Run::control(
                0,
                InlineControl::TextBox(Box::new(TextBoxObject {
                    width: HwpUnit::from_mm(30.0),
                    height: HwpUnit::from_mm(15.0),
                    border_fill_id: 1,
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    paragraphs: vec![Paragraph {
                        runs: vec![Run::control(0, make_pic(4))],
                        ..Paragraph::default()
                    }],
                })),
            ),
            Run::control(
                0,
                InlineControl::Footnote(Box::new(FootnoteObject {
                    number: 1,
                    is_endnote: false,
                    paragraphs: vec![Paragraph {
                        runs: vec![Run::control(0, make_pic(3))],
                        ..Paragraph::default()
                    }],
                })),
            ),
        ],
        ..Paragraph::default()
    });
    sec.headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph {
            runs: vec![Run::control(0, make_pic(4))],
            ..Paragraph::default()
        }],
    });
    sec.footers.push(HeaderFooter {
        is_footer: true,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph {
            runs: vec![Run::control(0, make_pic(3))],
            ..Paragraph::default()
        }],
    });
    sec.master_pages.push(MasterPage {
        target: ApplyPageTarget::Both,
        overlap: true,
        is_extension: false,
        paragraphs: vec![Paragraph {
            runs: vec![Run::control(0, make_pic(4))],
            ..Paragraph::default()
        }],
    });

    let report = deduplicate_document_assets(&mut doc).expect("dedup doc");
    assert_eq!(report.assets_before, 4);
    assert_eq!(report.assets_after, 2);
    assert_eq!(report.duplicates_collapsed, 2);
    assert_eq!(report.bytes_saved_dedup, (img_a.len() * 2) as u64);
    assert_eq!(report.references_rewritten, 8); // 8 refs pointing to 3 or 4 rewritten to 1!
    assert_eq!(doc.doc_info.bin_data.len(), 2);
    assert_eq!(report.id_remap.get(&3), Some(&1));
    assert_eq!(report.id_remap.get(&4), Some(&1));

    // Verify zero stale references remain anywhere in the Document!
    let collector = crate::model::visitor::BinDataRefCollector::collect(&doc);
    assert!(!collector.referenced_ids.contains(&3));
    assert!(!collector.referenced_ids.contains(&4));
    assert!(collector.referenced_ids.contains(&1));
    assert!(collector.referenced_ids.contains(&2));
}

// ── Test 15: DocumentLossless Dedup Rewrites BorderFills, Shapes, OLE, Video, XML ─

#[test]
fn t15_asset_dedup_lossless_rewrites_border_fills_shapes_watermarks_ole_video_and_xml() {
    let mut doc = Document::new_blank();
    let blob_a = build_synthetic_png(6, 6, false);
    let blob_b = b"OLE_OR_VIDEO_BINARY_DATA_987654321".to_vec();

    doc.doc_info.bin_data = vec![
        BinDataItem {
            id: 1,
            name: "BIN0001.png".into(),
            ext: "png".into(),
            data: blob_a.clone(),
        },
        BinDataItem {
            id: 2,
            name: "BIN0002.bin".into(),
            ext: "bin".into(),
            data: blob_b.clone(),
        },
        BinDataItem {
            id: 3,
            name: "BIN0003.png".into(),
            ext: "png".into(),
            data: blob_a.clone(),
        },
        BinDataItem {
            id: 4,
            name: "BIN0004.bin".into(),
            ext: "bin".into(),
            data: blob_b.clone(),
        },
    ];

    let mut lossless = DocumentLossless::from_document(doc);
    lossless.doc_info_ext.rich_bin_data = vec![
        RichBinDataItem {
            id: 1,
            storage_id: 1,
            extension: "png".into(),
            bytes: BinDataBytes::Loaded(blob_a.clone()),
            ..RichBinDataItem::default()
        },
        RichBinDataItem {
            id: 2,
            storage_id: 2,
            extension: "bin".into(),
            bytes: BinDataBytes::Loaded(blob_b.clone()),
            ..RichBinDataItem::default()
        },
        RichBinDataItem {
            id: 3,
            storage_id: 3,
            extension: "png".into(),
            bytes: BinDataBytes::Loaded(blob_a),
            ..RichBinDataItem::default()
        },
        RichBinDataItem {
            id: 4,
            storage_id: 4,
            extension: "bin".into(),
            bytes: BinDataBytes::Loaded(blob_b),
            ..RichBinDataItem::default()
        },
    ];

    // BorderFill referencing duplicate 3
    lossless
        .doc_info_ext
        .rich_border_fills
        .push(RichBorderFill {
            id: 10,
            fill: FillBrush::Image(ImageFill {
                bin_data_id: 3,
                ..ImageFill::default()
            }),
            ..RichBorderFill::default()
        });
    // RichBullet referencing duplicate 3
    lossless.doc_info_ext.rich_bullets.push(RichBulletDef {
        id: 2,
        use_image: true,
        image_fill: Some(ImageFill {
            bin_data_id: 3,
            ..ImageFill::default()
        }),
        ..RichBulletDef::default()
    });
    // Watermark referencing duplicate 3
    if let Some(sd) = lossless.section_defs.get_mut(&0) {
        sd.watermark = Some(WatermarkSpec::Image {
            bin_data_id: 3,
            mode: ImageFillMode::Center,
            brightness: 70,
            contrast: -50,
            alpha: 128,
            behind_text: true,
        });
    }
    // ParagraphExt with RichShape (ImageFill + Picture + OLE + Video + Poster) referencing 3 & 4
    let mut pext = ParagraphExt::default();
    pext.rich_controls
        .push(RichInlineControl::Shape(Box::new(RichShapeObject {
            common: CommonObjAttr::default(),
            component: ShapeComponentAttr {
                fill: FillBrush::Image(ImageFill {
                    bin_data_id: 3,
                    ..ImageFill::default()
                }),
                ..ShapeComponentAttr::default()
            },
            geometry: DrawingGeometry::Rect(RectShape::default()),
        })));
    pext.rich_controls
        .push(RichInlineControl::Shape(Box::new(RichShapeObject {
            common: CommonObjAttr::default(),
            component: ShapeComponentAttr::default(),
            geometry: DrawingGeometry::Picture(RichPictureObject {
                bin_data_id: 3,
                ..RichPictureObject::default()
            }),
        })));
    pext.rich_controls
        .push(RichInlineControl::Shape(Box::new(RichShapeObject {
            common: CommonObjAttr::default(),
            component: ShapeComponentAttr::default(),
            geometry: DrawingGeometry::Ole(OleObject {
                bin_data_id: 4,
                ..OleObject::default()
            }),
        })));
    pext.rich_controls
        .push(RichInlineControl::Shape(Box::new(RichShapeObject {
            common: CommonObjAttr::default(),
            component: ShapeComponentAttr::default(),
            geometry: DrawingGeometry::Video(VideoObject {
                bin_data_id: 4,
                poster_bin_data_id: Some(3),
                ..VideoObject::default()
            }),
        })));
    lossless.paragraph_exts.insert((0, 0), pext);

    // Preserved XML with binaryItemIDRef="BIN0003"
    lossless
        .preservation
        .unknown_xml_elements
        .push(UnknownXmlElement {
            tag_name: "hc:img".into(),
            attributes: vec![("binaryItemIDRef".into(), "BIN0003".into())],
            raw_xml: "<hc:img binaryItemIDRef=\"BIN0003\" alpha=\"0\"/>".into(),
        });

    let report = deduplicate_lossless_assets(&mut lossless).expect("dedup lossless");
    assert_eq!(report.assets_before, 4);
    assert_eq!(report.assets_after, 2);
    assert_eq!(report.duplicates_collapsed, 2);
    assert_eq!(lossless.doc_info_ext.rich_bin_data.len(), 2);

    // Verify every single location was rewritten!
    let last_bf = lossless.doc_info_ext.rich_border_fills.last().unwrap();
    assert!(matches!(&last_bf.fill, FillBrush::Image(img) if img.bin_data_id == 1));
    assert_eq!(
        lossless
            .doc_info_ext
            .rich_bullets
            .last()
            .unwrap()
            .image_fill
            .as_ref()
            .unwrap()
            .bin_data_id,
        1
    );
    assert!(matches!(
        lossless.section_defs.get(&0).unwrap().watermark,
        Some(WatermarkSpec::Image { bin_data_id: 1, .. })
    ));
    let pe = lossless.paragraph_exts.get(&(0, 0)).unwrap();
    if let RichInlineControl::Shape(sh) = &pe.rich_controls[0] {
        assert!(matches!(&sh.component.fill, FillBrush::Image(img) if img.bin_data_id == 1));
    }
    if let RichInlineControl::Shape(sh) = &pe.rich_controls[1] {
        assert!(matches!(&sh.geometry, DrawingGeometry::Picture(p) if p.bin_data_id == 1));
    }
    if let RichInlineControl::Shape(sh) = &pe.rich_controls[2] {
        assert!(matches!(&sh.geometry, DrawingGeometry::Ole(o) if o.bin_data_id == 2));
    }
    if let RichInlineControl::Shape(sh) = &pe.rich_controls[3] {
        assert!(matches!(
            &sh.geometry,
            DrawingGeometry::Video(v) if v.bin_data_id == 2 && v.poster_bin_data_id == Some(1)
        ));
    }
    assert_eq!(
        lossless.preservation.unknown_xml_elements[0].raw_xml,
        "<hc:img binaryItemIDRef=\"BIN0001\" alpha=\"0\"/>"
    );
    assert_eq!(
        lossless.preservation.unknown_xml_elements[0].attributes[0].1,
        "BIN0001"
    );
}

// ── Test 16: PNG Lossless Re-Packing & BMP Slack Analysis ───────────────────

#[test]
fn t16_asset_dedup_png_lossless_repack_and_bmp_analysis() {
    let bloated_png = build_synthetic_png(32, 32, true);
    let (repacked, stat) = repack_png_lossless(&bloated_png, true).expect("repack png");
    assert!(stat.was_replaced);
    assert_eq!(stat.chunks_stripped, 2); // tEXt + tIME
    assert!(stat.idat_recompressed);
    assert!(
        stat.bytes_saved > 500,
        "Expected substantial PNG savings, got {}",
        stat.bytes_saved
    );
    assert!(repacked.len() < bloated_png.len());
    // Re-packing the already-repacked PNG validates all fresh CRC32s and is idempotent!
    let (repacked_again, stat2) = repack_png_lossless(&repacked, true).expect("repack 2");
    assert!(!stat2.was_replaced);
    assert_eq!(repacked_again, repacked);

    // BMP analysis & trailing slack detection
    let bmp_with_slack = build_synthetic_bmp(16, 16, b"TRAILING_FORENSIC_BMP_SLACK_DATA!");
    let bmp_info = analyze_bmp_asset(&bmp_with_slack).expect("analyze bmp");
    assert_eq!(bmp_info.width, 16);
    assert_eq!(bmp_info.height, 16);
    assert_eq!(bmp_info.bits_per_pixel, 24);
    assert_eq!(bmp_info.trailing_slack_bytes, 33);
    assert!(bmp_info.estimated_deflate_bytes < bmp_info.expected_min_bytes);
}

// ── Test 17: ArchiveProEngine End-to-End Across Profiles (HWPX & HWP5) ──────

#[test]
fn t17_archive_pro_engine_end_to_end_hwpx_and_hwp5_profiles() {
    let mut doc = Document::sample_demo();
    let bloated_png = build_synthetic_png(24, 24, true);
    doc.doc_info.bin_data = vec![
        BinDataItem {
            id: 1,
            name: "BIN0001.png".into(),
            ext: "png".into(),
            data: bloated_png.clone(),
        },
        BinDataItem {
            id: 2,
            name: "BIN0002.png".into(),
            ext: "png".into(),
            data: bloated_png,
        },
        BinDataItem {
            id: 3,
            name: "BIN0003_unused.png".into(),
            ext: "png".into(),
            data: vec![0x99; 200],
        },
    ];
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![
            Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 1,
                    width: HwpUnit::from_mm(20.0),
                    height: HwpUnit::from_mm(20.0),
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    alt_text: "A".into(),
                }),
            ),
            Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 2,
                    width: HwpUnit::from_mm(20.0),
                    height: HwpUnit::from_mm(20.0),
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    alt_text: "B".into(),
                }),
            ),
        ],
        ..Paragraph::default()
    });

    let fast_engine = ArchiveProEngine::for_profile(CompressionProfile::Fast);
    let max_det_engine = ArchiveProEngine::for_profile(CompressionProfile::MaxDeterminism);
    let archival_engine = ArchiveProEngine::for_profile(CompressionProfile::ArchivalStore);

    let fast_hwpx = fast_engine
        .build_reproducible_hwpx_from_document(&doc)
        .expect("fast hwpx");
    let det_hwpx = max_det_engine
        .build_reproducible_hwpx_from_document(&doc)
        .expect("det hwpx");
    let arch_hwpx = archival_engine
        .build_reproducible_hwpx_from_document(&doc)
        .expect("arch hwpx");

    assert!(det_hwpx.report.is_verified_deterministic());
    assert!(arch_hwpx.report.is_verified_deterministic());
    assert!(
        arch_hwpx.bytes.len() < fast_hwpx.bytes.len(),
        "ArchivalStore ({}) should be smaller than Fast ({})",
        arch_hwpx.bytes.len(),
        fast_hwpx.bytes.len()
    );
    let arch_dedup = arch_hwpx.report.dedup_report.as_ref().unwrap();
    assert_eq!(arch_dedup.duplicates_collapsed, 1);
    assert_eq!(arch_dedup.unreferenced_pruned, 1);
    assert!(arch_dedup.bytes_saved_repack > 0);

    // Compacted HWP 5.0 output round-trips cleanly through parse_hwp5
    let arch_hwp5 = archival_engine
        .build_compacted_hwp5_from_document(&doc)
        .expect("arch hwp5");
    assert!(arch_hwp5.report.is_verified_deterministic());
    assert!(
        arch_hwp5
            .report
            .cfb_report
            .as_ref()
            .unwrap()
            .all_streams_contiguous
    );
    let parsed_h5 = parse_hwp5(&arch_hwp5.bytes).expect("parse hwp5");
    assert_eq!(parsed_h5.sections.len(), 1);
    let parsed_hx = parse_hwpx(&arch_hwpx.bytes).expect("parse hwpx");
    assert_eq!(parsed_hx.sections.len(), 1);
}

// ── Test 18: Engine LZ4-Dict HWPX Snapshot & Footprint Inspection ───────────

#[test]
fn t18_archive_pro_engine_snapshot_roundtrip_and_footprint_inspection() {
    let engine = ArchiveProEngine::for_profile(CompressionProfile::ArchivalStore);
    let doc = Document::sample_demo();

    let hwpx = engine
        .build_reproducible_hwpx_from_document(&doc)
        .expect("hwpx");
    let hwp5 = engine
        .build_compacted_hwp5_from_document(&doc)
        .expect("hwp5");

    // Compress full HWPX entry bundle into an H2LZ LZ4-dict snapshot & restore bit-identically!
    let snap = engine
        .compress_hwpx_entries_snapshot(&hwpx.bytes)
        .expect("snapshot");
    assert_eq!(
        snap.report.output_kind,
        ArchiveOutputKind::Lz4DictHwpxSnapshot
    );
    assert!(snap.report.lz4_stats.as_ref().unwrap().dict_id.is_some());
    let restored = engine
        .restore_hwpx_from_entries_snapshot(&snap.bytes)
        .expect("restore snapshot");
    assert_eq!(
        restored.bytes, hwpx.bytes,
        "Restored HWPX must be bit-identical to original"
    );

    // Footprint inspection across all 3 container formats
    let fp_hwpx = engine
        .inspect_archive_footprint(&hwpx.bytes)
        .expect("fp hwpx");
    assert_eq!(fp_hwpx.container_kind, ArchiveContainerKind::HwpxZip);
    assert!(fp_hwpx.hwpx_check.as_ref().unwrap().is_reproducible);

    let fp_hwp5 = engine
        .inspect_archive_footprint(&hwp5.bytes)
        .expect("fp hwp5");
    assert_eq!(fp_hwp5.container_kind, ArchiveContainerKind::Hwp5Cfb);
    assert_eq!(
        fp_hwp5.cfb_audit.as_ref().unwrap().total_leaked_slack_bytes,
        0
    );

    let fp_lz4 = engine
        .inspect_archive_footprint(&snap.bytes)
        .expect("fp lz4");
    assert_eq!(fp_lz4.container_kind, ArchiveContainerKind::Lz4Frame);
    assert_eq!(
        fp_lz4.lz4_header.as_ref().unwrap().dict_id,
        Some(engine.dictionary().dict_id())
    );
    assert!(snap.report.summary_line().contains("archival-store"));
}
