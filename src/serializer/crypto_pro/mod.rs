//! Pure-Rust SHA-384/512, HKDF, AES-256-GCM, ChaCha20-Poly1305, XML Exc-C14N & sealing (Wave 17).
//!
//! 100% clean-room, WASM-safe, deterministic, constant-time tag verification, zero `std::time`,
//! and zero `unsafe`.
//!
//! Modularized into:
//! - [`hashes`]: Pure-Rust FIPS 180-4 `SHA-384` / `SHA-512` (streaming + one-shot),
//!   `HMAC-SHA384` / `HMAC-SHA512`, RFC 5869 `HKDF-SHA256` / `HKDF-SHA384` / `HKDF-SHA512`,
//!   and constant-time equality [`ct_eq`].
//! - [`aead`]: Pure-Rust NIST SP 800-38D `AES-256-GCM` (full FIPS 197 AES-256 key schedule +
//!   GCTR + GF($2^{128}$) GHASH) and RFC 8439 `ChaCha20-Poly1305` AEAD.
//! - [`xml_c14n`]: Clean-room W3C Exclusive XML Canonicalization 1.0 (`Exc-C14N 1.0`) for
//!   XML-DSig HWPX package signing.
//! - [`package_seal`]: Tamper-evident HWPX & HWP5 package seal manifests (`seal_package_hmac` /
//!   `verify_package_seal`) and HKDF-SHA512 + AEAD envelopes (`seal_envelope_aead` /
//!   `open_envelope_aead`).

pub mod aead;
pub mod hashes;
pub mod package_seal;
pub mod xml_c14n;

#[cfg(test)]
mod tests;

pub use aead::{
    AEAD_KEY_LEN, AEAD_NONCE_LEN, AEAD_TAG_LEN, AeadAlgorithm, Aes256KeySchedule, Poly1305,
    aead_open, aead_seal, aes256_encrypt_block, aes256_gcm_open, aes256_gcm_open_with_iv,
    aes256_gcm_seal, aes256_gcm_seal_with_iv, chacha20_block, chacha20_poly1305_open,
    chacha20_poly1305_seal, chacha20_xor, poly1305_mac,
};
pub use hashes::{
    SHA256_DIGEST_LEN, SHA384_DIGEST_LEN, SHA512_BLOCK_SIZE, SHA512_DIGEST_LEN, Sha384Hasher,
    Sha512Hasher, ct_eq, ct_eq_fixed, hex_decode, hex_encode, hkdf_sha256, hkdf_sha256_expand,
    hkdf_sha256_extract, hkdf_sha384, hkdf_sha384_expand, hkdf_sha384_extract, hkdf_sha512,
    hkdf_sha512_expand, hkdf_sha512_extract, hmac_sha256_mac, hmac_sha384, hmac_sha512,
    sha256_digest, sha384, sha512, verify_hmac_sha256, verify_hmac_sha384, verify_hmac_sha512,
};
pub use package_seal::{
    ENVELOPE_WIRE_VERSION, EnvelopeSealOptions, H2SE_MAGIC, NS_HWP2X_SEAL, NS_XMLDSIG, PackageKind,
    PackageSealManifest, PackageSealOptions, SEAL_MANIFEST_SCHEMA_VERSION, SealMacAlgorithm,
    SealVerificationReport, SealedEntryDigest, SealedPackageEnvelope, detect_package_kind,
    open_envelope_aead, seal_envelope_aead, seal_package_hmac, verify_package_seal,
};
pub use xml_c14n::{
    ExcC14nOptions, URI_EXC_C14N, URI_EXC_C14N_WITH_COMMENTS, XML_NAMESPACE_URI,
    canonicalize_xml_exc_c14n, canonicalize_xml_exc_c14n_bytes,
    canonicalize_xml_exc_c14n_with_options, exc_c14n_sha256, exc_c14n_sha512,
};
