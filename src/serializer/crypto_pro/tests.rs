use super::*;
use crate::model::Document;
use crate::serializer::{serialize_hwp5, serialize_hwpx};
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn decode_hex_array<const N: usize>(hex: &str) -> [u8; N] {
    let bytes = hex_decode(hex).expect("valid test vector hex");
    assert_eq!(bytes.len(), N, "hex length mismatch for {hex}");
    let mut out = [0u8; N];
    out.copy_from_slice(&bytes);
    out
}

#[test]
fn fips_180_4_sha384_and_sha512_official_vectors() {
    let two_block_msg = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmno\
                          ijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";

    // SHA-384 FIPS 180-4 vectors
    assert_eq!(
        hex_encode(&sha384(b"")),
        "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da\
         274edebfe76f65fbd51ad2f14898b95b"
    );
    assert_eq!(
        hex_encode(&sha384(b"abc")),
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed\
         8086072ba1e7cc2358baeca134c825a7"
    );
    assert_eq!(
        hex_encode(&sha384(two_block_msg)),
        "09330c33f71147e83d192fc782cd1b4753111b173b3b05d22fa08086e3b0f712\
         fcc7c71a557e2db966c3e9fa91746039"
    );

    // SHA-512 FIPS 180-4 vectors
    assert_eq!(
        hex_encode(&sha512(b"")),
        "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
         47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
    );
    assert_eq!(
        hex_encode(&sha512(b"abc")),
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
         2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );
    assert_eq!(
        hex_encode(&sha512(two_block_msg)),
        "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018\
         501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909"
    );
}

#[test]
fn sha384_and_sha512_streaming_chunk_invariance() {
    let payload: Vec<u8> = (0..600).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
    let expected_384 = sha384(&payload);
    let expected_512 = sha512(&payload);

    for chunk_size in [1usize, 7, 63, 111, 112, 113, 127, 128, 129, 257] {
        let mut h384 = Sha384Hasher::new();
        let mut h512 = Sha512Hasher::new();
        for chunk in payload.chunks(chunk_size) {
            h384.update(chunk);
            h512.update(chunk);
        }
        assert_eq!(h384.finalize_reset(), expected_384);
        assert_eq!(h512.finalize_reset(), expected_512);
        // Verify finalize_reset actually resets state to empty-message IV
        assert_eq!(h384.finalize(), sha384(b""));
        assert_eq!(h512.finalize(), sha512(b""));
    }
}

#[test]
fn rfc_4231_hmac_sha384_hmac_sha512_and_ct_eq() {
    // RFC 4231 Test Case 2 ("Jefe")
    let mac384_jefe = hmac_sha384(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        hex_encode(&mac384_jefe),
        "af45d2e376484031617f78d2b58a6b1b9c7ef464f5a01b47e42ec3736322445e\
         8e2240ca5e69e2c78b3239ecfab21649"
    );
    assert!(verify_hmac_sha384(
        b"Jefe",
        b"what do ya want for nothing?",
        &mac384_jefe
    ));

    let mac512_jefe = hmac_sha512(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        hex_encode(&mac512_jefe),
        "164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea250554\
         9758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737"
    );
    assert!(verify_hmac_sha512(
        b"Jefe",
        b"what do ya want for nothing?",
        &mac512_jefe
    ));

    // RFC 4231 Test Case 6 (131-byte key > 128-byte SHA-512 block size)
    let long_key = vec![0xaa; 131];
    let msg = b"Test Using Larger Than Block-Size Key - Hash Key First";
    assert_eq!(
        hex_encode(&hmac_sha384(&long_key, msg)),
        "4ece084485813e9088d2c63a041bc5b44f9ef1012a2b588f3cd11f05033ac4c6\
         0c2ef6ab4030fe8296248df163f44952"
    );
    assert_eq!(
        hex_encode(&hmac_sha512(&long_key, msg)),
        "80b24263c7c1a3ebb71493c1dd7be8b49b46d1f41b4aeec1121b013783f8f352\
         6b56d037e05f2598bd0fd2215d6a1e5295e64f73f63f0aec8b915a985d786598"
    );

    // 1-bit flip rejected by constant-time verifier
    let mut bad_mac = mac512_jefe;
    bad_mac[63] ^= 0x01;
    assert!(!verify_hmac_sha512(
        b"Jefe",
        b"what do ya want for nothing?",
        &bad_mac
    ));
    assert!(ct_eq(&mac512_jefe, &mac512_jefe));
    assert!(!ct_eq(&mac512_jefe, &bad_mac));
    assert!(!ct_eq(&mac512_jefe[..32], &mac512_jefe));
}

