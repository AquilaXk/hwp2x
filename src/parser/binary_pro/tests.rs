//! Comprehensive tests for `parser::binary_pro`:
//! - MSB/LSB `BitReader` & `BitWriter` (`1..=64`-bit unaligned round-trip, `peek_bits`, `skip_bits`)
//! - ULEB128, SLEB128, ZigZag varints, and Golomb-Rice coding
//! - Canonical Huffman table decoding & encoding (both MSB & LSB, short LUT + deep 10..15-bit fallback)
//! - SWAR 64-bit fast byte search, `u16` control-char search, and UTF-16LE ↔ UTF-8 batch transcoding
//! - MS-CFB forensic inspection on real `.hwp` samples + synthetic adversarial containers (orphans, slack, cycles)
//! - MS-OLEPS bidirectional PropertySet codec across all `VT_*` types, multi-section streams, CP949 & UTF-16LE
//! - Legacy HWP 2.10 / 2.00 / 1.5x KSSM/Johab decoding, special code filtering, and page extraction

use super::bit_reader::*;
use super::cfb_inspector::*;
use super::hwp2_legacy::*;
use super::ole_props::*;
use crate::error::Hwp2xError;
use crate::model::{InlineControl, SummaryInformation};
use std::path::PathBuf;

fn samples_dir() -> Option<PathBuf> {
    std::env::var_os("HWP2X_SAMPLES_DIR")
        .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
        .map(PathBuf::from)
        .filter(|p| p.exists())
}

// ============================================================================
// 1. BitReader / BitWriter / Varints / Golomb-Rice / Huffman / SWAR Tests
// ============================================================================

#[test]
fn bit_reader_writer_msb_and_lsb_arbitrary_widths_roundtrip() {
    let cases: &[(u8, u64)] = &[
        (1, 1),
        (1, 0),
        (3, 0b101),
        (5, 0b1_0110),
        (7, 0x5A),
        (8, 0xFF),
        (11, 0x6A5),
        (13, 0x1B3C),
        (17, 0x1_DEAD & 0x1_FFFF),
        (24, 0xAB_CDEF),
        (31, 0x55AA_33CC & 0x7FFF_FFFF),
        (32, 0xDEADBEEF),
        (57, 0x01AA_BBCC_DDEE_FF11),
        (61, 0x1FED_CBA9_8765_4321),
        (63, 0x7FFF_1234_5678_9ABC),
        (64, 0xFEDC_BA98_7654_3210),
        (4, 0xA),
        (64, 0x0123_4567_89AB_CDEF),
    ];

    for order in [BitOrder::MsbFirst, BitOrder::LsbFirst] {
        let mut writer = BitWriter::new(order);
        let mut expected_bits = 0usize;
        for &(width, val) in cases {
            writer.write_bits(val, width).expect("write_bits");
            expected_bits += usize::from(width);
        }
        assert_eq!(writer.bit_len(), expected_bits);
        let encoded = writer.finish();

        let mut reader = BitReader::new(&encoded, order);
        for &(width, expected_val) in cases {
            let peeked = reader.peek_bits(width).expect("peek_bits");
            assert_eq!(peeked, expected_val, "order={order:?} width={width}");
            let read_val = reader.read_bits(width).expect("read_bits");
            assert_eq!(read_val, expected_val, "order={order:?} width={width}");
        }
        assert_eq!(reader.bit_position(), expected_bits);
        reader.align_to_byte();
        assert!(reader.is_eof());
    }
}

#[test]
fn bit_reader_signed_skip_and_aligned_bytes() {
    let mut writer = BitWriter::msb();
    writer.write_signed_bits(-1, 5).unwrap();
    writer.write_signed_bits(-16, 5).unwrap();
    writer.write_signed_bits(15, 5).unwrap();
    writer.write_signed_bits(-123_456_789, 33).unwrap();
    writer.align_to_byte();
    for &b in b"HWP!" {
        writer.write_bits(u64::from(b), 8).unwrap();
    }
    let bytes = writer.finish();

    let mut reader = BitReader::msb(&bytes);
    assert_eq!(reader.read_signed_bits(5).unwrap(), -1);
    reader.skip_bits(5).unwrap(); // skip -16
    assert_eq!(reader.read_signed_bits(5).unwrap(), 15);
    assert_eq!(reader.read_signed_bits(33).unwrap(), -123_456_789);
    assert_eq!(reader.read_aligned_bytes(4).unwrap(), b"HWP!");
    assert!(reader.read_bit().is_err());
}

