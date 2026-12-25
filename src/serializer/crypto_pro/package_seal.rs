//! Tamper-Evident HWPX & HWP5 Package Seal Manifest and AEAD Authenticated Envelopes.
//!
//! Combines:
//! - Container inspection for both **HWPX** (ZIP/OCF) and **HWP5** (OLE2 CFB) packages
//! - Per-entry **SHA-256** and **SHA-512** digests (plus Exc-C14N XML digest for HWPX XML entries)
//! - Whole-container SHA-256 and SHA-512 integrity bindings (detecting any 1-bit container tamper)
//! - W3C **Exc-C14N 1.0** canonicalized XML-DSig-style `<dsig:Manifest>`
//! - Constant-time **HMAC-SHA256 / HMAC-SHA384 / HMAC-SHA512** seal verification
//! - **HKDF-SHA512** + **AES-256-GCM / ChaCha20-Poly1305** authenticated package envelopes
//!
//! 100% clean-room, WASM-safe, deterministic, zero `std::time`, zero `unsafe`.

use crate::error::{Hwp2xError, Result};
use crate::parser::hwp5::OLE2_MAGIC;
use crate::parser::hwp5::lenient_cfb::LenientCfb;
use crate::serializer::crypto_pro::aead::{
    AEAD_NONCE_LEN, AEAD_TAG_LEN, AeadAlgorithm, aead_open, aead_seal,
};
use crate::serializer::crypto_pro::hashes::{
    ct_eq, hex_decode, hex_encode, hkdf_sha512, hmac_sha256_mac, hmac_sha384, hmac_sha512,
    sha256_digest, sha512,
};
use crate::serializer::crypto_pro::xml_c14n::{
    ExcC14nOptions, URI_EXC_C14N, canonicalize_xml_exc_c14n,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use zip::ZipArchive;

/// Binary wire magic for serialized [`SealedPackageEnvelope`] (`"H2SE"`).
pub const H2SE_MAGIC: [u8; 4] = *b"H2SE";

/// Current schema version for [`PackageSealManifest`].
pub const SEAL_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Current binary format version for [`SealedPackageEnvelope`].
pub const ENVELOPE_WIRE_VERSION: u8 = 1;

/// XML-DSig core namespace URI.
pub const NS_XMLDSIG: &str = "http://www.w3.org/2000/09/xmldsig#";

/// Clean-room HWP2X package-seal extension namespace URI.
pub const NS_HWP2X_SEAL: &str = "urn:hwp2x:package-seal:1.0";

const ZIP_LOCAL_MAGIC: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
const ZIP_EMPTY_MAGIC: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];

/// Container format detected for a sealed package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PackageKind {
    Hwpx,
    Hwp5,
}

impl PackageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hwpx => "hwpx",
            Self::Hwp5 => "hwp5",
        }
    }

    fn wire_id(self) -> u8 {
        match self {
            Self::Hwpx => 1,
            Self::Hwp5 => 2,
        }
    }

    fn from_wire_id(id: u8) -> Result<Self> {
        match id {
            1 => Ok(Self::Hwpx),
            2 => Ok(Self::Hwp5),
            _ => Err(Hwp2xError::InvalidFormat(format!(
                "Unknown sealed package kind wire id: {id}"
            ))),
        }
    }
}

/// HMAC algorithm used to authenticate a canonical package seal manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SealMacAlgorithm {
    HmacSha256,
    HmacSha384,
    #[default]
    HmacSha512,
}

impl SealMacAlgorithm {
    pub fn uri(self) -> &'static str {
        match self {
            Self::HmacSha256 => "http://www.w3.org/2001/04/xmldsig-more#hmac-sha256",
            Self::HmacSha384 => "http://www.w3.org/2001/04/xmldsig-more#hmac-sha384",
            Self::HmacSha512 => "http://www.w3.org/2001/04/xmldsig-more#hmac-sha512",
        }
    }

    fn compute_mac(self, key: &[u8], data: &[u8]) -> Vec<u8> {
        match self {
            Self::HmacSha256 => hmac_sha256_mac(key, data).to_vec(),
            Self::HmacSha384 => hmac_sha384(key, data).to_vec(),
            Self::HmacSha512 => hmac_sha512(key, data).to_vec(),
        }
    }
}

