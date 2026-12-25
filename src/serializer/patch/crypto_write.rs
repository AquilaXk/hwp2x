//! Clean-Room Password-Encrypted HWPX (OASIS ODF 1.2 + Hancom AES-CBC) & HWP 5.0
//! (`EncryptVersion = 4`, UTF-16LE PBKDF2 + AES-128/256-CBC) Writers.
//!
//! 100% deterministic when seeded and WASM-safe (zero `SystemTime::now()` calls).

use crate::error::{Hwp2xError, Result};
use crate::model::{Document, DocumentLossless, FileHeader};
use crate::parser::hwp5::crypto::{EncryptV4Hash, EncryptV4Params, sha256};
use crate::parser::hwpx::crypto::{
    OdfCipherAlgorithm, OdfEncryptionInfo, OdfKdfHash, OdfStartKeyHash, URI_AES128_CBC,
    URI_AES256_CBC, URI_CHECKSUM_SHA1_1K, URI_CHECKSUM_SHA256_1K, build_manifest_encryption_xml,
    encrypt_hwpx_entry_with_info,
};
use crate::serializer::cfb_writer::CleanCfbWriter;
use crate::serializer::hwp5::{
    Hwp5SerializeOptions, serialize_hwp5_lossless, serialize_hwp5_with_options,
};
use crate::serializer::hwpx::{
    HwpxSerializeOptions, serialize_hwpx_lossless, serialize_hwpx_with_options,
};
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

/// Symmetric AES-CBC cipher strength for password-encrypted HWPX / HWP 5.0 writers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CipherAlgorithm {
    Aes128Cbc,
    #[default]
    Aes256Cbc,
}

/// PBKDF2 hash family for password-encrypted HWPX / HWP 5.0 writers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum KdfHash {
    Sha1,
    #[default]
    Sha256,
}

/// Unified options controlling password-encrypted HWPX and HWP 5.0 writers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptOptions {
    pub cipher: CipherAlgorithm,
    pub kdf_hash: KdfHash,
    /// PBKDF2 iteration count (default `4096`; callers may raise to `100_000` or lower in tests).
    pub iterations: u32,
    /// Compress stream/entry payloads before encryption (default `true`).
    pub compress: bool,
    /// Optional deterministic 32-byte seed for deriving per-entry salts & IVs (WASM-safe & reproducible).
    pub deterministic_seed: Option<[u8; 32]>,
    /// Optional explicit 16-byte salt override (primarily for deterministic test vectors).
    pub salt_override: Option<[u8; 16]>,
    /// Optional explicit 16-byte IV override (primarily for deterministic test vectors).
    pub iv_override: Option<[u8; 16]>,
    /// Omit or blank preview text streams (`Preview/PrvText.txt`, `/PrvText`) so plaintext does not leak.
    pub omit_preview: bool,
}

impl Default for EncryptOptions {
    fn default() -> Self {
        Self {
            cipher: CipherAlgorithm::Aes256Cbc,
            kdf_hash: KdfHash::Sha256,
            iterations: 4096,
            compress: true,
            deterministic_seed: None,
            salt_override: None,
            iv_override: None,
            omit_preview: true,
        }
    }
}

impl EncryptOptions {
    /// Deterministic fast test profile (AES-256-CBC + PBKDF2-HMAC-SHA256, 128 iterations).
    pub fn deterministic_test(seed: [u8; 32]) -> Self {
        Self {
            cipher: CipherAlgorithm::Aes256Cbc,
            kdf_hash: KdfHash::Sha256,
            iterations: 128,
            compress: true,
            deterministic_seed: Some(seed),
            salt_override: None,
            iv_override: None,
            omit_preview: true,
        }
    }
}

/// Deterministic fixed DOS epoch (`1980-01-01 00:00:00`) for WASM-safe ZIP encryption.
fn fixed_zip_time() -> DateTime {
    DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap_or_default()
}