#[test]
fn leb128_and_zigzag_varint_roundtrip() {
    let unsigned_vals = [0u64, 1, 127, 128, 16_383, 16_384, u32::MAX as u64, u64::MAX];
    for &v in &unsigned_vals {
        let mut buf = Vec::new();
        let written = encode_uleb128(v, &mut buf);
        let (decoded, consumed) = decode_uleb128(&buf).expect("decode_uleb128");
        assert_eq!(decoded, v);
        assert_eq!(consumed, written);
    }

    let signed_vals = [
        0i64,
        1,
        -1,
        63,
        -64,
        64,
        -65,
        8191,
        -8192,
        i32::MIN as i64,
        i32::MAX as i64,
        i64::MIN,
        i64::MAX,
    ];
    for &v in &signed_vals {
        let mut sbuf = Vec::new();
        let sw = encode_sleb128(v, &mut sbuf);
        let (sd, sc) = decode_sleb128(&sbuf).expect("decode_sleb128");
        assert_eq!(sd, v);
        assert_eq!(sc, sw);

        assert_eq!(zigzag_decode_i64(zigzag_encode_i64(v)), v);
        let mut zbuf = Vec::new();
        let zw = encode_zigzag_varint(v, &mut zbuf);
        let (zd, zc) = decode_zigzag_varint(&zbuf).expect("decode_zigzag_varint");
        assert_eq!(zd, v);
        assert_eq!(zc, zw);
    }

    // 32-bit ZigZag check
    for &v in &[0i32, -1, 1, -2, 2, i32::MIN, i32::MAX] {
        assert_eq!(zigzag_decode_i32(zigzag_encode_i32(v)), v);
    }

    // Reject truncated and overflowing ULEB128
    assert!(decode_uleb128(&[0x80, 0x80]).is_err());
    assert!(decode_uleb128(&[0x80; 11]).is_err());
}

#[test]
fn golomb_rice_unsigned_and_signed_roundtrip() {
    let vals = [0u64, 1, 2, 3, 7, 8, 15, 42, 255, 1024, 9999];
    for order in [BitOrder::MsbFirst, BitOrder::LsbFirst] {
        for k in [0u8, 1, 2, 4, 8] {
            let mut writer = BitWriter::new(order);
            for &v in &vals {
                writer.write_golomb_rice(v, k).unwrap();
            }
            let signed = [-500i64, -17, -1, 0, 1, 18, 501];
            for &s in &signed {
                writer.write_signed_golomb_rice(s, k).unwrap();
            }
            let bytes = writer.finish();

            let mut reader = BitReader::new(&bytes, order);
            for &v in &vals {
                assert_eq!(reader.read_golomb_rice(k).unwrap(), v);
            }
            for &s in &signed {
                assert_eq!(reader.read_signed_golomb_rice(k).unwrap(), s);
            }
        }
    }
}

#[test]
fn canonical_huffman_msb_and_lsb_lut_plus_deep_codes_roundtrip() {
    // Craft a valid complete canonical tree with BOTH short LUT codes (1..=9 bits)
    // and deep fallback codes (10..=12 bits):
    // 1x len1 (1/2) + 1x len2 (1/4) + 1x len3 (1/8) + ... + 1x len11 + 2x len12 = 1.0 exactly!
    let mut lengths = vec![0u8; 32];
    lengths[0] = 1;
    lengths[1] = 2;
    lengths[2] = 3;
    lengths[3] = 4;
    lengths[4] = 5;
    lengths[5] = 6;
    lengths[6] = 7;
    lengths[7] = 8;
    lengths[8] = 9;
    lengths[9] = 10; // deep fallback!
    lengths[10] = 11; // deep fallback!
    lengths[11] = 12; // deep fallback!
    lengths[12] = 12; // deep fallback!

    let table = CanonicalHuffmanTable::from_code_lengths(&lengths).expect("valid tree");
    assert_eq!(table.max_bits(), 12);

    let message: Vec<u16> = vec![0, 12, 1, 11, 2, 10, 9, 8, 7, 6, 5, 4, 3, 12, 0, 11, 9, 0];

    for order in [BitOrder::MsbFirst, BitOrder::LsbFirst] {
        let mut writer = BitWriter::new(order);
        for &sym in &message {
            table.encode_symbol(sym, &mut writer).unwrap();
        }
        let encoded = writer.finish();

        let mut reader = BitReader::new(&encoded, order);
        let mut decoded = Vec::new();
        for _ in 0..message.len() {
            decoded.push(table.decode(&mut reader).unwrap());
        }
        assert_eq!(decoded, message, "Huffman mismatch for order={order:?}");
    }

    // Oversubscribed tree must be rejected
    assert!(CanonicalHuffmanTable::from_code_lengths(&[1, 1, 1]).is_err());
    // Empty alphabet must be rejected
    assert!(CanonicalHuffmanTable::from_code_lengths(&[0, 0, 0]).is_err());
}