/// Options controlling [`seal_package_hmac`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageSealOptions {
    pub mac_algorithm: SealMacAlgorithm,
    pub signer_id: Option<String>,
    /// Compute an additional Exc-C14N SHA-256 digest for well-formed XML entries in HWPX archives.
    pub canonicalize_xml_entries: bool,
}

impl Default for PackageSealOptions {
    fn default() -> Self {
        Self {
            mac_algorithm: SealMacAlgorithm::HmacSha512,
            signer_id: None,
            canonicalize_xml_entries: true,
        }
    }
}

/// Per-entry digest record stored inside [`PackageSealManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedEntryDigest {
    /// Entry path inside the HWPX ZIP archive or HWP5 OLE2 CFB container.
    pub path: String,
    /// Uncompressed entry byte length.
    pub byte_len: u64,
    /// Lowercase hex SHA-256 digest of the entry bytes.
    pub sha256_hex: String,
    /// Lowercase hex SHA-512 digest of the entry bytes.
    pub sha512_hex: String,
    /// Optional lowercase hex SHA-256 digest of the Exc-C14N canonical form (for HWPX XML entries).
    pub canonical_xml_sha256_hex: Option<String>,
}

/// Tamper-evident HMAC-authenticated package seal manifest for HWPX or HWP5 packages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageSealManifest {
    pub schema_version: u32,
    pub package_kind: PackageKind,
    pub package_size: u64,
    pub package_sha256_hex: String,
    pub package_sha512_hex: String,
    pub mac_algorithm: SealMacAlgorithm,
    pub signer_id: Option<String>,
    pub entries: Vec<SealedEntryDigest>,
    /// W3C Exc-C14N 1.0 canonical XML manifest over which `mac_hex` is computed.
    pub canonical_manifest_xml: String,
    /// Lowercase hex HMAC tag computed over `canonical_manifest_xml.as_bytes()`.
    pub mac_hex: String,
}

/// Structured verification result produced by [`verify_package_seal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealVerificationReport {
    pub valid: bool,
    pub mac_valid: bool,
    pub manifest_c14n_valid: bool,
    pub package_digest_valid: bool,
    pub package_kind: PackageKind,
    pub verified_entries: usize,
    pub tampered_entries: Vec<String>,
    pub missing_entries: Vec<String>,
    pub unexpected_entries: Vec<String>,
    pub failure_reason: Option<String>,
}

/// Options controlling [`seal_envelope_aead`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeSealOptions {
    pub algorithm: AeadAlgorithm,
    /// Deterministic 32-byte HKDF-SHA512 salt supplied by caller (zero `std::time` / OS RNG).
    pub salt: [u8; 32],
    /// Unique 12-byte AEAD nonce.
    pub nonce: [u8; AEAD_NONCE_LEN],
    pub signer_id: Option<String>,
    pub canonicalize_xml_entries: bool,
}

impl EnvelopeSealOptions {
    /// Construct deterministic AEAD envelope options with explicit `algorithm`, `salt`, and `nonce`.
    pub fn new(algorithm: AeadAlgorithm, salt: [u8; 32], nonce: [u8; AEAD_NONCE_LEN]) -> Self {
        Self {
            algorithm,
            salt,
            nonce,
            signer_id: None,
            canonicalize_xml_entries: true,
        }
    }

    pub fn with_signer_id(mut self, signer_id: impl Into<String>) -> Self {
        self.signer_id = Some(signer_id.into());
        self
    }
}

/// AEAD-encrypted and Exc-C14N manifest-authenticated HWPX/HWP5 package envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedPackageEnvelope {
    pub version: u8,
    pub algorithm: AeadAlgorithm,
    pub package_kind: PackageKind,
    pub salt: [u8; 32],
    pub nonce: [u8; AEAD_NONCE_LEN],
    /// Canonical Exc-C14N XML manifest bound cryptographically as AEAD Associated Data (AAD).
    pub aad_manifest_xml: String,
    pub ciphertext: Vec<u8>,
    pub tag: [u8; AEAD_TAG_LEN],
}