/// Derive a deterministic 16-byte salt and 16-byte IV for a given label/entry.
///
/// Uses `salt_override`/`iv_override` when set, else derives via SHA-256 from
/// `(deterministic_seed || fallback_material || label)` with zero OS clock calls.
fn derive_salt_and_iv(
    opts: &EncryptOptions,
    fallback_material: &[u8],
    label: &str,
) -> ([u8; 16], [u8; 16]) {
    let base_seed: [u8; 32] = opts.deterministic_seed.unwrap_or_else(|| {
        let mut buf = Vec::with_capacity(fallback_material.len() + 16);
        buf.extend_from_slice(b"hwp2x-crypto-v1:");
        buf.extend_from_slice(fallback_material);
        sha256(&buf)
    });

    let salt = opts.salt_override.unwrap_or_else(|| {
        let mut inp = Vec::with_capacity(32 + 5 + label.len());
        inp.extend_from_slice(&base_seed);
        inp.extend_from_slice(b":salt");
        inp.extend_from_slice(label.as_bytes());
        let h = sha256(&inp);
        let mut out = [0u8; 16];
        out.copy_from_slice(&h[..16]);
        out
    });

    let iv = opts.iv_override.unwrap_or_else(|| {
        let mut inp = Vec::with_capacity(32 + 3 + label.len());
        inp.extend_from_slice(&base_seed);
        inp.extend_from_slice(b":iv");
        inp.extend_from_slice(label.as_bytes());
        let h = sha256(&inp);
        let mut out = [0u8; 16];
        out.copy_from_slice(&h[..16]);
        out
    });

    (salt, iv)
}

// ============================================================================
// Password-Encrypted HWPX Writer (OASIS ODF 1.2 + Hancom AES-128/256-CBC)
// ============================================================================

/// Serialize a `Document` into a password-encrypted OASIS ODF 1.2 / Hancom HWPX ZIP package
/// with `META-INF/manifest.xml` (`PBKDF2` HMAC-SHA1/SHA256, `sha256-1k`/`sha1-1k` checksum).
///
/// Round-trips cleanly through `crate::parser::hwpx::parse_hwpx_with_password`.
pub fn serialize_hwpx_encrypted(
    doc: &Document,
    password: &str,
    opts: &EncryptOptions,
) -> Result<Vec<u8>> {
    if password.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Encryption password must not be empty".to_string(),
        ));
    }
    let plain_opts = HwpxSerializeOptions {
        emit_manifest: false,
        emit_settings: true,
        emit_preview: !opts.omit_preview,
        preserve_unknown: true,
    };
    let plain_zip = serialize_hwpx_with_options(doc, &plain_opts)?;
    encrypt_hwpx_package_bytes(&plain_zip, password, opts)
}

/// Serialize a complete `DocumentLossless` into a password-encrypted HWPX ZIP package.
pub fn serialize_hwpx_lossless_encrypted(
    lossless: &DocumentLossless,
    password: &str,
    opts: &EncryptOptions,
) -> Result<Vec<u8>> {
    if password.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Encryption password must not be empty".to_string(),
        ));
    }
    let plain_opts = HwpxSerializeOptions {
        emit_manifest: false,
        emit_settings: true,
        emit_preview: !opts.omit_preview,
        preserve_unknown: true,
    };
    let plain_zip = serialize_hwpx_lossless(lossless, &plain_opts)?;
    encrypt_hwpx_package_bytes(&plain_zip, password, opts)
}