#[test]
fn swar_byte_and_u16_control_search_matches_scalar_all_alignments() {
    let mut buf = vec![b'A'; 40];
    for pos in 0..buf.len() {
        buf.fill(b'A');
        buf[pos] = b'Z';
        assert_eq!(swar_find_byte(&buf, b'Z'), Some(pos));
        assert_eq!(swar_find_any_byte2(&buf, b'Y', b'Z'), Some(pos));
        assert_eq!(swar_count_byte(&buf, b'Z'), 1);
    }
    buf.fill(b'A');
    assert_eq!(swar_find_byte(&buf, b'Z'), None);
    assert_eq!(swar_count_byte(&buf, b'A'), 40);

    // SWAR u16 control char search: test every position and edge values (0x001F, 0x0020, 0x8000, 0xAC00)
    let mut units = vec![0xAC00u16; 19]; // Hangul '가' (high bit set!)
    units[0] = 0x0020; // space (NOT control)
    units[1] = 0x8000; // high bit only (NOT control)
    units[2] = 0x0021;
    assert_eq!(swar_find_u16_control(&units), None);
    assert_eq!(swar_count_u16_controls(&units), 0);

    for pos in 0..units.len() {
        let mut copy = units.clone();
        copy[pos] = if pos % 2 == 0 { 0x0000 } else { 0x001F };
        assert_eq!(swar_find_u16_control(&copy), Some(pos), "pos={pos}");
        assert_eq!(swar_count_u16_controls(&copy), 1);

        // Also test direct UTF-16LE bytes helper
        let le_bytes: Vec<u8> = copy.iter().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(swar_find_u16_control_le_bytes(&le_bytes), Some(pos));
    }

    // Multiple controls inside the exact same 4-unit SWAR lane word (borrow-free verification)
    let multi = [0x000D, 0x0000, 0x001F, 0x0009, 0xAC00, 0x000B];
    assert_eq!(swar_find_u16_control(&multi), Some(0));
    assert_eq!(swar_count_u16_controls(&multi), 5);
}

#[test]
fn swar_utf16le_utf8_batch_transcoder_roundtrip() {
    let long_ascii = "The quick brown fox jumps over the lazy dog 0123456789! ".repeat(8);
    let mixed = format!(
        "{long_ascii}대한민국 표준 문서(HWP 5.0 / HWPX) 🚀🎉🇰🇷 — 테스트 끝! ABCDEFGHIJKLMNOP"
    );

    let utf16 = utf8_to_utf16le_fast(&mixed);
    let expected_utf16: Vec<u8> = mixed.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    assert_eq!(utf16, expected_utf16);

    let back = utf16le_to_utf8_fast(&utf16);
    assert_eq!(back, mixed);

    // Lone surrogate handling -> U+FFFD
    let lone_surrogate = [0x00, 0xD8, b'A', 0x00];
    assert_eq!(utf16le_to_utf8_fast(&lone_surrogate), "\u{FFFD}A");
}

// ============================================================================
// 2. MS-CFB Forensic Inspector Tests (Real .hwp Samples + Synthetic Adversarial)
// ============================================================================

#[test]
fn cfb_inspector_analyzes_real_hwp5_samples() {
    let Some(sample_root) = samples_dir() else {
        return;
    };
    let sample_names = [
        "biz_plan.hwp",
        "hwp_table_test.hwp",
        "field-01.hwp",
        "equation-lim.hwp",
    ];
    let mut inspected_any = false;

    for name in sample_names {
        let path = sample_root.join(name);
        if !path.exists() {
            continue;
        }
        inspected_any = true;
        let bytes = std::fs::read(&path).expect("read sample .hwp");
        let report = inspect_cfb(&bytes).expect("inspect real HWP5 CFB");

        assert!(report.header.sector_size == 512 || report.header.sector_size == 4096);
        assert!(report.fat.total_entries > 0);
        assert!(!report.streams.is_empty());

        let fh = report
            .stream("/FileHeader")
            .expect("FileHeader stream must exist");
        assert_eq!(fh.stream_size, 256);
        assert_eq!(fh.detected_magic, "HWP5 FileHeader");
        assert!(fh.chain_valid);

        let sec0 = report
            .stream("/BodyText/Section0")
            .expect("BodyText/Section0 must exist");
        assert!(sec0.chain_valid);
        // Compressed HWP5 body sections exhibit elevated Shannon entropy (> 5.0 bits/byte)
        assert!(
            sec0.shannon_entropy > 4.5,
            "{name} Section0 entropy was {}",
            sec0.shannon_entropy
        );

        // Verify serde JSON serialization of full report succeeds cleanly
        let json = serde_json::to_string(&report).expect("serialize CfbForensicReport");
        assert!(json.contains("FileHeader"));

        // Extract \x05HwpSummaryInformation if present and round-trip through ole_props!
        if let Some(sum_stream) = report.stream("/\x05HwpSummaryInformation") {
            assert_eq!(sum_stream.detected_magic, "MS-OLEPS PropertySet");
            let raw_props = extract_cfb_stream(&bytes, "/\x05HwpSummaryInformation")
                .expect("extract summary stream");
            let parsed_props =
                parse_ole_property_set(&raw_props).expect("parse real HwpSummaryInformation");
            assert!(!parsed_props.sections.is_empty());

            let reencoded =
                encode_ole_property_set(&parsed_props).expect("re-encode HwpSummaryInformation");
            let reparsed = parse_ole_property_set(&reencoded).expect("re-parse encoded OLEPS");
            assert_eq!(
                parsed_props.to_summary_information(),
                reparsed.to_summary_information()
            );
        }
    }

    assert!(
        inspected_any,
        "Expected real .hwp samples under {}",
        sample_root.display()
    );
}