impl SealedPackageEnvelope {
    /// Encode this sealed envelope into the deterministic binary `H2SE` wire format.
    pub fn encode_bytes(&self) -> Result<Vec<u8>> {
        let aad_bytes = self.aad_manifest_xml.as_bytes();
        let aad_len = u32::try_from(aad_bytes.len()).map_err(|_| {
            Hwp2xError::InvalidFormat("Sealed envelope AAD manifest exceeds u32::MAX".to_string())
        })?;
        let ct_len = u32::try_from(self.ciphertext.len()).map_err(|_| {
            Hwp2xError::InvalidFormat("Sealed envelope ciphertext exceeds u32::MAX".to_string())
        })?;

        let mut out = Vec::with_capacity(76 + aad_bytes.len() + self.ciphertext.len());
        out.extend_from_slice(&H2SE_MAGIC);
        out.push(self.version);
        out.push(self.algorithm.wire_id());
        out.push(self.package_kind.wire_id());
        out.push(0u8); // reserved flags
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&self.nonce);
        out.extend_from_slice(&self.tag);
        out.extend_from_slice(&aad_len.to_le_bytes());
        out.extend_from_slice(aad_bytes);
        out.extend_from_slice(&ct_len.to_le_bytes());
        out.extend_from_slice(&self.ciphertext);
        Ok(out)
    }

    /// Decode a sealed envelope from binary `H2SE` wire bytes.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 76 {
            return Err(Hwp2xError::InvalidFormat(format!(
                "H2SE envelope too short: {} bytes (minimum 76)",
                bytes.len()
            )));
        }
        if bytes[0..4] != H2SE_MAGIC {
            return Err(Hwp2xError::InvalidFormat(
                "Invalid H2SE sealed envelope magic header".to_string(),
            ));
        }
        let version = bytes[4];
        if version != ENVELOPE_WIRE_VERSION {
            return Err(Hwp2xError::Unsupported(format!(
                "Unsupported H2SE envelope version: {version}"
            )));
        }
        let algorithm = AeadAlgorithm::from_wire_id(bytes[5])?;
        let package_kind = PackageKind::from_wire_id(bytes[6])?;
        if bytes[7] != 0 {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Non-zero reserved H2SE header flags: 0x{:02x}",
                bytes[7]
            )));
        }

        let mut salt = [0u8; 32];
        salt.copy_from_slice(&bytes[8..40]);
        let mut nonce = [0u8; AEAD_NONCE_LEN];
        nonce.copy_from_slice(&bytes[40..52]);
        let mut tag = [0u8; AEAD_TAG_LEN];
        tag.copy_from_slice(&bytes[52..68]);

        let aad_len = u32::from_le_bytes([bytes[68], bytes[69], bytes[70], bytes[71]]) as usize;
        let aad_end = 72usize.checked_add(aad_len).ok_or_else(|| {
            Hwp2xError::InvalidFormat("H2SE envelope AAD length overflow".to_string())
        })?;
        let ct_len_end = aad_end.checked_add(4).ok_or_else(|| {
            Hwp2xError::InvalidFormat("H2SE envelope ciphertext length offset overflow".to_string())
        })?;
        if bytes.len() < ct_len_end {
            return Err(Hwp2xError::InvalidFormat(
                "Truncated H2SE sealed envelope AAD section".to_string(),
            ));
        }
        let aad_manifest_xml = std::str::from_utf8(&bytes[72..aad_end])
            .map_err(|e| {
                Hwp2xError::InvalidFormat(format!("Invalid UTF-8 H2SE AAD manifest: {e}"))
            })?
            .to_string();

        let ct_len = u32::from_le_bytes([
            bytes[aad_end],
            bytes[aad_end + 1],
            bytes[aad_end + 2],
            bytes[aad_end + 3],
        ]) as usize;
        let ct_end = ct_len_end.checked_add(ct_len).ok_or_else(|| {
            Hwp2xError::InvalidFormat("H2SE envelope ciphertext length overflow".to_string())
        })?;
        if bytes.len() != ct_end {
            return Err(Hwp2xError::InvalidFormat(format!(
                "H2SE envelope byte length mismatch: expected {ct_end}, got {}",
                bytes.len()
            )));
        }
        let ciphertext = bytes[ct_len_end..ct_end].to_vec();

        Ok(Self {
            version,
            algorithm,
            package_kind,
            salt,
            nonce,
            aad_manifest_xml,
            ciphertext,
            tag,
        })
    }
}