fn encrypt_hwpx_package_bytes(
    plain_zip: &[u8],
    password: &str,
    opts: &EncryptOptions,
) -> Result<Vec<u8>> {
    let mut src = ZipArchive::new(Cursor::new(plain_zip))?;
    let mut dst = ZipWriter::new(Cursor::new(Vec::new()));

    let stored = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(fixed_zip_time());
    let deflated = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(fixed_zip_time());

    let doc_digest = sha256(plain_zip);
    let mut enc_infos: Vec<OdfEncryptionInfo> = Vec::new();

    // 1. mimetype MUST be entry 0, Stored uncompressed, unencrypted.
    dst.start_file("mimetype", stored)?;
    dst.write_all(b"application/hwp+zip")?;

    // 2. Process all other entries from plain_zip.
    for i in 0..src.len() {
        let mut entry = src.by_index(i)?;
        let name = entry.name().to_string();
        if name == "mimetype" || name == "META-INF/manifest.xml" {
            continue;
        }
        if opts.omit_preview && name.starts_with("Preview/") {
            continue;
        }

        let mut payload = Vec::new();
        entry.read_to_end(&mut payload)?;

        // Keep container bootstrap entries unencrypted per ODF 1.2 / KS X 6101.
        let keep_plain = matches!(
            name.as_str(),
            "version.xml" | "META-INF/container.xml" | "META-INF/container.rdf"
        );
        if keep_plain {
            dst.start_file(&name, deflated)?;
            dst.write_all(&payload)?;
            continue;
        }

        let (salt, iv) = derive_salt_and_iv(opts, &doc_digest, &name);
        let (alg, alg_uri, key_size) = match opts.cipher {
            CipherAlgorithm::Aes128Cbc => (OdfCipherAlgorithm::Aes128Cbc, URI_AES128_CBC, 16usize),
            CipherAlgorithm::Aes256Cbc => (OdfCipherAlgorithm::Aes256Cbc, URI_AES256_CBC, 32usize),
        };
        let (kdf_hash, start_key_hash, checksum_type) = match opts.kdf_hash {
            KdfHash::Sha1 => (
                OdfKdfHash::Sha1,
                OdfStartKeyHash::Sha1,
                URI_CHECKSUM_SHA1_1K.to_string(),
            ),
            KdfHash::Sha256 => (
                OdfKdfHash::Sha256,
                OdfStartKeyHash::Sha256,
                URI_CHECKSUM_SHA256_1K.to_string(),
            ),
        };

        let mut info = OdfEncryptionInfo {
            full_path: name.clone(),
            media_type: guess_hwpx_media_type(&name).to_string(),
            unencrypted_size: Some(payload.len() as u64),
            algorithm: alg,
            algorithm_uri: alg_uri.to_string(),
            iv: iv.to_vec(),
            salt: salt.to_vec(),
            iteration_count: opts.iterations.max(1),
            key_size,
            kdf_hash,
            start_key_hash,
            checksum_type: Some(checksum_type),
            checksum: None,
            compressed: opts.compress,
        };

        let ciphertext = encrypt_hwpx_entry_with_info(&payload, password, &mut info)?;
        // Store encrypted ciphertext uncompressed in ZIP per ODF 1.2 Part 3 §3.4.
        dst.start_file(&name, stored)?;
        dst.write_all(&ciphertext)?;
        enc_infos.push(info);
    }

    // 3. Emit META-INF/manifest.xml declaring all encrypted entries.
    let manifest_xml = build_manifest_encryption_xml(&enc_infos);
    dst.start_file("META-INF/manifest.xml", deflated)?;
    dst.write_all(manifest_xml.as_bytes())?;

    let cursor = dst.finish()?;
    Ok(cursor.into_inner())
}

fn guess_hwpx_media_type(path: &str) -> &'static str {
    if path.ends_with(".hpf") {
        return "application/hwpml-package+xml";
    }
    let ext = path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "xml" => "application/xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
}

// ============================================================================
// Password-Encrypted HWP 5.0 Writer (EncryptVersion = 4, PBKDF2 + AES-CBC)
// ============================================================================

/// Serialize a `Document` into a password-encrypted HWP 5.0 `EncryptVersion = 4` CFB container
/// (UTF-16LE PBKDF2-HMAC-SHA256/SHA1 + AES-128/256-CBC).
///
/// Round-trips cleanly through `crate::parser::hwp5::parse_hwp5_with_password`.
pub fn serialize_hwp5_encrypted(
    doc: &Document,
    password: &str,
    opts: &EncryptOptions,
) -> Result<Vec<u8>> {
    if password.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Encryption password must not be empty".to_string(),
        ));
    }
    let plain_opts = Hwp5SerializeOptions {
        compress: opts.compress,
        distribution: false,
        emit_summary_info: true,
        emit_preview_text: !opts.omit_preview,
        emit_contract_streams: true,
        use_seals: false,
        version_override: None,
    };
    let plain_cfb = serialize_hwp5_with_options(doc, &plain_opts)?;
    encrypt_hwp5_cfb_bytes(&plain_cfb, password, opts)
}