/// Build a minimal valid v3 (512-byte sector) MS-CFB container for adversarial forensic tests.
fn build_synthetic_cfb(
    stream_payload: &[u8],
    slack_marker: &[u8],
    include_orphan: bool,
    include_free_residual: bool,
    inject_cycle: bool,
) -> Vec<u8> {
    // Layout (v3, 512-byte sectors):
    // Header: bytes 0..512
    // Sector 0: FAT sector
    // Sector 1: Directory sector (Entry 0 = Root Entry, Entry 1 = "Payload" stream)
    // Sector 2: Stream data sector (declared size = stream_payload.len(), slack filled with slack_marker)
    // Sector 3: Orphaned allocated sector (ENDOFCHAIN in FAT, not referenced by any directory entry)
    // Sector 4: Unallocated FREESECT sector containing residual non-zero bytes
    let total_sectors = 5usize;
    let mut img = vec![0u8; 512 + total_sectors * 512];

    // Header
    img[0..8].copy_from_slice(&CFB_MAGIC);
    img[24..26].copy_from_slice(&0x003Eu16.to_le_bytes()); // minor version
    img[26..28].copy_from_slice(&0x0003u16.to_le_bytes()); // major v3
    img[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes()); // byte order
    img[30..32].copy_from_slice(&9u16.to_le_bytes()); // sector shift = 512B
    img[32..34].copy_from_slice(&6u16.to_le_bytes()); // mini sector shift = 64B
    img[44..48].copy_from_slice(&1u32.to_le_bytes()); // 1 FAT sector
    img[48..52].copy_from_slice(&1u32.to_le_bytes()); // first dir sector = 1
    img[56..60].copy_from_slice(&64u32.to_le_bytes()); // low mini cutoff so Payload uses regular FAT!
    img[60..64].copy_from_slice(&ENDOFCHAIN.to_le_bytes()); // no minifat
    img[68..72].copy_from_slice(&ENDOFCHAIN.to_le_bytes()); // no difat chain
    // Header DIFAT[0..109]: slot 0 = sector 0, rest = FREESECT
    img[76..80].copy_from_slice(&0u32.to_le_bytes());
    for i in 1..109 {
        img[76 + i * 4..80 + i * 4].copy_from_slice(&FREESECT.to_le_bytes());
    }

    // Sector 0: FAT
    let fat_off = 512;
    for i in 0..128 {
        img[fat_off + i * 4..fat_off + (i + 1) * 4].copy_from_slice(&FREESECT.to_le_bytes());
    }
    img[fat_off..fat_off + 4].copy_from_slice(&FATSECT.to_le_bytes()); // sec 0 = FAT
    img[fat_off + 4..fat_off + 8].copy_from_slice(&ENDOFCHAIN.to_le_bytes()); // sec 1 = Dir
    let sec2_next = if inject_cycle { 2 } else { ENDOFCHAIN };
    img[fat_off + 8..fat_off + 12].copy_from_slice(&sec2_next.to_le_bytes()); // sec 2 = Payload
    if include_orphan {
        img[fat_off + 12..fat_off + 16].copy_from_slice(&ENDOFCHAIN.to_le_bytes()); // sec 3 = Orphan!
    }

    // Sector 1: Directory entries (Root Entry = 0, Payload = 1)
    let dir_off = 512 + 512;
    // Entry 0: "Root Entry"
    let root_name = utf8_to_utf16le_fast("Root Entry\0");
    img[dir_off..dir_off + root_name.len()].copy_from_slice(&root_name);
    img[dir_off + 64..dir_off + 66].copy_from_slice(&(root_name.len() as u16).to_le_bytes());
    img[dir_off + 66] = 5; // RootStorage
    img[dir_off + 67] = 1; // Black
    img[dir_off + 68..dir_off + 72].copy_from_slice(&NOSTREAM.to_le_bytes());
    img[dir_off + 72..dir_off + 76].copy_from_slice(&NOSTREAM.to_le_bytes());
    img[dir_off + 76..dir_off + 80].copy_from_slice(&1u32.to_le_bytes()); // child = 1
    img[dir_off + 116..dir_off + 120].copy_from_slice(&ENDOFCHAIN.to_le_bytes());

    // Entry 1: "Payload"
    let e1 = dir_off + 128;
    let p_name = utf8_to_utf16le_fast("Payload\0");
    img[e1..e1 + p_name.len()].copy_from_slice(&p_name);
    img[e1 + 64..e1 + 66].copy_from_slice(&(p_name.len() as u16).to_le_bytes());
    img[e1 + 66] = 2; // Stream
    img[e1 + 67] = 1; // Black
    img[e1 + 68..e1 + 72].copy_from_slice(&NOSTREAM.to_le_bytes());
    img[e1 + 72..e1 + 76].copy_from_slice(&NOSTREAM.to_le_bytes());
    img[e1 + 76..e1 + 80].copy_from_slice(&NOSTREAM.to_le_bytes());
    img[e1 + 116..e1 + 120].copy_from_slice(&2u32.to_le_bytes()); // start sector = 2
    img[e1 + 120..e1 + 124].copy_from_slice(&(stream_payload.len() as u32).to_le_bytes());

    // Sector 2: Stream data + slack space bytes
    let sec2_off = 512 + 2 * 512;
    let copy_len = stream_payload.len().min(512);
    img[sec2_off..sec2_off + copy_len].copy_from_slice(&stream_payload[..copy_len]);
    let slack_copy = slack_marker.len().min(512 - copy_len);
    img[sec2_off + copy_len..sec2_off + copy_len + slack_copy]
        .copy_from_slice(&slack_marker[..slack_copy]);

    // Sector 3: Orphaned payload
    if include_orphan {
        let sec3_off = 512 + 3 * 512;
        img[sec3_off..sec3_off + 13].copy_from_slice(b"ORPHAN_SECRET");
    }

    // Sector 4: Unallocated FREESECT residual data
    if include_free_residual {
        let sec4_off = 512 + 4 * 512;
        img[sec4_off..sec4_off + 14].copy_from_slice(b"DELETED_DRAFT!");
    }

    img
}