/// Detect whether `package_bytes` is an HWPX (ZIP) or HWP5 (OLE2 CFB) package.
pub fn detect_package_kind(package_bytes: &[u8]) -> Result<PackageKind> {
    if package_bytes.len() >= 4
        && (package_bytes[..4] == ZIP_LOCAL_MAGIC || package_bytes[..4] == ZIP_EMPTY_MAGIC)
    {
        Ok(PackageKind::Hwpx)
    } else if package_bytes.len() >= 8 && package_bytes[..8] == OLE2_MAGIC {
        Ok(PackageKind::Hwp5)
    } else {
        Err(Hwp2xError::InvalidFormat(
            "Unrecognized package container: expected HWPX (ZIP) or HWP5 (OLE2 CFB) magic"
                .to_string(),
        ))
    }
}

/// Compute per-entry SHA-256/SHA-512 digests, Exc-C14N XML manifest, and HMAC seal for an
/// HWPX or HWP5 package.
pub fn seal_package_hmac(
    package_bytes: &[u8],
    key: &[u8],
    opts: &PackageSealOptions,
) -> Result<PackageSealManifest> {
    if key.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Package seal HMAC key must not be empty".to_string(),
        ));
    }

    let kind = detect_package_kind(package_bytes)?;
    let entries_map = extract_package_entries(package_bytes, kind)?;
    let entries = compute_entry_digests(&entries_map, kind, opts.canonicalize_xml_entries);

    let package_sha256_hex = hex_encode(&sha256_digest(package_bytes));
    let package_sha512_hex = hex_encode(&sha512(package_bytes));
    let package_size = package_bytes.len() as u64;

    let canonical_manifest_xml = build_canonical_manifest_xml(
        SEAL_MANIFEST_SCHEMA_VERSION,
        kind,
        package_size,
        &package_sha256_hex,
        &package_sha512_hex,
        opts.mac_algorithm.uri(),
        opts.signer_id.as_deref(),
        &entries,
    )?;

    let mac_bytes = opts
        .mac_algorithm
        .compute_mac(key, canonical_manifest_xml.as_bytes());
    let mac_hex = hex_encode(&mac_bytes);

    Ok(PackageSealManifest {
        schema_version: SEAL_MANIFEST_SCHEMA_VERSION,
        package_kind: kind,
        package_size,
        package_sha256_hex,
        package_sha512_hex,
        mac_algorithm: opts.mac_algorithm,
        signer_id: opts.signer_id.clone(),
        entries,
        canonical_manifest_xml,
        mac_hex,
    })
}

