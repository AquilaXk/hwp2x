//! OASIS ODF 1.2 / HWPX `META-INF/manifest.xml` encryption descriptor parser,
//! PBKDF2-HMAC-SHA1/SHA256 key derivation, and AES-128/256-CBC entry encryptor/decryptor.

use crate::error::{Hwp2xError, Result};
use crate::parser::hwp5::crypto::{
    decrypt_aes128_cbc_pkcs7, decrypt_aes128_cbc_raw, decrypt_aes256_cbc_pkcs7,
    decrypt_aes256_cbc_raw, encrypt_aes128_cbc_pkcs7, encrypt_aes256_cbc_pkcs7, pbkdf2_hmac_sha1,
    pbkdf2_hmac_sha256, sha1, sha256,
};
use crate::parser::hwpx::header::{attr_str, local_name};
use base64::Engine;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::HashMap;
use std::io::{Read, Write};

const MAX_INFLATED_BYTES: u64 = 64 * 1024 * 1024;

pub const URI_AES128_CBC: &str = "http://www.w3.org/2001/04/xmlenc#aes128-cbc";
pub const URI_AES256_CBC: &str = "http://www.w3.org/2001/04/xmlenc#aes256-cbc";
pub const URI_SHA1: &str = "http://www.w3.org/2000/09/xmldsig#sha1";
pub const URI_SHA256: &str = "http://www.w3.org/2000/09/xmldsig#sha256";
pub const URI_CHECKSUM_SHA256_1K: &str =
    "urn:oasis:names:tc:opendocument:xmlns:manifest:1.0#sha256-1k";
pub const URI_CHECKSUM_SHA1_1K: &str = "urn:oasis:names:tc:opendocument:xmlns:manifest:1.0#sha1-1k";

/// Supported symmetric block ciphers in ODF 1.2 / HWPX manifest encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OdfCipherAlgorithm {
    #[default]
    Aes128Cbc,
    Aes256Cbc,
}

impl OdfCipherAlgorithm {
    pub fn key_size(self) -> usize {
        match self {
            Self::Aes128Cbc => 16,
            Self::Aes256Cbc => 32,
        }
    }

    pub fn uri(self) -> &'static str {
        match self {
            Self::Aes128Cbc => URI_AES128_CBC,
            Self::Aes256Cbc => URI_AES256_CBC,
        }
    }
}

/// PBKDF2 pseudorandom function hash family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OdfKdfHash {
    #[default]
    Sha1,
    Sha256,
}

/// Start-key pre-hash applied to the UTF-8 password before PBKDF2 (OASIS ODF 1.2 Part 3 §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OdfStartKeyHash {
    None,
    #[default]
    Sha1,
    Sha256,
}

/// Parsed OASIS ODF 1.2 / HWPX `<encryption-data>` metadata for a single archive entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OdfEncryptionInfo {
    pub full_path: String,
    pub media_type: String,
    pub unencrypted_size: Option<u64>,
    pub algorithm: OdfCipherAlgorithm,
    pub algorithm_uri: String,
    pub iv: Vec<u8>,
    pub salt: Vec<u8>,
    pub iteration_count: u32,
    pub key_size: usize,
    pub kdf_hash: OdfKdfHash,
    pub start_key_hash: OdfStartKeyHash,
    pub checksum_type: Option<String>,
    pub checksum: Option<Vec<u8>>,
    /// Whether the plaintext is raw-deflate compressed prior to encryption (ODF 1.2 default).
    pub compressed: bool,
}

impl Default for OdfEncryptionInfo {
    fn default() -> Self {
        Self {
            full_path: String::new(),
            media_type: "application/xml".to_string(),
            unencrypted_size: None,
            algorithm: OdfCipherAlgorithm::Aes128Cbc,
            algorithm_uri: URI_AES128_CBC.to_string(),
            iv: vec![0u8; 16],
            salt: vec![0u8; 16],
            iteration_count: 1024,
            key_size: 16,
            kdf_hash: OdfKdfHash::Sha1,
            start_key_hash: OdfStartKeyHash::Sha1,
            checksum_type: Some(URI_CHECKSUM_SHA256_1K.to_string()),
            checksum: None,
            compressed: false,
        }
    }
}

impl OdfEncryptionInfo {
    /// Convenience descriptor for AES-128-CBC + PBKDF2-HMAC-SHA1 (ODF 1.2 standard).
    pub fn aes128_pbkdf2_sha1(
        full_path: impl Into<String>,
        salt: Vec<u8>,
        iv: [u8; 16],
        iteration_count: u32,
    ) -> Self {
        Self {
            full_path: full_path.into(),
            algorithm: OdfCipherAlgorithm::Aes128Cbc,
            algorithm_uri: URI_AES128_CBC.to_string(),
            iv: iv.to_vec(),
            salt,
            iteration_count: iteration_count.max(1),
            key_size: 16,
            kdf_hash: OdfKdfHash::Sha1,
            start_key_hash: OdfStartKeyHash::Sha1,
            checksum_type: Some(URI_CHECKSUM_SHA1_1K.to_string()),
            checksum: None,
            compressed: false,
            ..Self::default()
        }
    }