#[test]
fn cfb_inspector_detects_orphans_slack_space_unallocated_residuals_and_cycles() {
    // High-entropy 256-byte uniform payload (entropy = 8.0) + hidden slack marker
    let uniform_256: Vec<u8> = (0u8..=255u8).collect();
    assert!((compute_shannon_entropy(&uniform_256) - 8.0).abs() < 1e-9);
    assert_eq!(compute_shannon_entropy(&[0u8; 64]), 0.0);

    let img = build_synthetic_cfb(&uniform_256, b"HIDDEN_SLACK_BYTES", true, true, false);
    let report = inspect_cfb(&img).expect("inspect synthetic cfb");

    assert!(report.is_structurally_clean);
    assert_eq!(report.orphaned_sectors.len(), 1);
    assert_eq!(report.orphaned_sectors[0].sector_id, 3);
    assert!(
        report.orphaned_sectors[0]
            .preview
            .starts_with(b"ORPHAN_SECRET")
    );

    assert_eq!(report.unallocated_nonzero_sectors.len(), 1);
    assert_eq!(report.unallocated_nonzero_sectors[0].sector_id, 4);
    assert!(
        report.unallocated_nonzero_sectors[0]
            .preview
            .starts_with(b"DELETED_DRAFT!")
    );

    let payload = report.stream("/Payload").expect("Payload stream");
    assert_eq!(payload.stream_size, 256);
    assert_eq!(
        payload.entropy_class,
        EntropyClassification::EncryptedOrRandom
    );
    assert!((payload.shannon_entropy - 8.0).abs() < 1e-6);
    assert_eq!(payload.slack.slack_len, 256);
    assert_eq!(
        payload.slack.slack_nonzero_bytes,
        b"HIDDEN_SLACK_BYTES".len()
    );
    assert!(
        payload
            .slack
            .slack_preview
            .starts_with(b"HIDDEN_SLACK_BYTES")
    );

    // Cycle detection test
    let cyclic_img = build_synthetic_cfb(&uniform_256, b"", false, false, true);
    let cyclic_report = inspect_cfb(&cyclic_img).expect("inspect cyclic cfb");
    assert!(!cyclic_report.is_structurally_clean);
    let cyclic_stream = cyclic_report.stream("/Payload").unwrap();
    assert!(!cyclic_stream.chain_valid);
    assert!(
        cyclic_stream
            .chain_issues
            .iter()
            .any(|i| matches!(i, ChainIntegrityIssue::CycleDetected { sector_id: 2 }))
    );
}