/// Verify an HWPX or HWP5 package against its [`PackageSealManifest`] and HMAC `key`.
///
/// Uses constant-time tag comparison and checks:
/// 1. Exc-C14N idempotence and structural consistency of `manifest.canonical_manifest_xml`
/// 2. Constant-time HMAC verification over `manifest.canonical_manifest_xml`
/// 3. Whole-package SHA-256 and SHA-512 container digests (detecting any 1-bit flip anywhere)
/// 4. Per-entry SHA-256, SHA-512, and optional Exc-C14N XML digests (pinpointing tampered/missing/extra entries)
pub fn verify_package_seal(
    package_bytes: &[u8],
    manifest: &PackageSealManifest,
    key: &[u8],
) -> Result<SealVerificationReport> {
    // 1. Verify Exc-C14N stability and manifest field consistency.
    let recanon = canonicalize_xml_exc_c14n(&manifest.canonical_manifest_xml).ok();
    let rebuilt_from_fields = build_canonical_manifest_xml(
        manifest.schema_version,
        manifest.package_kind,
        manifest.package_size,
        &manifest.package_sha256_hex,
        &manifest.package_sha512_hex,
        manifest.mac_algorithm.uri(),
        manifest.signer_id.as_deref(),
        &manifest.entries,
    )
    .ok();

    let manifest_c14n_valid = recanon
        .as_deref()
        .is_some_and(|c| ct_eq(c.as_bytes(), manifest.canonical_manifest_xml.as_bytes()))
        && rebuilt_from_fields
            .as_deref()
            .is_some_and(|r| ct_eq(r.as_bytes(), manifest.canonical_manifest_xml.as_bytes()));

    // 2. Verify HMAC tag in constant time.
    let expected_mac = manifest
        .mac_algorithm
        .compute_mac(key, manifest.canonical_manifest_xml.as_bytes());
    let mac_valid = hex_decode(&manifest.mac_hex)
        .map(|provided| ct_eq(&expected_mac, &provided))
        .unwrap_or(false);

    // 3. Verify whole-package size and SHA-256 / SHA-512 digests in constant time.
    let actual_sha256 = sha256_digest(package_bytes);
    let actual_sha512 = sha512(package_bytes);
    let sha256_ok = hex_decode(&manifest.package_sha256_hex)
        .map(|exp| ct_eq(&actual_sha256, &exp))
        .unwrap_or(false);
    let sha512_ok = hex_decode(&manifest.package_sha512_hex)
        .map(|exp| ct_eq(&actual_sha512, &exp))
        .unwrap_or(false);
    let size_ok = (package_bytes.len() as u64) == manifest.package_size;
    let package_digest_valid = sha256_ok && sha512_ok && size_ok;

    // 4. Inspect container entries to pinpoint any tampered, missing, or added entries.
    let mut verified_entries = 0usize;
    let mut tampered_entries = Vec::new();
    let mut missing_entries = Vec::new();
    let mut unexpected_entries = Vec::new();
    let mut failure_reason: Option<String> = None;

    let detected_kind = detect_package_kind(package_bytes);
    let kind_matches = detected_kind
        .as_ref()
        .is_ok_and(|&k| k == manifest.package_kind);

    if !kind_matches {
        failure_reason = Some(match detected_kind {
            Ok(actual) => format!(
                "Package format mismatch: manifest expects '{}', got '{}'",
                manifest.package_kind.as_str(),
                actual.as_str()
            ),
            Err(err) => format!("Container header corrupted: {err}"),
        });
    } else {
        match extract_package_entries(package_bytes, manifest.package_kind) {
            Ok(actual_map) => {
                let expected_map: BTreeMap<&str, &SealedEntryDigest> = manifest
                    .entries
                    .iter()
                    .map(|e| (e.path.as_str(), e))
                    .collect();

                for (path, exp) in &expected_map {
                    let Some(actual_bytes) = actual_map.get(*path) else {
                        missing_entries.push((*path).to_string());
                        continue;
                    };
                    let entry_len_ok = (actual_bytes.len() as u64) == exp.byte_len;
                    let entry_sha256_ok = hex_decode(&exp.sha256_hex)
                        .map(|d| ct_eq(&sha256_digest(actual_bytes), &d))
                        .unwrap_or(false);
                    let entry_sha512_ok = hex_decode(&exp.sha512_hex)
                        .map(|d| ct_eq(&sha512(actual_bytes), &d))
                        .unwrap_or(false);
                    let entry_c14n_ok = match &exp.canonical_xml_sha256_hex {
                        Some(exp_c14n_hex) => {
                            let actual_c14n = std::str::from_utf8(actual_bytes)
                                .ok()
                                .and_then(|s| canonicalize_xml_exc_c14n(s).ok())
                                .map(|c| sha256_digest(c.as_bytes()));
                            match (actual_c14n, hex_decode(exp_c14n_hex)) {
                                (Some(a), Ok(b)) => ct_eq(&a, &b),
                                _ => false,
                            }
                        }
                        None => true,
                    };

                    if entry_len_ok && entry_sha256_ok && entry_sha512_ok && entry_c14n_ok {
                        verified_entries += 1;
                    } else {
                        tampered_entries.push((*path).to_string());
                    }
                }

                for path in actual_map.keys() {
                    if !expected_map.contains_key(path.as_str()) {
                        unexpected_entries.push(path.clone());
                    }
                }
            }
            Err(err) => {
                failure_reason = Some(format!("Package container failed extraction: {err}"));
            }
        }
    }

    let entries_clean =
        tampered_entries.is_empty() && missing_entries.is_empty() && unexpected_entries.is_empty();
    let valid =
        mac_valid && manifest_c14n_valid && package_digest_valid && entries_clean && kind_matches;

    if !valid && failure_reason.is_none() {
        failure_reason = Some(if !manifest_c14n_valid {
            "Canonical XML manifest failed Exc-C14N or field consistency check".to_string()
        } else if !mac_valid {
            "HMAC authentication tag mismatch (wrong key or tampered manifest)".to_string()
        } else if !tampered_entries.is_empty() {
            format!("Tampered package entries: {}", tampered_entries.join(", "))
        } else if !missing_entries.is_empty() {
            format!("Missing package entries: {}", missing_entries.join(", "))
        } else if !unexpected_entries.is_empty() {
            format!(
                "Unexpected package entries: {}",
                unexpected_entries.join(", ")
            )
        } else {
            "Whole-package container digest mismatch (container metadata or padding tampered)"
                .to_string()
        });
    }

    Ok(SealVerificationReport {
        valid,
        mac_valid,
        manifest_c14n_valid,
        package_digest_valid,
        package_kind: manifest.package_kind,
        verified_entries,
        tampered_entries,
        missing_entries,
        unexpected_entries,
        failure_reason,
    })
}