/// Serialize a complete `DocumentLossless` into a password-encrypted HWP 5.0 `EncryptVersion = 4`
/// CFB container.
pub fn serialize_hwp5_lossless_encrypted(
    lossless: &DocumentLossless,
    password: &str,
    opts: &EncryptOptions,
) -> Result<Vec<u8>> {
    if password.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Encryption password must not be empty".to_string(),
        ));
    }
    let plain_opts = Hwp5SerializeOptions {
        compress: opts.compress,
        distribution: false,
        emit_summary_info: true,
        emit_preview_text: !opts.omit_preview,
        emit_contract_streams: true,
        use_seals: false,
        version_override: None,
    };
    let plain_cfb = serialize_hwp5_lossless(lossless, &plain_opts)?;
    encrypt_hwp5_cfb_bytes(&plain_cfb, password, opts)
}

fn encrypt_hwp5_cfb_bytes(
    plain_cfb: &[u8],
    password: &str,
    opts: &EncryptOptions,
) -> Result<Vec<u8>> {
    let mut src = cfb::CompoundFile::open(Cursor::new(plain_cfb))
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Failed to open plain HWP5 CFB: {e}")))?;

    let doc_digest = sha256(plain_cfb);
    let (salt, iv) = derive_salt_and_iv(opts, &doc_digest, "hwp5-encrypt-v4");
    let key_bits = match opts.cipher {
        CipherAlgorithm::Aes128Cbc => 128u32,
        CipherAlgorithm::Aes256Cbc => 256u32,
    };
    let hash = match opts.kdf_hash {
        KdfHash::Sha1 => EncryptV4Hash::Sha1,
        KdfHash::Sha256 => EncryptV4Hash::Sha256,
    };
    let (params, cipher) =
        EncryptV4Params::create(password, salt, iv, opts.iterations.max(1), key_bits, hash)?;
    let params_bytes = params.to_bytes();

    let mut dst = CleanCfbWriter::new();
    dst.set_root_clsid(src.root_entry().clsid().to_bytes_le());

    // Collect entries from source CFB
    let entries: Vec<(String, bool)> = src
        .walk()
        .filter(|e| !e.is_root())
        .map(|e| {
            let p = e.path().to_string_lossy().to_string();
            let norm = format!("/{}", p.trim_start_matches('/'));
            (norm, e.is_storage())
        })
        .collect();

    for (path, is_storage) in &entries {
        if *is_storage {
            dst.create_storage(path);
        }
    }

    for (path, is_storage) in &entries {
        if *is_storage {
            continue;
        }
        let mut stream = src
            .open_stream(path)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("Open stream '{path}' failed: {e}")))?;
        let mut data = Vec::new();
        stream
            .read_to_end(&mut data)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("Read stream '{path}' failed: {e}")))?;

        if path == "/FileHeader" {
            if data.len() < 256 {
                data.resize(256, 0);
            }
            let mut flags = u32::from_le_bytes([data[36], data[37], data[38], data[39]]);
            flags |= FileHeader::FLAG_ENCRYPTED;
            if opts.compress {
                flags |= FileHeader::FLAG_COMPRESSED;
            } else {
                flags &= !FileHeader::FLAG_COMPRESSED;
            }
            data[36..40].copy_from_slice(&flags.to_le_bytes());
            // EncryptVersion = 4 at FileHeader[44..48]
            data[44..48].copy_from_slice(&4u32.to_le_bytes());
            // Embed EncryptV4Params at FileHeader[48..] (76 bytes for SHA-256, 64 for SHA-1)
            if 48 + params_bytes.len() <= 256 {
                data[48..48 + params_bytes.len()].copy_from_slice(&params_bytes);
            }
            dst.write_stream("/FileHeader", data);
        } else if path == "/DocInfo"
            || path.starts_with("/BodyText/")
            || path.starts_with("/BinData/")
        {
            let encrypted = cipher.encrypt_stream(&data)?;
            dst.write_stream(path, encrypted);
        } else if path == "/PrvText" && opts.omit_preview {
            // Do not leak plaintext in PrvText for encrypted documents.
            dst.write_stream("/PrvText", Vec::new());
        } else {
            dst.write_stream(path, data);
        }
    }

    // Also emit /EncryptionInfo stream carrying canonical EncryptV4Params bytes
    dst.write_stream("/EncryptionInfo", params_bytes);

    dst.finish()
}