#[test]
fn rfc_5869_hkdf_sha256_and_sha512_vectors() {
    // RFC 5869 Appendix A.1 (Test Case 1, HKDF-SHA256)
    let ikm = vec![0x0b; 22];
    let salt = hex_decode("000102030405060708090a0b0c").unwrap();
    let info = hex_decode("f0f1f2f3f4f5f6f7f8f9").unwrap();

    let prk1 = hkdf_sha256_extract(&salt, &ikm);
    assert_eq!(
        hex_encode(&prk1),
        "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5"
    );
    let okm1 = hkdf_sha256_expand(&prk1, &info, 42).unwrap();
    assert_eq!(
        hex_encode(&okm1),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
    );
    assert_eq!(hkdf_sha256(&salt, &ikm, &info, 42).unwrap(), okm1);

    // RFC 5869 Appendix A.3 (Test Case 3, zero-length salt and info)
    let prk3 = hkdf_sha256_extract(&[], &ikm);
    assert_eq!(
        hex_encode(&prk3),
        "19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04"
    );
    let okm3 = hkdf_sha256(&[], &ikm, &[], 42).unwrap();
    assert_eq!(
        hex_encode(&okm3),
        "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"
    );

    // HKDF-SHA512 extract + expand vector
    let prk512 = hkdf_sha512_extract(&salt, &ikm);
    assert_eq!(
        hex_encode(&prk512),
        "665799823737ded04a88e47e54a5890bb2c3d247c7a4254a8e61350723590a26\
         c36238127d8661b88cf80ef802d57e2f7cebcf1e00e083848be19929c61b4237"
    );
    let okm512 = hkdf_sha512(&salt, &ikm, &info, 64).unwrap();
    assert_eq!(
        hex_encode(&okm512),
        "832390086cda71fb47625bb5ceb168e4c8e26a1a16ed34d9fc7fe92c14815793\
         38da362cb8d9f925d7cbcce0dff7098769cf15959867d571c1715450cb530137"
    );

    // Zero-length OKM and RFC 5869 length-limit enforcement
    assert!(hkdf_sha256(&salt, &ikm, &info, 0).unwrap().is_empty());
    assert!(hkdf_sha512(&salt, &ikm, &info, 0).unwrap().is_empty());
    assert!(hkdf_sha256(&salt, &ikm, &info, 255 * 32 + 1).is_err());
    assert!(hkdf_sha512(&salt, &ikm, &info, 255 * 64 + 1).is_err());
}