/// Seal and encrypt an HWPX or HWP5 package into an authenticated [`SealedPackageEnvelope`].
///
/// Derives a 256-bit content encryption key via **HKDF-SHA512** from `master_key` and `opts.salt`,
/// binds the Exc-C14N canonical package manifest XML as AEAD Associated Data (AAD), and encrypts
/// the full package using **AES-256-GCM** or **ChaCha20-Poly1305**.
pub fn seal_envelope_aead(
    package_bytes: &[u8],
    master_key: &[u8],
    opts: &EnvelopeSealOptions,
) -> Result<SealedPackageEnvelope> {
    if master_key.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "AEAD envelope master key must not be empty".to_string(),
        ));
    }

    let kind = detect_package_kind(package_bytes)?;
    let entries_map = extract_package_entries(package_bytes, kind)?;
    let entries = compute_entry_digests(&entries_map, kind, opts.canonicalize_xml_entries);

    let package_sha256_hex = hex_encode(&sha256_digest(package_bytes));
    let package_sha512_hex = hex_encode(&sha512(package_bytes));
    let aad_manifest_xml = build_canonical_manifest_xml(
        SEAL_MANIFEST_SCHEMA_VERSION,
        kind,
        package_bytes.len() as u64,
        &package_sha256_hex,
        &package_sha512_hex,
        opts.algorithm.as_str(),
        opts.signer_id.as_deref(),
        &entries,
    )?;

    let cek = derive_envelope_cek(master_key, &opts.salt, opts.algorithm)?;
    let (ciphertext, tag) = aead_seal(
        opts.algorithm,
        &cek,
        &opts.nonce,
        aad_manifest_xml.as_bytes(),
        package_bytes,
    );

    Ok(SealedPackageEnvelope {
        version: ENVELOPE_WIRE_VERSION,
        algorithm: opts.algorithm,
        package_kind: kind,
        salt: opts.salt,
        nonce: opts.nonce,
        aad_manifest_xml,
        ciphertext,
        tag,
    })
}

