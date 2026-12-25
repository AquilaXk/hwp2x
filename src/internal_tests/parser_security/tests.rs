//! White-box parser security tests exercising internal CFB, DEFLATE, and HWPX crypto primitives.

use crate::model::{Document, Paragraph};
use crate::parser::hwp5::lenient_cfb::LenientCfb;
use crate::parser::hwp5::record::{compress_stream, decompress_stream_bounded};
use crate::parser::hwpx::crypto::{
    OdfEncryptionInfo, build_manifest_encryption_xml, encrypt_hwpx_entry_with_info,
};
use crate::parser::{ParseLimits, parse_bytes_with_limits};
use crate::serializer::{SerializeFormat, SerializeOptions, serialize_document};
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

#[test]
fn hwp5_record_decompress_stream_bounded_rejects_deflate_bomb() {
    let raw = vec![b'Z'; 16 * 1024];
    let compressed = compress_stream(&raw).expect("compress");
    let bomb_err = decompress_stream_bounded(&compressed, 512).unwrap_err();
    assert!(bomb_err.is_limit_exceeded());
    assert_eq!(bomb_err.exit_code(), 4);
}

#[test]
fn encrypted_hwpx_enforces_single_entry_cumulative_and_optional_entry_bomb_limits() {
    let password = "hwpx-bomb-password";
    let base_hwpx = serialize_document(
        &Document::new_blank(),
        &SerializeOptions::for_format(SerializeFormat::Hwpx),
    )
    .expect("serialize blank hwpx");

    let build_encrypted_hwpx = |extra_encrypted: &[(&str, &[u8])]| -> Vec<u8> {
        let mut src = ZipArchive::new(Cursor::new(&base_hwpx)).expect("open base hwpx");
        let mut out_buf = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut out_buf);
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            let mut enc_infos = Vec::new();
            let extra_names: std::collections::HashSet<&str> =
                extra_encrypted.iter().map(|(n, _)| *n).collect();

            for i in 0..src.len() {
                let mut f = src.by_index(i).expect("entry");
                let name = f.name().expect("name").into_owned();
                if name.eq_ignore_ascii_case("META-INF/manifest.xml")
                    || extra_names.contains(name.as_str())
                {
                    continue;
                }
                let mut data = Vec::new();
                f.read_to_end(&mut data).expect("read");
                writer.start_file(&name, stored).expect("start");
                writer.write_all(&data).expect("write");
            }

            for (name, plain) in extra_encrypted {
                let mut info = OdfEncryptionInfo::aes128_pbkdf2_sha256(
                    *name,
                    b"0123456789abcdef".to_vec(),
                    *b"fedcba9876543210",
                    64,
                );
                info.compressed = true;
                let cipher = encrypt_hwpx_entry_with_info(plain, password, &mut info)
                    .expect("encrypt entry");
                enc_infos.push(info);
                writer.start_file(*name, stored).expect("start enc");
                writer.write_all(&cipher).expect("write enc");
            }

            let manifest = build_manifest_encryption_xml(&enc_infos);
            writer
                .start_file("META-INF/manifest.xml", stored)
                .expect("start manifest");
            writer
                .write_all(manifest.as_bytes())
                .expect("write manifest");
            writer.finish().expect("finish");
        }
        out_buf.into_inner()
    };

    // 1. Single-entry encrypted bomb in Contents/section0.xml (128 KiB plaintext, tiny ciphertext)
    let big_plain = vec![b'A'; 128 * 1024];
    let single_bomb = build_encrypted_hwpx(&[("Contents/section0.xml", &big_plain)]);
    let tight_single = ParseLimits::standard()
        .with_max_entry_bytes(16 * 1024)
        .with_max_total_uncompressed_bytes(64 * 1024);
    let err_single =
        parse_bytes_with_limits(&single_bomb, Some(password), &tight_single).unwrap_err();
    assert!(
        err_single.is_limit_exceeded(),
        "encrypted single-entry bomb must fail with LimitExceeded, got: {err_single}"
    );

    // 2. Encrypted bomb in optional BinData/* entry must NOT be silently swallowed
    let opt_bomb = build_encrypted_hwpx(&[("BinData/bomb.bin", &big_plain)]);
    let err_opt = parse_bytes_with_limits(&opt_bomb, Some(password), &tight_single).unwrap_err();
    assert!(
        err_opt.is_limit_exceeded(),
        "encrypted optional-entry bomb must fail with LimitExceeded, got: {err_opt}"
    );

    // 3. Cumulative encrypted decompression bomb: 4 * 12 KiB = 48 KiB plaintext > 32 KiB total
    let part = vec![b'B'; 12 * 1024];
    let cum_bomb = build_encrypted_hwpx(&[
        ("BinData/p0.bin", &part),
        ("BinData/p1.bin", &part),
        ("BinData/p2.bin", &part),
        ("BinData/p3.bin", &part),
    ]);
    let tight_cum = ParseLimits::standard()
        .with_max_entry_bytes(16 * 1024)
        .with_max_total_uncompressed_bytes(32 * 1024);
    let err_cum = parse_bytes_with_limits(&cum_bomb, Some(password), &tight_cum).unwrap_err();
    assert!(
        err_cum.is_limit_exceeded(),
        "encrypted cumulative decompression bomb must fail with LimitExceeded, got: {err_cum}"
    );
}

#[test]
fn hwp5_lenient_cfb_direct_bounds_and_metadata_limits() {
    let mut doc = Document::sample_demo();
    doc.sections[0].paragraphs.push(Paragraph::from_text(
        "가나다라마바사아자차카타파하 ".repeat(300),
    ));
    let mut hwp5 = serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwp5))
        .expect("serialize hwp5");

    let fat0 = [hwp5[76], hwp5[77], hwp5[78], hwp5[79]];
    hwp5[80..84].copy_from_slice(&fat0);

    assert!(cfb::CompoundFile::open(Cursor::new(&hwp5)).is_err());
    let lenient = LenientCfb::parse(&hwp5).expect("LenientCfb should handle duplicate DIFAT");

    let stream_err = lenient
        .read_stream_bounded("/FileHeader", 16)
        .expect_err("FileHeader (256B) > 16B must return LimitExceeded");
    assert!(
        stream_err.is_limit_exceeded(),
        "expected LimitExceeded from LenientCfb::read_stream_bounded, got: {stream_err}"
    );

    let meta_err = LenientCfb::parse_with_limits(&hwp5, 64, 64)
        .err()
        .expect("tight metadata cap must fail closed");
    assert!(
        meta_err.is_limit_exceeded(),
        "expected LimitExceeded from LenientCfb::parse_with_limits, got: {meta_err}"
    );
}