// ============================================================================
// 3. MS-OLEPS PropertySet Bidirectional Codec & CP949 Tests
// ============================================================================

#[test]
fn ole_props_all_vt_types_and_multi_section_roundtrip() {
    let ft = iso8601_to_filetime("2026-12-21T10:47:06Z").expect("valid ISO-8601");
    assert_eq!(
        filetime_to_iso8601(ft).as_deref(),
        Some("2026-12-21T10:47:06Z")
    );

    // Section 1: DocumentSummaryInformation with CP949 codepage & all VT types
    let mut sec1 = PropertySetSection::new(FMTID_DOC_SUMMARY_INFORMATION, CP_CP949);
    sec1.set(
        PIDDSI_CATEGORY,
        OlePropertyValue::LpStr("공공기관 보고서 (똠방각하)".to_string()),
    )
    .set(
        PIDDSI_COMPANY,
        OlePropertyValue::LpWstr("한글과컴퓨터 클린룸팀".to_string()),
    )
    .set(PIDDSI_LINECOUNT, OlePropertyValue::I4(1420))
    .set(PIDDSI_PARCOUNT, OlePropertyValue::I4(-42))
    .set(PIDDSI_SCALE, OlePropertyValue::Bool(true))
    .set(PIDDSI_LINKSDIRTY, OlePropertyValue::Bool(false))
    .set(100, OlePropertyValue::I2(-321))
    .set(101, OlePropertyValue::R8(std::f64::consts::PI))
    .set(102, OlePropertyValue::FileTime(ft))
    .set(
        103,
        OlePropertyValue::Blob(vec![0xDE, 0xAD, 0xBE, 0xEF, 0x42]),
    )
    .set(
        PIDDSI_DOCPARTS,
        OlePropertyValue::Vector(OleVector::LpStr(vec![
            "제1장 서론".to_string(),
            "제2장 본론".to_string(),
            "제3장 결론".to_string(),
        ])),
    )
    .set(
        PIDDSI_HEADINGPAIR,
        OlePropertyValue::Vector(OleVector::Variant(vec![
            OlePropertyValue::LpWstr("제목".to_string()),
            OlePropertyValue::I4(3),
            OlePropertyValue::LpStr("표".to_string()),
            OlePropertyValue::I4(5),
        ])),
    )
    .set(
        104,
        OlePropertyValue::Vector(OleVector::I2(vec![-10, 0, 25])),
    )
    .set(
        105,
        OlePropertyValue::Vector(OleVector::I4(vec![100, 200, 300])),
    )
    .set(
        106,
        OlePropertyValue::Vector(OleVector::R8(vec![1.5, -2.25])),
    )
    .set(
        107,
        OlePropertyValue::Vector(OleVector::Bool(vec![true, false, true])),
    )
    .set(
        108,
        OlePropertyValue::Vector(OleVector::LpWstr(vec![
            "가나다".to_string(),
            "ABC".to_string(),
        ])),
    )
    .set(
        109,
        OlePropertyValue::Vector(OleVector::FileTime(vec![ft, ft + 10_000_000])),
    );

    // Section 2: UserDefinedProperties with UTF-8 codepage + PID 0 dictionary
    let mut sec2 = PropertySetSection::new(FMTID_USER_DEFINED_PROPERTIES, CP_UTF8);
    sec2.set_named(
        2,
        "보안등급",
        OlePropertyValue::LpStr("대외비 2급".to_string()),
    )
    .set_named(3, "버전번호", OlePropertyValue::R8(2.5))
    .set_named(4, "승인여부", OlePropertyValue::Bool(true))
    .set_named(
        5,
        "원본해시",
        OlePropertyValue::Blob(vec![1, 2, 3, 4, 5, 6, 7]),
    );

    let stream = PropertySetStream {
        sections: vec![sec1, sec2],
        ..PropertySetStream::default()
    };

    let wire = encode_ole_property_set(&stream).expect("encode multi-section OLEPS");
    let decoded = parse_ole_property_set(&wire).expect("decode multi-section OLEPS");

    assert_eq!(decoded.sections.len(), 2);
    assert_eq!(decoded.sections[0], stream.sections[0]);
    assert_eq!(decoded.sections[1], stream.sections[1]);

    // Verify DocumentSummaryProps high-level projection
    let ds = decoded.to_document_summary_props();
    assert_eq!(ds.category, "공공기관 보고서 (똠방각하)");
    assert_eq!(ds.company, "한글과컴퓨터 클린룸팀");
    assert_eq!(ds.line_count, Some(1420));
    assert_eq!(ds.scale_crop, Some(true));
    assert_eq!(ds.links_dirty, Some(false));
    assert_eq!(ds.doc_parts, vec!["제1장 서론", "제2장 본론", "제3장 결론"]);
    assert_eq!(
        ds.heading_pairs,
        vec![("제목".to_string(), 3), ("표".to_string(), 5)]
    );
    assert_eq!(
        ds.custom_properties.get("보안등급"),
        Some(&OlePropertyValue::LpStr("대외비 2급".to_string()))
    );
}