#[test]
fn fips_197_aes256_and_nist_sp_800_38d_aes256_gcm_vectors() {
    // FIPS 197 Appendix C.3 (AES-256 single block)
    let k_fips: [u8; 32] =
        decode_hex_array("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
    let p_fips: [u8; 16] = decode_hex_array("00112233445566778899aabbccddeeff");
    assert_eq!(
        hex_encode(&aes256_encrypt_block(&k_fips, &p_fips)),
        "8ea2b7ca516745bfeafc49904b496089"
    );

    // NIST SP 800-38D Test Case 13 (zero key, zero 96-bit IV, empty PT/AAD)
    let (ct13, tag13) = aes256_gcm_seal(&[0u8; 32], &[0u8; 12], b"", b"");
    assert!(ct13.is_empty());
    assert_eq!(hex_encode(&tag13), "530f8afbc74536b9a963b4f1c4cb738b");
    assert_eq!(
        aes256_gcm_open(&[0u8; 32], &[0u8; 12], b"", &ct13, &tag13).unwrap(),
        b""
    );

    // NIST SP 800-38D Test Case 14 (zero key, zero 96-bit IV, 16-byte zero PT)
    let (ct14, tag14) = aes256_gcm_seal(&[0u8; 32], &[0u8; 12], b"", &[0u8; 16]);
    assert_eq!(hex_encode(&ct14), "cea7403d4d606b6e074ec5d3baf39d18");
    assert_eq!(hex_encode(&tag14), "d0d1c8a799996bf0265b98b5d48ab919");
    assert_eq!(
        aes256_gcm_open(&[0u8; 32], &[0u8; 12], b"", &ct14, &tag14).unwrap(),
        [0u8; 16]
    );

    // NIST SP 800-38D Test Case 15 (64-byte PT, empty AAD)
    let k15: [u8; 32] =
        decode_hex_array("feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308");
    let iv15: [u8; 12] = decode_hex_array("cafebabefacedbaddecaf888");
    let pt15 = hex_decode(
        "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a72\
         1c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b391aafd255",
    )
    .unwrap();
    let (ct15, tag15) = aes256_gcm_seal(&k15, &iv15, b"", &pt15);
    assert_eq!(
        hex_encode(&ct15),
        "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa\
         8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662898015ad"
    );
    assert_eq!(hex_encode(&tag15), "b094dac5d93471bdec1a502270e3cc6c");
    assert_eq!(
        aes256_gcm_open(&k15, &iv15, b"", &ct15, &tag15).unwrap(),
        pt15
    );

    // NIST SP 800-38D Test Case 16 (60-byte PT + 20-byte AAD)
    let aad16 = hex_decode("feedfacedeadbeeffeedfacedeadbeefabaddad2").unwrap();
    let pt16 = hex_decode(
        "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a72\
         1c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
    )
    .unwrap();
    let (ct16, tag16) = aes256_gcm_seal(&k15, &iv15, &aad16, &pt16);
    assert_eq!(
        hex_encode(&ct16),
        "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa\
         8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662"
    );
    assert_eq!(hex_encode(&tag16), "76fc6ece0f4e1768cddf8853bb2d551b");
    assert_eq!(
        aes256_gcm_open(&k15, &iv15, &aad16, &ct16, &tag16).unwrap(),
        pt16
    );
}

#[test]
fn aes256_gcm_non_standard_iv_and_1bit_tamper_rejection() {
    let key = [0x42u8; 32];
    let iv60 = [0x99u8; 60];
    let aad = b"header-metadata-v1";
    let pt = b"Arbitrary-length IV AES-256-GCM payload for HWPX sealing";

    assert!(aes256_gcm_seal_with_iv(&key, &[], aad, pt).is_err());

    let (ct, tag) = aes256_gcm_seal_with_iv(&key, &iv60, aad, pt).unwrap();
    let opened = aes256_gcm_open_with_iv(&key, &iv60, aad, &ct, &tag).unwrap();
    assert_eq!(opened, pt);

    // 1-bit flip in ciphertext
    let mut bad_ct = ct.clone();
    bad_ct[0] ^= 0x01;
    assert!(aes256_gcm_open_with_iv(&key, &iv60, aad, &bad_ct, &tag).is_err());

    // 1-bit flip in AAD
    let mut bad_aad = aad.to_vec();
    let last_idx = bad_aad.len() - 1;
    bad_aad[last_idx] ^= 0x80;
    assert!(aes256_gcm_open_with_iv(&key, &iv60, &bad_aad, &ct, &tag).is_err());

    // 1-bit flip in tag
    let mut bad_tag = tag;
    bad_tag[15] ^= 0x01;
    assert!(aes256_gcm_open_with_iv(&key, &iv60, aad, &ct, &bad_tag).is_err());

    // 1-bit flip in IV
    let mut bad_iv = iv60;
    bad_iv[30] ^= 0x04;
    assert!(aes256_gcm_open_with_iv(&key, &bad_iv, aad, &ct, &tag).is_err());
}

#[test]
fn rfc_8439_poly1305_and_chacha20_poly1305_official_vectors() {
    // RFC 8439 §2.5.2 Poly1305 test vector
    let otk: [u8; 32] =
        decode_hex_array("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b");
    let msg = b"Cryptographic Forum Research Group";
    let mac = poly1305_mac(&otk, msg);
    assert_eq!(hex_encode(&mac), "a8061dc1305136c6c22b8baf0c0127a9");

    // Streaming Poly1305 chunk invariance
    let mut poly = Poly1305::new(&otk);
    for ch in msg.chunks(3) {
        poly.update(ch);
    }
    assert_eq!(poly.finalize(), mac);

    // RFC 8439 §2.8.2 AEAD_CHACHA20_POLY1305 official test vector
    let key: [u8; 32] =
        decode_hex_array("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
    let nonce: [u8; 12] = decode_hex_array("070000004041424344454647");
    let aad = hex_decode("50515253c0c1c2c3c4c5c6c7").unwrap();
    let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip \
               for the future, sunscreen would be it.";

    let (ct, tag) = chacha20_poly1305_seal(&key, &nonce, &aad, pt);
    assert_eq!(
        hex_encode(&ct),
        "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6\
         3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36\
         92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc\
         3ff4def08e4b7a9de576d26586cec64b6116"
    );
    assert_eq!(hex_encode(&tag), "1ae10b594f09e26a7e902ecbd0600691");

    let opened = chacha20_poly1305_open(&key, &nonce, &aad, &ct, &tag).unwrap();
    assert_eq!(opened, pt);

    // 1-bit tamper rejection across ciphertext, AAD, tag, nonce, and key
    let mut bad_ct = ct.clone();
    bad_ct[ct.len() / 2] ^= 0x02;
    assert!(chacha20_poly1305_open(&key, &nonce, &aad, &bad_ct, &tag).is_err());

    let mut bad_aad = aad.clone();
    bad_aad[0] ^= 0x01;
    assert!(chacha20_poly1305_open(&key, &nonce, &bad_aad, &ct, &tag).is_err());

    let mut bad_tag = tag;
    bad_tag[0] ^= 0x01;
    assert!(chacha20_poly1305_open(&key, &nonce, &aad, &ct, &bad_tag).is_err());

    let mut bad_nonce = nonce;
    bad_nonce[11] ^= 0x01;
    assert!(chacha20_poly1305_open(&key, &bad_nonce, &aad, &ct, &tag).is_err());

    let mut bad_key = key;
    bad_key[31] ^= 0x01;
    assert!(chacha20_poly1305_open(&bad_key, &nonce, &aad, &ct, &tag).is_err());
}

#[test]
fn aead_unified_dispatch_roundtrips_both_ciphers() {
    let key = [0x5au8; 32];
    let nonce = [0xa5u8; 12];
    let aad = b"hwpx-aad-context";
    let payloads: [&[u8]; 3] = [
        b"",
        b"short",
        "한글 문서 무결성 봉인 AEAD 테스트 데이터 (AES-256-GCM & ChaCha20-Poly1305)".as_bytes(),
    ];

    for alg in [AeadAlgorithm::Aes256Gcm, AeadAlgorithm::ChaCha20Poly1305] {
        for pt in payloads {
            let (ct, tag) = aead_seal(alg, &key, &nonce, aad, pt);
            let dec = aead_open(alg, &key, &nonce, aad, &ct, &tag).unwrap();
            assert_eq!(dec, pt);
        }
    }
}

#[test]
fn exc_c14n_namespace_and_attribute_sorting_invariants() {
    // 1. Attribute sorting: unprefixed first by local name, then prefixed by (ns_uri, local_name).
    // Notice prefix "z" maps to URI "http://a" (< "http://b" for prefix "a"), so z:beta MUST sort BEFORE a:alpha!
    // Also unused namespace xmlns:unused MUST be excluded under Exc-C14N!
    let input = r#"<n0:root xmlns:unused="http://unused" xmlns:z="http://a" xmlns:a="http://b" xmlns:n0="http://n0" b="2" a="1">
  <n1:child xmlns:n1="http://c" a:alpha="v1" z:beta="v2" plain="v0" n0:keep="v3"/>
</n0:root>"#;

    let c14n = canonicalize_xml_exc_c14n(input).unwrap();
    assert_eq!(
        c14n,
        "<n0:root xmlns:n0=\"http://n0\" a=\"1\" b=\"2\">\n  \
         <n1:child xmlns:a=\"http://b\" xmlns:n1=\"http://c\" xmlns:z=\"http://a\" \
         plain=\"v0\" z:beta=\"v2\" a:alpha=\"v1\" n0:keep=\"v3\"></n1:child>\n\
         </n0:root>"
    );

    // 2. Default namespace precedes prefixed namespaces; default reset xmlns="" emitted only when needed.
    let default_ns = r#"<doc xmlns:b="http://b" xmlns="http://default" b:k="1"><inner xmlns=""><leaf/></inner></doc>"#;
    let c14n_def = canonicalize_xml_exc_c14n(default_ns).unwrap();
    assert_eq!(
        c14n_def,
        "<doc xmlns=\"http://default\" xmlns:b=\"http://b\" b:k=\"1\">\
         <inner xmlns=\"\"><leaf></leaf></inner></doc>"
    );

    // 3. InclusiveNamespaces PrefixList forces emission of listed unused prefixes.
    let inc_input = r#"<root xmlns:x="http://x" xmlns:y="http://y"><child/></root>"#;
    let opts = ExcC14nOptions::new().with_inclusive_prefixes(["x"]);
    let c14n_inc = canonicalize_xml_exc_c14n_with_options(inc_input, &opts).unwrap();
    assert_eq!(
        c14n_inc,
        "<root xmlns:x=\"http://x\"><child></child></root>"
    );
}

#[test]
fn exc_c14n_empty_expansion_entities_cdata_crlf_and_comments() {
    let raw = "\u{FEFF}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\
               <!-- top comment -->\r\n\
               <doc a='1 &amp; 2\t\n&#x9;&#xA;&#xD;&quot;&apos;'>\r\n  \
               <empty/>\r\n  \
               <text>&lt;tag&gt; &amp; &apos;quote&apos; &quot;dbl&quot; &#xD;<![CDATA[x < y & z > 0]]></text>\r\n  \
               <!-- inner comment -->\r\n\
               </doc>\r\n\
               <!-- trailing comment -->";

    // Default Exc-C14N strips comments
    let without_comments = canonicalize_xml_exc_c14n(raw).unwrap();
    assert_eq!(
        without_comments,
        "<doc a=\"1 &amp; 2  &#x9;&#xA;&#xD;&quot;'\">\n  \
         <empty></empty>\n  \
         <text>&lt;tag&gt; &amp; 'quote' \"dbl\" &#xD;x &lt; y &amp; z &gt; 0</text>\n  \n\
         </doc>"
    );
    // Idempotence invariant
    assert_eq!(
        canonicalize_xml_exc_c14n(&without_comments).unwrap(),
        without_comments
    );

    // With-comments mode retains comments with C14N outside-root newline rules
    let with_comments =
        canonicalize_xml_exc_c14n_with_options(raw, &ExcC14nOptions::new().with_comments(true))
            .unwrap();
    assert!(with_comments.starts_with("<!-- top comment -->\n<doc "));
    assert!(with_comments.contains("<!-- inner comment -->"));
    assert!(with_comments.ends_with("</doc>\n<!-- trailing comment -->"));
}

#[test]
fn exc_c14n_rejects_malformed_and_unbound_prefix_xml() {
    assert!(canonicalize_xml_exc_c14n("").is_err());
    assert!(canonicalize_xml_exc_c14n("<unbound:elem/>").is_err());
    assert!(canonicalize_xml_exc_c14n("<a><b></a></b>").is_err());
    assert!(canonicalize_xml_exc_c14n("<a><b/>").is_err());
}

fn repackage_hwpx_with_modified_entry(
    original_hwpx: &[u8],
    target_entry: &str,
    mutator: impl FnOnce(&[u8]) -> Vec<u8>,
) -> Vec<u8> {
    let mut reader = ZipArchive::new(Cursor::new(original_hwpx)).unwrap();
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let mut mutator = Some(mutator);
    let mut mutated = false;
    for idx in 0..reader.len() {
        let mut entry = reader.by_index(idx).unwrap();
        let name = entry.name().unwrap().into_owned();
        let method = if name == "mimetype" {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        if name == target_entry {
            let f = mutator
                .take()
                .expect("duplicate target entry in HWPX archive");
            data = f(&data);
            mutated = true;
        }
        writer
            .start_file(
                &name,
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
        writer.write_all(&data).unwrap();
    }
    assert!(mutated, "target entry {target_entry} not found in HWPX");
    writer.finish().unwrap().into_inner()
}

#[test]
fn hwpx_package_seal_hmac_and_1bit_tamper_detection() {
    let doc = Document::sample_demo();
    let hwpx_bytes = serialize_hwpx(&doc).expect("serialize_hwpx");
    let key = b"super-secret-hwpx-signing-key-2026";
    let opts = PackageSealOptions {
        mac_algorithm: SealMacAlgorithm::HmacSha512,
        signer_id: Some("hwp2x-signer@example.org".to_string()),
        canonicalize_xml_entries: true,
    };

    let manifest = seal_package_hmac(&hwpx_bytes, key, &opts).unwrap();
    assert_eq!(manifest.package_kind, PackageKind::Hwpx);
    assert!(manifest.entries.iter().any(|e| e.path == "mimetype"));
    assert!(
        manifest
            .entries
            .iter()
            .any(|e| e.path == "Contents/section0.xml" && e.canonical_xml_sha256_hex.is_some())
    );
    // Manifest XML itself must be Exc-C14N stable
    assert_eq!(
        canonicalize_xml_exc_c14n(&manifest.canonical_manifest_xml).unwrap(),
        manifest.canonical_manifest_xml
    );

    let report = verify_package_seal(&hwpx_bytes, &manifest, key).unwrap();
    assert!(report.valid, "expected valid report: {report:?}");
    assert!(report.mac_valid);
    assert!(report.manifest_c14n_valid);
    assert!(report.package_digest_valid);
    assert_eq!(report.verified_entries, manifest.entries.len());

    // 1-bit flip in raw HWPX container bytes (middle + end) MUST be detected
    for offset in [hwpx_bytes.len() / 2, hwpx_bytes.len() - 1] {
        let mut flipped = hwpx_bytes.clone();
        flipped[offset] ^= 0x01;
        let bad_report = verify_package_seal(&flipped, &manifest, key).unwrap();
        assert!(
            !bad_report.valid,
            "1-bit flip at offset {offset} must fail verification"
        );
        assert!(!bad_report.package_digest_valid);
    }

    // Re-packaged HWPX with a 1-byte XML edit MUST pinpoint Contents/section0.xml
    let tampered_hwpx =
        repackage_hwpx_with_modified_entry(&hwpx_bytes, "Contents/section0.xml", |bytes| {
            let mut out = bytes.to_vec();
            out.push(b' ');
            out
        });
    let entry_report = verify_package_seal(&tampered_hwpx, &manifest, key).unwrap();
    assert!(!entry_report.valid);
    assert!(
        entry_report
            .tampered_entries
            .contains(&"Contents/section0.xml".to_string())
    );

    // Wrong key or 1-bit MAC flip MUST fail MAC verification
    let wrong_key_report = verify_package_seal(&hwpx_bytes, &manifest, b"wrong-key").unwrap();
    assert!(!wrong_key_report.valid);
    assert!(!wrong_key_report.mac_valid);

    let mut bad_manifest = manifest.clone();
    let mut mac_bytes = hex_decode(&bad_manifest.mac_hex).unwrap();
    mac_bytes[0] ^= 0x01;
    bad_manifest.mac_hex = hex_encode(&mac_bytes);
    let bad_mac_report = verify_package_seal(&hwpx_bytes, &bad_manifest, key).unwrap();
    assert!(!bad_mac_report.valid);
    assert!(!bad_mac_report.mac_valid);

    // Mutating a struct field without updating canonical_manifest_xml MUST fail c14n consistency
    let mut forged_fields = manifest;
    forged_fields.entries[0].byte_len += 1;
    let forged_report = verify_package_seal(&hwpx_bytes, &forged_fields, key).unwrap();
    assert!(!forged_report.valid);
    assert!(!forged_report.manifest_c14n_valid);
}

#[test]
fn hwp5_package_seal_hmac_and_1bit_tamper_detection() {
    let doc = Document::sample_demo();
    let hwp5_bytes = serialize_hwp5(&doc).expect("serialize_hwp5");
    let key = b"hwp5-ole2-seal-key-2026";
    let opts = PackageSealOptions {
        mac_algorithm: SealMacAlgorithm::HmacSha384,
        signer_id: Some("hwp5-auditor".to_string()),
        canonicalize_xml_entries: false,
    };

    let manifest = seal_package_hmac(&hwp5_bytes, key, &opts).unwrap();
    assert_eq!(manifest.package_kind, PackageKind::Hwp5);
    assert!(
        manifest
            .entries
            .iter()
            .any(|e| e.path.ends_with("FileHeader"))
    );
    assert!(
        manifest
            .entries
            .iter()
            .any(|e| e.path.ends_with("Section0"))
    );
    // Verify control-char stream path (\x05HwpSummaryInformation) is safely percent-encoded in Exc-C14N XML
    assert!(
        manifest
            .canonical_manifest_xml
            .contains("%05HwpSummaryInformation")
    );

    let report = verify_package_seal(&hwp5_bytes, &manifest, key).unwrap();
    assert!(report.valid, "expected valid HWP5 seal: {report:?}");
    assert_eq!(report.package_kind, PackageKind::Hwp5);

    // Flip 1 bit in FileHeader area AND 1 bit near end of OLE2 container
    for offset in [512usize.min(hwp5_bytes.len() - 1), hwp5_bytes.len() - 3] {
        let mut tampered = hwp5_bytes.clone();
        tampered[offset] ^= 0x01;
        let bad = verify_package_seal(&tampered, &manifest, key).unwrap();
        assert!(
            !bad.valid,
            "HWP5 1-bit flip at offset {offset} must be detected"
        );
        assert!(!bad.package_digest_valid);
    }
}

#[test]
fn hwpx_and_hwp5_aead_envelopes_roundtrip_wire_and_tamper_rejection() {
    let doc = Document::sample_demo();
    let hwpx_bytes = serialize_hwpx(&doc).expect("serialize_hwpx");
    let hwp5_bytes = serialize_hwp5(&doc).expect("serialize_hwp5");
    let master_key = b"enterprise-master-kms-key-material-32+";

    let cases = [
        (
            hwpx_bytes.as_slice(),
            AeadAlgorithm::Aes256Gcm,
            [0x11u8; 32],
            [0x22u8; 12],
        ),
        (
            hwp5_bytes.as_slice(),
            AeadAlgorithm::ChaCha20Poly1305,
            [0x33u8; 32],
            [0x44u8; 12],
        ),
    ];

    for (pkg, alg, salt, nonce) in cases {
        let opts = EnvelopeSealOptions::new(alg, salt, nonce).with_signer_id("wave17-kms");
        let envelope = seal_envelope_aead(pkg, master_key, &opts).unwrap();

        // Wire roundtrip (H2SE binary codec)
        let wire = envelope.encode_bytes().unwrap();
        assert_eq!(&wire[..4], &H2SE_MAGIC);
        let decoded = SealedPackageEnvelope::decode_bytes(&wire).unwrap();
        assert_eq!(decoded, envelope);

        // Authenticated open returns exact original bytes
        let recovered = open_envelope_aead(&decoded, master_key).unwrap();
        assert_eq!(recovered, pkg);

        // 1-bit tamper in ciphertext
        let mut bad_ct = decoded.clone();
        bad_ct.ciphertext[0] ^= 0x01;
        assert!(open_envelope_aead(&bad_ct, master_key).is_err());

        // 1-bit tamper in tag
        let mut bad_tag = decoded.clone();
        bad_tag.tag[15] ^= 0x01;
        assert!(open_envelope_aead(&bad_tag, master_key).is_err());

        // 1-bit tamper in AAD manifest XML
        let mut bad_aad = decoded.clone();
        bad_aad.aad_manifest_xml.push(' ');
        assert!(open_envelope_aead(&bad_aad, master_key).is_err());

        // 1-bit tamper in salt
        let mut bad_salt = decoded.clone();
        bad_salt.salt[7] ^= 0x01;
        assert!(open_envelope_aead(&bad_salt, master_key).is_err());

        // Wrong master key
        assert!(open_envelope_aead(&decoded, b"wrong-master-key").is_err());
    }
}

#[test]
fn seal_mac_algorithms_sha256_sha384_sha512() {
    let doc = Document::sample_demo();
    let hwpx_bytes = serialize_hwpx(&doc).expect("serialize_hwpx");
    let key = b"multi-alg-hmac-test-key";

    for (alg, expected_hex_len) in [
        (SealMacAlgorithm::HmacSha256, 64usize),
        (SealMacAlgorithm::HmacSha384, 96usize),
        (SealMacAlgorithm::HmacSha512, 128usize),
    ] {
        let opts = PackageSealOptions {
            mac_algorithm: alg,
            signer_id: None,
            canonicalize_xml_entries: true,
        };
        let manifest = seal_package_hmac(&hwpx_bytes, key, &opts).unwrap();
        assert_eq!(manifest.mac_hex.len(), expected_hex_len);
        let report = verify_package_seal(&hwpx_bytes, &manifest, key).unwrap();
        assert!(report.valid);
    }
}