/// Authenticate and decrypt a [`SealedPackageEnvelope`], returning the verified package bytes.
///
/// Rejects any 1-bit tamper in ciphertext, AEAD tag, AAD manifest XML, salt, nonce, algorithm,
/// or master key before returning plaintext.
pub fn open_envelope_aead(envelope: &SealedPackageEnvelope, master_key: &[u8]) -> Result<Vec<u8>> {
    if master_key.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "AEAD envelope master key must not be empty".to_string(),
        ));
    }
    if envelope.version != ENVELOPE_WIRE_VERSION {
        return Err(Hwp2xError::Unsupported(format!(
            "Unsupported sealed envelope version: {}",
            envelope.version
        )));
    }

    let cek = derive_envelope_cek(master_key, &envelope.salt, envelope.algorithm)?;
    let plaintext = aead_open(
        envelope.algorithm,
        &cek,
        &envelope.nonce,
        envelope.aad_manifest_xml.as_bytes(),
        &envelope.ciphertext,
        &envelope.tag,
    )?;

    // Post-decryption defense-in-depth: confirm package kind and SHA-256/SHA-512 match AAD manifest.
    let kind = detect_package_kind(&plaintext)?;
    if kind != envelope.package_kind {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Decrypted envelope package kind mismatch: expected '{}', got '{}'",
            envelope.package_kind.as_str(),
            kind.as_str()
        )));
    }
    let sha256_hex = hex_encode(&sha256_digest(&plaintext));
    let sha512_hex = hex_encode(&sha512(&plaintext));
    if !envelope.aad_manifest_xml.contains(&sha256_hex)
        || !envelope.aad_manifest_xml.contains(&sha512_hex)
    {
        return Err(Hwp2xError::InvalidFormat(
            "Decrypted package digest does not match authenticated AAD manifest".to_string(),
        ));
    }

    Ok(plaintext)
}

fn derive_envelope_cek(
    master_key: &[u8],
    salt: &[u8; 32],
    algorithm: AeadAlgorithm,
) -> Result<[u8; 32]> {
    let info = format!("hwp2x:crypto_pro:envelope:v1:{}", algorithm.as_str());
    let derived = hkdf_sha512(salt, master_key, info.as_bytes(), 32)?;
    let mut cek = [0u8; 32];
    cek.copy_from_slice(&derived[..32]);
    Ok(cek)
}

fn extract_package_entries(
    package_bytes: &[u8],
    kind: PackageKind,
) -> Result<BTreeMap<String, Vec<u8>>> {
    match kind {
        PackageKind::Hwpx => extract_hwpx_entries(package_bytes),
        PackageKind::Hwp5 => extract_hwp5_entries(package_bytes),
    }
}

fn extract_hwpx_entries(package_bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut archive = ZipArchive::new(Cursor::new(package_bytes))?;
    let mut entries = BTreeMap::new();
    for idx in 0..archive.len() {
        let mut file = archive.by_index(idx)?;
        if file.is_dir() {
            continue;
        }
        let name = file.name().to_string();
        let mut data = Vec::with_capacity(file.size().min(16 * 1024 * 1024) as usize);
        file.read_to_end(&mut data)?;
        entries.insert(name, data);
    }
    Ok(entries)
}

fn extract_hwp5_entries(package_bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut entries = BTreeMap::new();
    match cfb::CompoundFile::open(Cursor::new(package_bytes)) {
        Ok(mut comp) => {
            let paths: Vec<String> = comp
                .walk()
                .filter(|e| e.is_stream())
                .map(|e| e.path().to_string_lossy().into_owned())
                .collect();
            for path in paths {
                let mut stream = comp.open_stream(&path).map_err(|e| {
                    Hwp2xError::InvalidFormat(format!("Failed to open HWP5 stream '{path}': {e}"))
                })?;
                let mut data = Vec::new();
                stream.read_to_end(&mut data)?;
                entries.insert(path, data);
            }
            Ok(entries)
        }
        Err(strict_err) => {
            let lcfb = LenientCfb::parse(package_bytes).map_err(|_| {
                Hwp2xError::InvalidFormat(format!("Invalid HWP5 OLE2 CFB container: {strict_err}"))
            })?;
            for path in lcfb.stream_paths() {
                if let Some(data) = lcfb.read_stream(&path) {
                    entries.insert(path, data);
                }
            }
            Ok(entries)
        }
    }
}

fn is_xml_entry_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".xml") || lower.ends_with(".hpf") || lower.ends_with(".rels")
}