#[test]
fn ole_props_summary_information_utf16_and_cp949_roundtrip() {
    let summary = SummaryInformation {
        title: "2026년 연차보고서".to_string(),
        subject: "클린룸 아키텍처".to_string(),
        author: "홍길동".to_string(),
        date: "2026년 12월 21일".to_string(),
        keywords: "HWP5,OLEPS,CP949".to_string(),
        comments: "모든 한글 음절(믜, 똠, 쀍, 힣) 검증".to_string(),
        last_saved_by: "김철수".to_string(),
        created: "2026-12-21T09:00:00Z".to_string(),
        modified: "2026-12-21T10:47:00Z".to_string(),
        revision: "16".to_string(),
        raw_ole_props: None,
    };

    for (use_utf16, cp) in [(true, CP_UTF16LE), (false, CP_CP949), (false, CP_UTF8)] {
        let stream = PropertySetStream::from_summary_information(&summary, use_utf16, cp);
        let bytes = stream.encode().expect("encode summary");
        let parsed = PropertySetStream::parse(&bytes).expect("parse summary");
        assert_eq!(parsed.to_summary_information(), summary);
    }
}

#[test]
fn cp949_codec_exhaustive_11172_hangul_syllables_roundtrip() {
    // Verify EVERY SINGLE modern Hangul syllable U+AC00..=U+D7A3 (2,350 KS X 1001 + 8,822 UHC)
    let mut all_hangul = String::with_capacity(11_172 * 3);
    for cp in 0xAC00u32..=0xD7A3u32 {
        all_hangul.push(char::from_u32(cp).unwrap());
    }
    let encoded = encode_cp949(&all_hangul);
    assert_eq!(encoded.len(), 11_172 * 2);
    let decoded = decode_cp949(&encoded);
    assert_eq!(decoded, all_hangul);

    // Spot-check classic KS X 1001 & UHC byte codes
    assert_eq!(encode_cp949("가"), vec![0xB0, 0xA1]);
    assert_eq!(encode_cp949("힝"), vec![0xC8, 0xFE]);
    assert_eq!(encode_cp949("힣"), vec![0xC6, 0x52]);
    assert_eq!(encode_cp949("믜"), vec![0x92, 0xDE]);
    assert_eq!(encode_cp949("똠"), vec![0x8C, 0x63]);
    assert_eq!(encode_cp949("쀍"), vec![0x97, 0xCD]);
    assert_eq!(
        decode_cp949(&[
            0xB0, 0xA1, 0xC8, 0xFE, 0xC6, 0x52, 0x92, 0xDE, 0xA4, 0xA1, 0xA3, 0xC1
        ]),
        "가힝힣믜ㄱＡ"
    );
}

// ============================================================================
// 4. Legacy HWP 2.x / 1.5x KSSM Importer Tests
// ============================================================================

#[test]
fn hwp2_legacy_v210_compressed_and_uncompressed_with_page_breaks() {
    let paras = [
        "제1장 대한민국 역사 기록 아카이브",
        "항목\t값\t비고",
        "둘째 페이지 본문: 漢字(大韓民國)와 한글 조합형 테스트!",
    ];

    for compress in [false, true] {
        let bin = encode_hwp2_legacy(
            Hwp2Version::V2_10,
            "1994년 역사 문서",
            "세종대왕",
            &paras,
            &[2],
            compress,
        )
        .expect("encode HWP 2.10");

        assert_eq!(detect_hwp2_version(&bin), Some(Hwp2Version::V2_10));
        let res = parse_hwp2_legacy_detailed(&bin).expect("parse HWP 2.10");

        assert_eq!(res.document.version.major, 2);
        assert_eq!(res.document.version.minor, 1);
        assert_eq!(res.document.summary.title, "1994년 역사 문서");
        assert_eq!(res.document.summary.author, "세종대왕");
        assert_eq!(res.stats.page_count, 2);
        assert_eq!(res.stats.encoding, Some(LegacyTextEncoding::Hnchar16Le));

        let sec = &res.document.sections[0];
        assert_eq!(sec.paragraphs.len(), 3);
        assert_eq!(sec.paragraphs[0].plain_text(), paras[0]);
        assert!(
            sec.paragraphs[1]
                .runs
                .iter()
                .any(|r| matches!(r.control, Some(InlineControl::Tab)))
        );
        assert_eq!(sec.paragraphs[1].plain_text(), "항목\t값\t비고");
        assert!(sec.paragraphs[2].page_break);
        assert_eq!(sec.paragraphs[2].plain_text(), paras[2]);
    }
}