    /// Convenience descriptor for AES-128-CBC + PBKDF2-HMAC-SHA256.
    pub fn aes128_pbkdf2_sha256(
        full_path: impl Into<String>,
        salt: Vec<u8>,
        iv: [u8; 16],
        iteration_count: u32,
    ) -> Self {
        Self {
            full_path: full_path.into(),
            algorithm: OdfCipherAlgorithm::Aes128Cbc,
            algorithm_uri: URI_AES128_CBC.to_string(),
            iv: iv.to_vec(),
            salt,
            iteration_count: iteration_count.max(1),
            key_size: 16,
            kdf_hash: OdfKdfHash::Sha256,
            start_key_hash: OdfStartKeyHash::Sha256,
            checksum_type: Some(URI_CHECKSUM_SHA256_1K.to_string()),
            checksum: None,
            compressed: false,
            ..Self::default()
        }
    }

    /// Convenience descriptor for AES-256-CBC + PBKDF2-HMAC-SHA256 (modern Hancom HWPX / ODF 1.2).
    pub fn aes256_pbkdf2_sha256(
        full_path: impl Into<String>,
        salt: Vec<u8>,
        iv: [u8; 16],
        iteration_count: u32,
    ) -> Self {
        Self {
            full_path: full_path.into(),
            algorithm: OdfCipherAlgorithm::Aes256Cbc,
            algorithm_uri: URI_AES256_CBC.to_string(),
            iv: iv.to_vec(),
            salt,
            iteration_count: iteration_count.max(1),
            key_size: 32,
            kdf_hash: OdfKdfHash::Sha256,
            start_key_hash: OdfStartKeyHash::Sha256,
            checksum_type: Some(URI_CHECKSUM_SHA256_1K.to_string()),
            checksum: None,
            compressed: true,
            ..Self::default()
        }
    }
}

/// Returns `true` if `META-INF/manifest.xml` declares encrypted entries.
pub fn is_manifest_encrypted(manifest_xml: &str) -> bool {
    manifest_xml.contains("encryption-data") || manifest_xml.contains("EncryptedData")
}

/// Parse all encrypted `<file-entry>` descriptors from an ODF 1.2 / HWPX `META-INF/manifest.xml`,
/// enforcing the default PBKDF2 iteration ceiling (`DEFAULT_MAX_PBKDF2_ITERATIONS`).
pub fn parse_manifest_encryption(manifest_xml: &str) -> Result<Vec<OdfEncryptionInfo>> {
    parse_manifest_encryption_with_max_iterations(manifest_xml, DEFAULT_MAX_PBKDF2_ITERATIONS)
}