fn compute_entry_digests(
    entries_map: &BTreeMap<String, Vec<u8>>,
    kind: PackageKind,
    canonicalize_xml_entries: bool,
) -> Vec<SealedEntryDigest> {
    let c14n_opts = ExcC14nOptions::default();
    let mut out = Vec::with_capacity(entries_map.len());
    for (path, bytes) in entries_map {
        let sha256_hex = hex_encode(&sha256_digest(bytes));
        let sha512_hex = hex_encode(&sha512(bytes));
        let canonical_xml_sha256_hex =
            if canonicalize_xml_entries && kind == PackageKind::Hwpx && is_xml_entry_path(path) {
                std::str::from_utf8(bytes)
                    .ok()
                    .and_then(|xml| {
                        crate::serializer::crypto_pro::xml_c14n::exc_c14n_sha256(xml, &c14n_opts)
                            .ok()
                    })
                    .map(|d| hex_encode(&d))
            } else {
                None
            };
        out.push(SealedEntryDigest {
            path: path.clone(),
            byte_len: bytes.len() as u64,
            sha256_hex,
            sha512_hex,
            canonical_xml_sha256_hex,
        });
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_canonical_manifest_xml(
    schema_version: u32,
    kind: PackageKind,
    package_size: u64,
    package_sha256_hex: &str,
    package_sha512_hex: &str,
    auth_algorithm: &str,
    signer_id: Option<&str>,
    entries: &[SealedEntryDigest],
) -> Result<String> {
    let mut xml = String::with_capacity(512 + entries.len() * 256);
    xml.push_str(&format!(
        "<dsig:Manifest xmlns:dsig=\"{NS_XMLDSIG}\" xmlns:hwpseal=\"{NS_HWP2X_SEAL}\" \
         hwpseal:authAlgorithm=\"{}\" hwpseal:c14nAlgorithm=\"{URI_EXC_C14N}\" \
         hwpseal:packageKind=\"{}\" hwpseal:packageSha256=\"{}\" \
         hwpseal:packageSha512=\"{}\" hwpseal:packageSize=\"{package_size}\" \
         hwpseal:schemaVersion=\"{schema_version}\"",
        xml_attr_escape(auth_algorithm),
        kind.as_str(),
        xml_attr_escape(package_sha256_hex),
        xml_attr_escape(package_sha512_hex),
    ));
    if let Some(signer) = signer_id {
        xml.push_str(&format!(
            " hwpseal:signerId=\"{}\"",
            xml_attr_escape(signer)
        ));
    }
    xml.push('>');

    for entry in entries {
        let encoded_uri = encode_xml_uri_path(&entry.path);
        xml.push_str(&format!(
            "<dsig:Reference URI=\"{}\" hwpseal:byteLen=\"{}\">",
            xml_attr_escape(&encoded_uri),
            entry.byte_len
        ));
        xml.push_str("<dsig:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/>");
        xml.push_str(&format!(
            "<dsig:DigestValue>{}</dsig:DigestValue>",
            xml_attr_escape(&entry.sha256_hex)
        ));
        xml.push_str(&format!(
            "<hwpseal:Sha512Digest>{}</hwpseal:Sha512Digest>",
            xml_attr_escape(&entry.sha512_hex)
        ));
        if let Some(c14n_hash) = &entry.canonical_xml_sha256_hex {
            xml.push_str(&format!(
                "<hwpseal:ExcC14nSha256>{}</hwpseal:ExcC14nSha256>",
                xml_attr_escape(c14n_hash)
            ));
        }
        xml.push_str("</dsig:Reference>");
    }

    xml.push_str("</dsig:Manifest>");
    canonicalize_xml_exc_c14n(&xml)
}

/// Percent-encode control bytes (such as `\x05` in HWP5's `\x05HwpSummaryInformation`),
/// `'%'`, and whitespace so stream paths are valid XML 1.0 URI references.
fn encode_xml_uri_path(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        if ch.is_ascii() {
            let byte = ch as u8;
            if byte < 0x20 || byte == 0x7f || byte == b'%' || byte == b' ' {
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            } else {
                out.push(ch);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn xml_attr_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}