#[test]
fn hwp2_legacy_v200_special_code_filtering_and_encryption_guard() {
    let mut bin = encode_hwp2_legacy(
        Hwp2Version::V2_00,
        "HWP 2.00 문서",
        "작성자",
        &[],
        &[],
        false,
    )
    .unwrap();
    // Append raw body containing special codes (field 0x0005 ... 0x0005, hyphen 0x001E, nbsp 0x001F, page break 0x001A)
    let mut custom_units: Vec<u16> = Vec::new();
    custom_units.extend_from_slice(&crate::parser::hwp3::johab::encode_hnchar_string("앞"));
    custom_units.extend_from_slice(&[0x0005, 0x1234, 0x5678, 0x0005]); // bracketed field special code
    custom_units.push(0x001E); // hyphen '-'
    custom_units.push(0x001F); // nbsp
    custom_units.extend_from_slice(&crate::parser::hwp3::johab::encode_hnchar_string("뒤"));
    custom_units.push(0x000D);
    custom_units.push(0x001A); // explicit page break
    custom_units.extend_from_slice(&crate::parser::hwp3::johab::encode_hnchar_string("다음쪽"));
    custom_units.push(0x000D);
    for u in custom_units {
        bin.extend_from_slice(&u.to_le_bytes());
    }

    let res = parse_hwp2_legacy_detailed(&bin).expect("parse HWP 2.00");
    assert_eq!(res.header.version, Hwp2Version::V2_00);
    assert_eq!(res.stats.page_count, 2);
    assert!(res.stats.filtered_special_codes >= 2);
    let sec = &res.document.sections[0];
    assert_eq!(sec.paragraphs.len(), 2);
    assert_eq!(sec.paragraphs[0].plain_text(), "앞-\u{00A0}뒤");
    assert!(sec.paragraphs[1].page_break);
    assert_eq!(sec.paragraphs[1].plain_text(), "다음쪽");

    // Flip encryption flag at DocInfo+96 -> must return PasswordRequired Unsupported error
    bin[30 + 96] = 1;
    let err = parse_hwp2_legacy(&bin).unwrap_err();
    assert!(matches!(err.root_cause(), Hwp2xError::Unsupported(_)));
    assert!(err.to_string().contains("PasswordRequired"));
}

#[test]
fn hwp15_legacy_kssm_mixed_byte_decoding_and_hwpx_migration() {
    let paras = [
        "HWP 1.52 도스용 한글 문서입니다.",
        "영문 ASCII + 한글 조합형 1992년 자료",
        "2페이지 본문 시작",
    ];
    let bin =
        encode_hwp15_kssm(2, "1992년 보존문서", "홍길동", &paras, &[2]).expect("encode HWP 1.52");
    assert_eq!(detect_hwp2_version(&bin), Some(Hwp2Version::V1_5(2)));

    let res = parse_hwp2_legacy_detailed(&bin).expect("parse HWP 1.52");
    assert_eq!(res.stats.encoding, Some(LegacyTextEncoding::KssmMixedByte));
    assert_eq!(res.document.version.major, 1);
    assert_eq!(res.document.version.minor, 5);
    assert_eq!(res.document.version.build, 2);
    assert_eq!(res.stats.page_count, 2);
    assert_eq!(res.document.sections[0].paragraphs.len(), 3);
    assert_eq!(
        res.document.sections[0].paragraphs[0].plain_text(),
        paras[0]
    );
    assert_eq!(
        res.document.sections[0].paragraphs[1].plain_text(),
        paras[1]
    );
    assert!(res.document.sections[0].paragraphs[2].page_break);
    assert_eq!(
        res.document.sections[0].paragraphs[2].plain_text(),
        paras[2]
    );

    // Verify clean migration of imported legacy Document to HWPX!
    let hwpx_bytes =
        crate::serializer::hwpx::serialize_hwpx(&res.document).expect("migrate HWP 1.52 -> HWPX");
    let reparsed = crate::parser::parse_bytes(&hwpx_bytes).expect("re-parse migrated HWPX");
    assert_eq!(reparsed.sections[0].paragraphs[0].plain_text(), paras[0]);
    assert_eq!(reparsed.sections[0].paragraphs[2].plain_text(), paras[2]);
}