/// Parse all encrypted `<file-entry>` descriptors from an ODF 1.2 / HWPX `META-INF/manifest.xml`,
/// rejecting any entry whose PBKDF2 `iteration-count` exceeds `max_iterations` fail-closed.
pub fn parse_manifest_encryption_with_max_iterations(
    manifest_xml: &str,
    max_iterations: u32,
) -> Result<Vec<OdfEncryptionInfo>> {
    let mut reader = Reader::from_str(manifest_xml);
    reader.config_mut().trim_text(true);

    let mut out = Vec::new();
    let mut cur_path = String::new();
    let mut cur_media = String::new();
    let mut cur_size: Option<u64> = None;
    let mut cur_enc: Option<OdfEncryptionInfo> = None;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::DocType(_)) => {
                return Err(Hwp2xError::InvalidFormat(
                    "HWPX manifest.xml forbids XML DOCTYPE/DTD declarations (fail-closed XXE guard)"
                        .to_string(),
                ));
            }
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                match name.as_str() {
                    "file-entry" => {
                        cur_path = attr_str(&e, "full-path").unwrap_or_default();
                        cur_media = attr_str(&e, "media-type").unwrap_or_default();
                        cur_size = attr_str(&e, "size").and_then(|s| s.parse::<u64>().ok());
                        cur_enc = None;
                    }
                    "encryption-data" => {
                        let mut info = OdfEncryptionInfo {
                            full_path: cur_path.clone(),
                            media_type: cur_media.clone(),
                            unencrypted_size: cur_size,
                            checksum_type: attr_str(&e, "checksum-type"),
                            checksum: attr_str(&e, "checksum").and_then(|b64| decode_b64(&b64)),
                            // Per ODF 1.2 Part 3 §3.4.1, entries carrying unencrypted `size` are
                            // deflate-compressed before encryption unless explicitly overridden.
                            compressed: cur_size.is_some(),
                            ..OdfEncryptionInfo::default()
                        };
                        if let Some(comp_attr) = attr_str(&e, "compressed") {
                            info.compressed =
                                comp_attr == "1" || comp_attr.eq_ignore_ascii_case("true");
                        }
                        cur_enc = Some(info);
                    }
                    "algorithm" | "key-derivation" | "start-key-generation" => {
                        if let Some(info) = cur_enc.as_mut() {
                            apply_encryption_child(&name, &e, info, max_iterations)?;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref());
                if let Some(info) = cur_enc.as_mut() {
                    apply_encryption_child(&name, &e, info, max_iterations)?;
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "encryption-data" {
                    if let Some(info) = cur_enc.take() {
                        out.push(info);
                    }
                } else if name == "file-entry" {
                    if let Some(info) = cur_enc.take() {
                        out.push(info);
                    }
                    cur_path.clear();
                    cur_media.clear();
                    cur_size = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    Ok(out)
}

/// Default maximum PBKDF2 iteration count accepted when decrypting untrusted HWPX manifests.
pub const DEFAULT_MAX_PBKDF2_ITERATIONS: u32 = 1_000_000;

/// Parse `META-INF/manifest.xml` into a lookup map keyed by entry `full-path`.
pub fn parse_manifest_encryption_map(
    manifest_xml: &str,
) -> Result<HashMap<String, OdfEncryptionInfo>> {
    let entries = parse_manifest_encryption(manifest_xml)?;
    Ok(entries
        .into_iter()
        .map(|info| (info.full_path.clone(), info))
        .collect())
}

fn apply_encryption_child(
    name: &str,
    e: &BytesStart<'_>,
    info: &mut OdfEncryptionInfo,
    max_iterations: u32,
) -> Result<()> {
    match name {
        "algorithm" => {
            if let Some(uri) = attr_str(e, "algorithm-name") {
                let lower = uri.to_ascii_lowercase();
                if lower.contains("aes256") || lower.contains("aes-256") {
                    info.algorithm = OdfCipherAlgorithm::Aes256Cbc;
                    info.key_size = 32;
                } else if lower.contains("aes128") || lower.contains("aes-128") {
                    info.algorithm = OdfCipherAlgorithm::Aes128Cbc;
                    info.key_size = 16;
                } else {
                    return Err(Hwp2xError::Unsupported(format!(
                        "Unsupported ODF/HWPX cipher algorithm: {uri}"
                    )));
                }
                info.algorithm_uri = uri;
            }
            if let Some(iv_b64) = attr_str(e, "initialisation-vector")
                .or_else(|| attr_str(e, "initialization-vector"))
            {
                info.iv = decode_b64(&iv_b64).ok_or_else(|| {
                    Hwp2xError::InvalidFormat("Invalid base64 IV in manifest.xml".to_string())
                })?;
            }
        }
        "key-derivation" => {
            if let Some(kdf_name) = attr_str(e, "key-derivation-name") {
                let lower = kdf_name.to_ascii_lowercase();
                if lower.contains("sha256") || lower.contains("sha-256") {
                    info.kdf_hash = OdfKdfHash::Sha256;
                }
            }
            if let Some(prf) = attr_str(e, "prf") {
                let lower = prf.to_ascii_lowercase();
                if lower.contains("sha256") || lower.contains("sha-256") {
                    info.kdf_hash = OdfKdfHash::Sha256;
                } else if lower.contains("sha1") || lower.contains("sha-1") {
                    info.kdf_hash = OdfKdfHash::Sha1;
                }
            }
            if let Some(iters) = attr_str(e, "iteration-count").and_then(|s| s.parse::<u32>().ok())
            {
                if iters > max_iterations {
                    return Err(Hwp2xError::LimitExceeded(format!(
                        "HWPX PBKDF2 iteration-count ({iters}) exceeds maximum allowed limit ({max_iterations})"
                    )));
                }
                info.iteration_count = iters.max(1);
            }
            if let Some(ks) = attr_str(e, "key-size").and_then(|s| s.parse::<usize>().ok())
                && (ks == 16 || ks == 32)
            {
                info.key_size = ks;
                if ks == 32 {
                    info.algorithm = OdfCipherAlgorithm::Aes256Cbc;
                }
            }
            if let Some(salt_b64) = attr_str(e, "salt") {
                info.salt = decode_b64(&salt_b64).ok_or_else(|| {
                    Hwp2xError::InvalidFormat("Invalid base64 salt in manifest.xml".to_string())
                })?;
            }
        }
        "start-key-generation" => {
            if let Some(sk_name) = attr_str(e, "start-key-generation-name") {
                let lower = sk_name.to_ascii_lowercase();
                if lower.contains("sha256") || lower.contains("sha-256") {
                    info.start_key_hash = OdfStartKeyHash::Sha256;
                } else if lower.contains("sha1") || lower.contains("sha-1") {
                    info.start_key_hash = OdfStartKeyHash::Sha1;
                } else if lower == "none" || lower == "raw" {
                    info.start_key_hash = OdfStartKeyHash::None;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Derive the symmetric encryption key according to `OdfEncryptionInfo`.
pub fn derive_odf_key(password: &str, info: &OdfEncryptionInfo) -> Vec<u8> {
    let start_key: Vec<u8> = match info.start_key_hash {
        OdfStartKeyHash::None => password.as_bytes().to_vec(),
        OdfStartKeyHash::Sha1 => sha1(password.as_bytes()).to_vec(),
        OdfStartKeyHash::Sha256 => sha256(password.as_bytes()).to_vec(),
    };
    let key_len = info.algorithm.key_size();
    match info.kdf_hash {
        OdfKdfHash::Sha1 => pbkdf2_hmac_sha1(&start_key, &info.salt, info.iteration_count, key_len),
        OdfKdfHash::Sha256 => {
            pbkdf2_hmac_sha256(&start_key, &info.salt, info.iteration_count, key_len)
        }
    }
}

/// Compute the ODF 1.2 entry checksum (`sha256-1k`, `sha1-1k`, `sha256`, or `sha1`).
pub fn compute_entry_checksum(data: &[u8], checksum_type: &str) -> Option<Vec<u8>> {
    let lower = checksum_type.to_ascii_lowercase();
    if lower.contains("sha256-1k") || lower.contains("sha-256-1k") {
        Some(sha256(&data[..data.len().min(1024)]).to_vec())
    } else if lower.contains("sha1-1k") || lower.contains("sha-1-1k") {
        Some(sha1(&data[..data.len().min(1024)]).to_vec())
    } else if lower.contains("sha256") || lower.contains("sha-256") {
        Some(sha256(data).to_vec())
    } else if lower.contains("sha1") || lower.contains("sha-1") {
        Some(sha1(data).to_vec())
    } else {
        None
    }
}

/// Encrypt a single HWPX / ODF archive entry according to `info`.
pub fn encrypt_hwpx_entry(
    plaintext: &[u8],
    password: &str,
    info: &OdfEncryptionInfo,
) -> Result<Vec<u8>> {
    let iv = extract_iv16(&info.iv)?;
    let key = derive_odf_key(password, info);
    let pre_encrypt = if info.compressed {
        raw_deflate(plaintext)?
    } else {
        plaintext.to_vec()
    };
    encrypt_with_algorithm(&pre_encrypt, &key, &iv, info.algorithm)
}

/// Encrypt an HWPX / ODF entry and populate `info.unencrypted_size` and `info.checksum`.
pub fn encrypt_hwpx_entry_with_info(
    plaintext: &[u8],
    password: &str,
    info: &mut OdfEncryptionInfo,
) -> Result<Vec<u8>> {
    let iv = extract_iv16(&info.iv)?;
    let key = derive_odf_key(password, info);
    let pre_encrypt = if info.compressed {
        raw_deflate(plaintext)?
    } else {
        plaintext.to_vec()
    };
    info.unencrypted_size = Some(plaintext.len() as u64);
    if let Some(ctype) = info.checksum_type.as_deref() {
        info.checksum = compute_entry_checksum(&pre_encrypt, ctype);
    }
    encrypt_with_algorithm(&pre_encrypt, &key, &iv, info.algorithm)
}

/// Decrypt a single HWPX / ODF archive entry using `password` and `OdfEncryptionInfo`,
/// bounded to the default `MAX_INFLATED_BYTES` (64 MiB) safety ceiling.
///
/// Supports both standard OASIS ODF 1.2 (PKCS#7 padding + pre-inflate checksum) and
/// real-world Hancom Office HWPX encryption (0x00 block-boundary padding on raw-deflate
/// streams + post-inflate `sha256-1k` checksum).
pub fn decrypt_hwpx_entry(
    encrypted: &[u8],
    password: &str,
    info: &OdfEncryptionInfo,
) -> Result<Vec<u8>> {
    decrypt_hwpx_entry_bounded(encrypted, password, info, MAX_INFLATED_BYTES)
}

/// Decrypt and (if compressed) inflate a single HWPX / ODF archive entry with an explicit
/// fail-closed `max_bytes` plaintext ceiling and default PBKDF2 iteration ceiling.
pub fn decrypt_hwpx_entry_bounded(
    encrypted: &[u8],
    password: &str,
    info: &OdfEncryptionInfo,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    decrypt_hwpx_entry_with_limits(
        encrypted,
        password,
        info,
        max_bytes,
        DEFAULT_MAX_PBKDF2_ITERATIONS,
    )
}

/// Decrypt and (if compressed) inflate a single HWPX / ODF archive entry with explicit
/// fail-closed plaintext size (`max_bytes`) and PBKDF2 iteration (`max_iterations`) ceilings.
pub fn decrypt_hwpx_entry_with_limits(
    encrypted: &[u8],
    password: &str,
    info: &OdfEncryptionInfo,
    max_bytes: u64,
    max_iterations: u32,
) -> Result<Vec<u8>> {
    if info.iteration_count > max_iterations {
        return Err(Hwp2xError::LimitExceeded(format!(
            "HWPX PBKDF2 iteration-count ({}) exceeds maximum allowed limit ({max_iterations})",
            info.iteration_count
        )));
    }
    let iv = extract_iv16(&info.iv)?;
    let key = derive_odf_key(password, info);

    // 1. Standard PKCS#7 AES-CBC path
    let pkcs7_err = match decrypt_with_algorithm(encrypted, &key, &iv, info.algorithm) {
        Ok(decrypted) => match finalize_decrypted_entry(decrypted, info, max_bytes) {
            Ok(plain) => return Ok(plain),
            Err(err) if err.is_limit_exceeded() => return Err(err),
            Err(err) => err,
        },
        Err(err) => err,
    };

    // 2. Hancom Office zero-padded raw-deflate fallback for compressed entries
    if info.compressed {
        let raw_decrypted = decrypt_with_algorithm_raw(encrypted, &key, &iv, info.algorithm)?;
        return finalize_decrypted_entry(raw_decrypted, info, max_bytes);
    }

    Err(pkcs7_err)
}

fn finalize_decrypted_entry(
    decrypted: Vec<u8>,
    info: &OdfEncryptionInfo,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let pre_checksum_match = checksum_matches(&decrypted, info);

    if info.compressed {
        match raw_inflate_bounded(&decrypted, max_bytes) {
            Ok(inflated) => {
                if !pre_checksum_match && !checksum_matches(&inflated, info) {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "HWPX entry '{}' checksum mismatch (wrong password or corrupted ciphertext)",
                        info.full_path
                    )));
                }
                Ok(inflated)
            }
            Err(err) if err.is_limit_exceeded() => Err(err),
            Err(err) => {
                // If an entry carried `size` but was stored uncompressed before encryption,
                // accept the decrypted bytes when their exact length and checksum match.
                if info.unencrypted_size == Some(decrypted.len() as u64) && pre_checksum_match {
                    if (decrypted.len() as u64) > max_bytes {
                        return Err(Hwp2xError::LimitExceeded(format!(
                            "Decrypted HWPX entry '{}' exceeds safety limit of {max_bytes} bytes",
                            info.full_path
                        )));
                    }
                    Ok(decrypted)
                } else {
                    Err(err)
                }
            }
        }
    } else {
        if (decrypted.len() as u64) > max_bytes {
            return Err(Hwp2xError::LimitExceeded(format!(
                "Decrypted HWPX entry '{}' exceeds safety limit of {max_bytes} bytes",
                info.full_path
            )));
        }
        if !pre_checksum_match {
            return Err(Hwp2xError::InvalidFormat(format!(
                "HWPX entry '{}' checksum mismatch (wrong password or corrupted ciphertext)",
                info.full_path
            )));
        }
        Ok(decrypted)
    }
}

fn checksum_matches(data: &[u8], info: &OdfEncryptionInfo) -> bool {
    match (info.checksum.as_deref(), info.checksum_type.as_deref()) {
        (Some(expected), Some(ctype)) => match compute_entry_checksum(data, ctype) {
            Some(actual) => actual == expected,
            None => true,
        },
        _ => true,
    }
}

/// Serialize a list of `OdfEncryptionInfo` entries into a valid ODF 1.2 / HWPX `META-INF/manifest.xml`.
pub fn build_manifest_encryption_xml(entries: &[OdfEncryptionInfo]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <odf:manifest xmlns:odf=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\">\n",
    );
    for info in entries {
        let size_attr = info
            .unencrypted_size
            .map(|s| format!(" odf:size=\"{s}\""))
            .unwrap_or_default();
        xml.push_str(&format!(
            "  <odf:file-entry odf:full-path=\"{}\" odf:media-type=\"{}\"{}>\n",
            escape_xml_attr(&info.full_path),
            escape_xml_attr(&info.media_type),
            size_attr
        ));

        let ctype_attr = info
            .checksum_type
            .as_deref()
            .map(|t| format!(" odf:checksum-type=\"{}\"", escape_xml_attr(t)))
            .unwrap_or_default();
        let csum_attr = info
            .checksum
            .as_deref()
            .map(|c| format!(" odf:checksum=\"{}\"", b64.encode(c)))
            .unwrap_or_default();
        let comp_attr = if info.compressed {
            " odf:compressed=\"true\""
        } else {
            " odf:compressed=\"false\""
        };
        xml.push_str(&format!(
            "    <odf:encryption-data{ctype_attr}{csum_attr}{comp_attr}>\n"
        ));

        let alg_uri = if info.algorithm_uri.is_empty() {
            info.algorithm.uri()
        } else {
            &info.algorithm_uri
        };
        xml.push_str(&format!(
            "      <odf:algorithm odf:algorithm-name=\"{}\" odf:initialisation-vector=\"{}\"/>\n",
            escape_xml_attr(alg_uri),
            b64.encode(&info.iv)
        ));

        let sk_uri = match info.start_key_hash {
            OdfStartKeyHash::None => "none",
            OdfStartKeyHash::Sha1 => URI_SHA1,
            OdfStartKeyHash::Sha256 => URI_SHA256,
        };
        let sk_size = match info.start_key_hash {
            OdfStartKeyHash::None => 0,
            OdfStartKeyHash::Sha1 => 20,
            OdfStartKeyHash::Sha256 => 32,
        };
        xml.push_str(&format!(
            "      <odf:start-key-generation odf:start-key-generation-name=\"{sk_uri}\" odf:key-size=\"{sk_size}\"/>\n"
        ));

        let prf_attr = match info.kdf_hash {
            OdfKdfHash::Sha1 => " odf:prf=\"http://www.w3.org/2000/09/xmldsig#hmac-sha1\"",
            OdfKdfHash::Sha256 => " odf:prf=\"http://www.w3.org/2001/04/xmldsig-more#hmac-sha256\"",
        };
        xml.push_str(&format!(
            "      <odf:key-derivation odf:key-derivation-name=\"PBKDF2\"{prf_attr} odf:iteration-count=\"{}\" odf:salt=\"{}\" odf:key-size=\"{}\"/>\n",
            info.iteration_count,
            b64.encode(&info.salt),
            info.algorithm.key_size()
        ));

        xml.push_str("    </odf:encryption-data>\n");
        xml.push_str("  </odf:file-entry>\n");
    }
    xml.push_str("</odf:manifest>\n");
    xml
}

fn encrypt_with_algorithm(
    data: &[u8],
    key: &[u8],
    iv: &[u8; 16],
    alg: OdfCipherAlgorithm,
) -> Result<Vec<u8>> {
    match alg {
        OdfCipherAlgorithm::Aes128Cbc => {
            let k: [u8; 16] = key.try_into().map_err(|_| {
                Hwp2xError::InvalidFormat(format!(
                    "Expected 16-byte AES-128 key, got {}",
                    key.len()
                ))
            })?;
            encrypt_aes128_cbc_pkcs7(data, &k, iv)
        }
        OdfCipherAlgorithm::Aes256Cbc => {
            let k: [u8; 32] = key.try_into().map_err(|_| {
                Hwp2xError::InvalidFormat(format!(
                    "Expected 32-byte AES-256 key, got {}",
                    key.len()
                ))
            })?;
            encrypt_aes256_cbc_pkcs7(data, &k, iv)
        }
    }
}

fn decrypt_with_algorithm(
    data: &[u8],
    key: &[u8],
    iv: &[u8; 16],
    alg: OdfCipherAlgorithm,
) -> Result<Vec<u8>> {
    match alg {
        OdfCipherAlgorithm::Aes128Cbc => {
            let k: [u8; 16] = key.try_into().map_err(|_| {
                Hwp2xError::InvalidFormat(format!(
                    "Expected 16-byte AES-128 key, got {}",
                    key.len()
                ))
            })?;
            decrypt_aes128_cbc_pkcs7(data, &k, iv)
        }
        OdfCipherAlgorithm::Aes256Cbc => {
            let k: [u8; 32] = key.try_into().map_err(|_| {
                Hwp2xError::InvalidFormat(format!(
                    "Expected 32-byte AES-256 key, got {}",
                    key.len()
                ))
            })?;
            decrypt_aes256_cbc_pkcs7(data, &k, iv)
        }
    }
}

fn decrypt_with_algorithm_raw(
    data: &[u8],
    key: &[u8],
    iv: &[u8; 16],
    alg: OdfCipherAlgorithm,
) -> Result<Vec<u8>> {
    match alg {
        OdfCipherAlgorithm::Aes128Cbc => {
            let k: [u8; 16] = key.try_into().map_err(|_| {
                Hwp2xError::InvalidFormat(format!(
                    "Expected 16-byte AES-128 key, got {}",
                    key.len()
                ))
            })?;
            decrypt_aes128_cbc_raw(data, &k, iv)
        }
        OdfCipherAlgorithm::Aes256Cbc => {
            let k: [u8; 32] = key.try_into().map_err(|_| {
                Hwp2xError::InvalidFormat(format!(
                    "Expected 32-byte AES-256 key, got {}",
                    key.len()
                ))
            })?;
            decrypt_aes256_cbc_raw(data, &k, iv)
        }
    }
}

fn extract_iv16(iv: &[u8]) -> Result<[u8; 16]> {
    iv.try_into().map_err(|_| {
        Hwp2xError::InvalidFormat(format!(
            "Invalid ODF AES-CBC IV length: {} bytes (expected 16)",
            iv.len()
        ))
    })
}

fn decode_b64(raw: &str) -> Option<Vec<u8>> {
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact)
        .ok()
}

fn raw_deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

fn raw_inflate_bounded(data: &[u8], max_bytes: u64) -> Result<Vec<u8>> {
    let dec = DeflateDecoder::new(data);
    let mut limited = dec.take(max_bytes.saturating_add(1));
    let mut out = Vec::new();
    let res = limited.read_to_end(&mut out);
    if (out.len() as u64) > max_bytes {
        return Err(Hwp2xError::LimitExceeded(format!(
            "Inflated HWPX entry exceeds safety limit of {max_bytes} bytes"
        )));
    }
    res.map_err(|e| Hwp2xError::InvalidFormat(format!("Failed to inflate HWPX entry: {e}")))?;
    Ok(out)
}

fn escape_xml_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_xml_parse_and_roundtrip_aes128_sha1() {
        let mut info = OdfEncryptionInfo::aes128_pbkdf2_sha1(
            "Contents/section0.xml",
            b"0123456789abcdef".to_vec(),
            *b"fedcba9876543210",
            128,
        );
        let plaintext =
            b"<hs:sec><hp:p><hp:run><hp:t>Encrypted HWPX</hp:t></hp:run></hp:p></hs:sec>";
        let ciphertext =
            encrypt_hwpx_entry_with_info(plaintext, "my-secret-pw", &mut info).unwrap();

        let manifest = build_manifest_encryption_xml(&[info.clone()]);
        assert!(is_manifest_encrypted(&manifest));

        let parsed = parse_manifest_encryption(&manifest).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].full_path, "Contents/section0.xml");
        assert_eq!(parsed[0].algorithm, OdfCipherAlgorithm::Aes128Cbc);
        assert_eq!(parsed[0].kdf_hash, OdfKdfHash::Sha1);
        assert_eq!(parsed[0].start_key_hash, OdfStartKeyHash::Sha1);
        assert_eq!(parsed[0].iteration_count, 128);
        assert_eq!(parsed[0].salt, info.salt);
        assert_eq!(parsed[0].iv, info.iv);

        let decrypted = decrypt_hwpx_entry(&ciphertext, "my-secret-pw", &parsed[0]).unwrap();
        assert_eq!(decrypted, plaintext);

        // Wrong password must fail cleanly
        assert!(decrypt_hwpx_entry(&ciphertext, "wrong-password", &parsed[0]).is_err());
    }

    #[test]
    fn manifest_xml_aes256_sha256_compressed_roundtrip() {
        let mut info = OdfEncryptionInfo::aes256_pbkdf2_sha256(
            "Contents/header.xml",
            b"salt-bytes-256!!".to_vec(),
            *b"iv-vector-16byte",
            64,
        );
        let plaintext = "한글 HWPX 암호화 헤더 XML 데이터 반복 테스트 반복 테스트".repeat(8);
        let ciphertext =
            encrypt_hwpx_entry_with_info(plaintext.as_bytes(), "123456", &mut info).unwrap();

        let manifest = build_manifest_encryption_xml(&[info]);
        let map = parse_manifest_encryption_map(&manifest).unwrap();
        let entry = map.get("Contents/header.xml").unwrap();
        assert_eq!(entry.algorithm, OdfCipherAlgorithm::Aes256Cbc);
        assert_eq!(entry.kdf_hash, OdfKdfHash::Sha256);
        assert_eq!(entry.start_key_hash, OdfStartKeyHash::Sha256);
        assert!(entry.compressed);

        let decrypted = decrypt_hwpx_entry(&ciphertext, "123456", entry).unwrap();
        assert_eq!(decrypted, plaintext.as_bytes());
        assert!(decrypt_hwpx_entry(&ciphertext, "654321", entry).is_err());
    }

    #[test]
    fn parse_standard_oasis_manifest_prefix() {
        let b64 = base64::engine::general_purpose::STANDARD;
        let iv_b64 = b64.encode(b"1111222233334444");
        let salt_b64 = b64.encode(b"aaaabbbbccccdddd");
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0">
  <manifest:file-entry manifest:full-path="Contents/section0.xml" manifest:media-type="application/xml" manifest:size="42">
    <manifest:encryption-data manifest:checksum-type="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0#sha256-1k">
      <manifest:algorithm manifest:algorithm-name="http://www.w3.org/2001/04/xmlenc#aes128-cbc" manifest:initialisation-vector="{iv_b64}"/>
      <manifest:start-key-generation manifest:start-key-generation-name="http://www.w3.org/2000/09/xmldsig#sha256" manifest:key-size="32"/>
      <manifest:key-derivation manifest:key-derivation-name="PBKDF2" manifest:iteration-count="1024" manifest:salt="{salt_b64}" manifest:key-size="16"/>
    </manifest:encryption-data>
  </manifest:file-entry>
</manifest:manifest>"#
        );
        let parsed = parse_manifest_encryption(&xml).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].algorithm, OdfCipherAlgorithm::Aes128Cbc);
        assert_eq!(parsed[0].start_key_hash, OdfStartKeyHash::Sha256);
        assert_eq!(parsed[0].kdf_hash, OdfKdfHash::Sha1);
        assert!(parsed[0].compressed);

        let sample = b"<sec>Hello ODF 1.2 manifest encryption</sec>";
        let ct = encrypt_hwpx_entry(sample, "pass123", &parsed[0]).unwrap();
        let pt = decrypt_hwpx_entry(&ct, "pass123", &parsed[0]).unwrap();
        assert_eq!(pt, sample);
    }

    #[test]
    fn hancom_zero_padded_post_inflate_checksum_decrypt() {
        use aes::Aes256;
        use aes::cipher::{BlockCipherEncrypt, KeyInit};

        let plaintext =
            b"<hs:sec><hp:p><hp:run><hp:t>Hancom Zero-Padded HWPX</hp:t></hp:run></hp:p></hs:sec>";
        let iv = *b"HancomIV01234567";
        let mut info = OdfEncryptionInfo {
            full_path: "Contents/section0.xml".to_string(),
            unencrypted_size: Some(plaintext.len() as u64),
            algorithm: OdfCipherAlgorithm::Aes256Cbc,
            algorithm_uri: URI_AES256_CBC.to_string(),
            iv: iv.to_vec(),
            salt: b"HancomSalt123456".to_vec(),
            iteration_count: 64,
            key_size: 32,
            kdf_hash: OdfKdfHash::Sha1,
            start_key_hash: OdfStartKeyHash::Sha256,
            checksum_type: Some(URI_CHECKSUM_SHA256_1K.to_string()),
            // Hancom computes sha256-1k over the inflated (uncompressed) plaintext!
            checksum: compute_entry_checksum(plaintext, URI_CHECKSUM_SHA256_1K),
            compressed: true,
            ..OdfEncryptionInfo::default()
        };

        // Raw-deflate + 0x00 pad to 16-byte boundary (Hancom Office format)
        let mut deflated = raw_deflate(plaintext).unwrap();
        let rem = deflated.len() % 16;
        if rem != 0 {
            deflated.resize(deflated.len() + (16 - rem), 0u8);
        }

        let key = derive_odf_key("123456", &info);
        let cipher = Aes256::new_from_slice(&key).unwrap();
        let mut ciphertext = Vec::with_capacity(deflated.len());
        let mut prev = iv;
        for chunk in deflated.as_chunks::<16>().0 {
            let mut blk = *chunk;
            for (b, p) in blk.iter_mut().zip(prev.iter()) {
                *b ^= *p;
            }
            let mut block = aes::Block::from(blk);
            cipher.encrypt_block(&mut block);
            prev.copy_from_slice(&block);
            ciphertext.extend_from_slice(&block);
        }

        let decrypted = decrypt_hwpx_entry(&ciphertext, "123456", &info).unwrap();
        assert_eq!(decrypted, plaintext);

        // Wrong password must still fail cleanly
        assert!(decrypt_hwpx_entry(&ciphertext, "wrong-pw", &info).is_err());

        // Corrupted post-inflate checksum must fail cleanly
        info.checksum = Some(vec![0xAA; 32]);
        assert!(decrypt_hwpx_entry(&ciphertext, "123456", &info).is_err());
    }
}
