//! PDF Standard Security Handler (ISO 32000-1 §7.6 & ISO 32000-2 §7.6.4).
//!
//! Implements Revisions R2–R4 (MD5 + RC4 / AES-128-CBC) and R5–R6
//! (SHA-256/384/512 + Algorithm 2.A/2.B + AES-256-CBC) with user and owner password
//! authentication, seamless empty-password opening, and distinct `PasswordRequired`
//! vs `WrongPassword` diagnostics.

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use aes::{Aes128, Aes256};
use std::collections::BTreeMap;

/// ISO 32000-1 §7.6.3.3 standard 32-byte password padding string.
pub const PDF_PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

/// Cipher used for strings or streams under the resolved security handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfCipher {
    None,
    Rc4,
    Aes128,
    Aes256,
}

/// Authenticated PDF Standard Security Handler capable of decrypting indirect objects.
#[derive(Debug, Clone)]
pub struct PdfSecurityHandler {
    pub version: i64,
    pub revision: i64,
    pub file_key: Vec<u8>,
    pub stm_cipher: PdfCipher,
    pub str_cipher: PdfCipher,
    pub encrypt_metadata: bool,
}

impl PdfSecurityHandler {
    /// Parse `/Encrypt` dictionary, authenticate the provided (or empty) password,
    /// and derive the file encryption key.
    pub fn authenticate(
        doc: &PdfDocument,
        encrypt_dict: &BTreeMap<String, PdfObj>,
        password: Option<&str>,
    ) -> Result<Self> {
        let filter = encrypt_dict
            .get("Filter")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_name)
            .unwrap_or("Standard");
        if filter != "Standard" {
            return Err(Hwp2xError::Unsupported(format!(
                "Unsupported PDF security handler '/{filter}' (only /Standard is supported)"
            )));
        }

        let v = encrypt_dict
            .get("V")
            .and_then(|x| doc.resolve(x))
            .and_then(PdfObj::as_i64)
            .unwrap_or(0);
        let r = encrypt_dict
            .get("R")
            .and_then(|x| doc.resolve(x))
            .and_then(PdfObj::as_i64)
            .unwrap_or(0);

        let o_bytes = encrypt_dict
            .get("O")
            .and_then(|x| doc.resolve(x))
            .and_then(PdfObj::as_bytes)
            .ok_or_else(|| {
                Hwp2xError::Unsupported(
                    "Encrypted PDF /Encrypt dictionary missing /O entry".to_string(),
                )
            })?;
        let u_bytes = encrypt_dict
            .get("U")
            .and_then(|x| doc.resolve(x))
            .and_then(PdfObj::as_bytes)
            .ok_or_else(|| {
                Hwp2xError::Unsupported(
                    "Encrypted PDF /Encrypt dictionary missing /U entry".to_string(),
                )
            })?;
        let p_val = encrypt_dict
            .get("P")
            .and_then(|x| doc.resolve(x))
            .and_then(PdfObj::as_i64)
            .ok_or_else(|| {
                Hwp2xError::Unsupported(
                    "Encrypted PDF /Encrypt dictionary missing /P entry".to_string(),
                )
            })? as i32;

        let encrypt_metadata = encrypt_dict
            .get("EncryptMetadata")
            .and_then(|x| doc.resolve(x))
            .and_then(|x| match x {
                PdfObj::Bool(b) => Some(*b),
                _ => None,
            })
            .unwrap_or(true);

        let (stm_cipher, str_cipher, default_bits) = resolve_ciphers(doc, encrypt_dict, v)?;

        let pwd_bytes = password.unwrap_or("").as_bytes();

        // Extract first element of trailer /ID array (required for R2-R4).
        let file_id: Vec<u8> = doc
            .trailer
            .get("ID")
            .and_then(|x| doc.resolve(x))
            .and_then(PdfObj::as_array)
            .and_then(|arr| arr.first())
            .and_then(|x| doc.resolve(x))
            .and_then(PdfObj::as_bytes)
            .map(|b| b.to_vec())
            .unwrap_or_default();

        let file_key = match r {
            2..=4 => {
                let bits = encrypt_dict
                    .get("Length")
                    .and_then(|x| doc.resolve(x))
                    .and_then(PdfObj::as_i64)
                    .unwrap_or(default_bits);
                let key_len = ((bits / 8) as usize).clamp(5, 16);
                authenticate_r2_r4(
                    pwd_bytes,
                    o_bytes,
                    u_bytes,
                    p_val,
                    &file_id,
                    r,
                    key_len,
                    encrypt_metadata,
                )
            }
            5 | 6 => {
                let oe_bytes = encrypt_dict
                    .get("OE")
                    .and_then(|x| doc.resolve(x))
                    .and_then(PdfObj::as_bytes)
                    .ok_or_else(|| {
                        Hwp2xError::Unsupported(
                            "Encrypted PDF (R5/R6) missing /OE entry".to_string(),
                        )
                    })?;
                let ue_bytes = encrypt_dict
                    .get("UE")
                    .and_then(|x| doc.resolve(x))
                    .and_then(PdfObj::as_bytes)
                    .ok_or_else(|| {
                        Hwp2xError::Unsupported(
                            "Encrypted PDF (R5/R6) missing /UE entry".to_string(),
                        )
                    })?;
                authenticate_r5_r6(pwd_bytes, o_bytes, u_bytes, oe_bytes, ue_bytes, r == 6)
            }
            _ => {
                return Err(Hwp2xError::Unsupported(format!(
                    "Unsupported PDF encryption revision R={r} (V={v})"
                )));
            }
        };

        let Some(file_key) = file_key else {
            return if password.is_some() {
                Err(Hwp2xError::Unsupported(
                    "WrongPassword: supplied PDF password failed authentication".to_string(),
                ))
            } else {
                Err(Hwp2xError::Unsupported(
                    "PasswordRequired: PDF document requires a user or owner password".to_string(),
                ))
            };
        };

        Ok(Self {
            version: v,
            revision: r,
            file_key,
            stm_cipher,
            str_cipher,
            encrypt_metadata,
        })
    }

    /// Decrypt an indirect object in-place given its `(obj_num, gen_num)`.
    pub fn decrypt_object(&self, obj_num: u32, gen_num: u16, obj: &mut PdfObj) {
        match obj {
            PdfObj::String(bytes) => {
                if let Some(plain) = self.decrypt_bytes(obj_num, gen_num, self.str_cipher, bytes) {
                    *bytes = plain;
                }
            }
            PdfObj::Array(items) => {
                for item in items {
                    self.decrypt_object(obj_num, gen_num, item);
                }
            }
            PdfObj::Dict(map) => {
                for val in map.values_mut() {
                    self.decrypt_object(obj_num, gen_num, val);
                }
            }
            PdfObj::Stream { dict, data } => {
                // ISO 32000-1 §7.5.8.2: XRef streams are never encrypted.
                if dict.get("Type").and_then(PdfObj::as_name) == Some("XRef") {
                    return;
                }
                // Respect /EncryptMetadata false on /Type /Metadata streams.
                if !self.encrypt_metadata
                    && dict.get("Type").and_then(PdfObj::as_name) == Some("Metadata")
                {
                    return;
                }
                // Decrypt strings inside stream dictionary first.
                for val in dict.values_mut() {
                    self.decrypt_object(obj_num, gen_num, val);
                }
                // Skip if stream explicitly uses /Crypt filter with /Name /Identity.
                if stream_has_identity_crypt(dict) {
                    return;
                }
                if let Some(plain) = self.decrypt_bytes(obj_num, gen_num, self.stm_cipher, data) {
                    *data = plain;
                }
            }
            _ => {}
        }
    }

    /// Decrypt raw ciphertext bytes for object `(obj_num, gen_num)` under `cipher`.
    pub fn decrypt_bytes(
        &self,
        obj_num: u32,
        gen_num: u16,
        cipher: PdfCipher,
        data: &[u8],
    ) -> Option<Vec<u8>> {
        if data.is_empty() || cipher == PdfCipher::None {
            return Some(data.to_vec());
        }
        match cipher {
            PdfCipher::None => Some(data.to_vec()),
            PdfCipher::Rc4 => {
                let obj_key = derive_object_key(&self.file_key, obj_num, gen_num, false);
                Some(rc4(&obj_key, data))
            }
            PdfCipher::Aes128 => {
                if data.len() < 16 {
                    return Some(Vec::new());
                }
                let obj_key = derive_object_key(&self.file_key, obj_num, gen_num, true);
                let mut key16 = [0u8; 16];
                let copy_len = obj_key.len().min(16);
                key16[..copy_len].copy_from_slice(&obj_key[..copy_len]);
                let iv: [u8; 16] = data[..16].try_into().ok()?;
                aes_128_cbc_decrypt(&key16, &iv, &data[16..], true).ok()
            }
            PdfCipher::Aes256 => {
                if data.len() < 16 || self.file_key.len() < 32 {
                    return Some(Vec::new());
                }
                let key32: [u8; 32] = self.file_key[..32].try_into().ok()?;
                let iv: [u8; 16] = data[..16].try_into().ok()?;
                aes_256_cbc_decrypt(&key32, &iv, &data[16..], true).ok()
            }
        }
    }
}

fn stream_has_identity_crypt(dict: &BTreeMap<String, PdfObj>) -> bool {
    let is_crypt = match dict.get("Filter") {
        Some(PdfObj::Name(n)) => n == "Crypt",
        Some(PdfObj::Array(arr)) => arr.first().and_then(PdfObj::as_name) == Some("Crypt"),
        _ => false,
    };
    if !is_crypt {
        return false;
    }
    match dict.get("DecodeParms") {
        Some(PdfObj::Dict(d)) => {
            d.get("Name")
                .and_then(PdfObj::as_name)
                .unwrap_or("Identity")
                == "Identity"
        }
        Some(PdfObj::Array(arr)) => arr
            .first()
            .and_then(PdfObj::as_dict)
            .map(|d| {
                d.get("Name")
                    .and_then(PdfObj::as_name)
                    .unwrap_or("Identity")
                    == "Identity"
            })
            .unwrap_or(true),
        _ => true,
    }
}

fn resolve_ciphers(
    doc: &PdfDocument,
    encrypt_dict: &BTreeMap<String, PdfObj>,
    v: i64,
) -> Result<(PdfCipher, PdfCipher, i64)> {
    match v {
        1 => Ok((PdfCipher::Rc4, PdfCipher::Rc4, 40)),
        2 => Ok((PdfCipher::Rc4, PdfCipher::Rc4, 128)),
        4 => {
            let stm_name = encrypt_dict
                .get("StmF")
                .and_then(|x| doc.resolve(x))
                .and_then(PdfObj::as_name)
                .unwrap_or("Identity");
            let str_name = encrypt_dict
                .get("StrF")
                .and_then(|x| doc.resolve(x))
                .and_then(PdfObj::as_name)
                .unwrap_or("Identity");
            let cf = encrypt_dict
                .get("CF")
                .and_then(|x| doc.resolve(x))
                .and_then(PdfObj::as_dict);
            let stm = lookup_cf_cipher(doc, cf, stm_name, PdfCipher::Aes128);
            let str_c = lookup_cf_cipher(doc, cf, str_name, PdfCipher::Aes128);
            Ok((stm, str_c, 128))
        }
        5 => {
            let stm_name = encrypt_dict
                .get("StmF")
                .and_then(|x| doc.resolve(x))
                .and_then(PdfObj::as_name)
                .unwrap_or("StdCF");
            let str_name = encrypt_dict
                .get("StrF")
                .and_then(|x| doc.resolve(x))
                .and_then(PdfObj::as_name)
                .unwrap_or("StdCF");
            let cf = encrypt_dict
                .get("CF")
                .and_then(|x| doc.resolve(x))
                .and_then(PdfObj::as_dict);
            let stm = lookup_cf_cipher(doc, cf, stm_name, PdfCipher::Aes256);
            let str_c = lookup_cf_cipher(doc, cf, str_name, PdfCipher::Aes256);
            Ok((stm, str_c, 256))
        }
        _ => Err(Hwp2xError::Unsupported(format!(
            "Unsupported PDF encryption version V={v}"
        ))),
    }
}

fn lookup_cf_cipher(
    doc: &PdfDocument,
    cf_dict: Option<&BTreeMap<String, PdfObj>>,
    name: &str,
    default_cipher: PdfCipher,
) -> PdfCipher {
    if name == "Identity" {
        return PdfCipher::None;
    }
    let Some(cf) = cf_dict else {
        return default_cipher;
    };
    let Some(entry) = cf
        .get(name)
        .and_then(|x| doc.resolve(x))
        .and_then(PdfObj::as_dict)
    else {
        return default_cipher;
    };
    match entry
        .get("CFM")
        .and_then(|x| doc.resolve(x))
        .and_then(PdfObj::as_name)
    {
        Some("None") => PdfCipher::None,
        Some("V2") => PdfCipher::Rc4,
        Some("AESV2") => PdfCipher::Aes128,
        Some("AESV3") => PdfCipher::Aes256,
        _ => default_cipher,
    }
}

/// Pad or truncate password to 32 bytes using ISO 32000-1 §7.6.3.3 `PDF_PADDING`.
pub fn pad_password_r2_r4(pwd: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let n = pwd.len().min(32);
    out[..n].copy_from_slice(&pwd[..n]);
    if n < 32 {
        out[n..].copy_from_slice(&PDF_PADDING[..32 - n]);
    }
    out
}

/// Algorithm 2 (ISO 32000-1 §7.6.3.3): Compute file encryption key for R2–R4.
#[allow(clippy::too_many_arguments)]
pub fn compute_file_key_r2_r4(
    pwd: &[u8],
    o_bytes: &[u8],
    p_val: i32,
    file_id: &[u8],
    revision: i64,
    key_len: usize,
    encrypt_metadata: bool,
) -> Vec<u8> {
    let padded = pad_password_r2_r4(pwd);
    let mut input = Vec::with_capacity(32 + o_bytes.len() + 4 + file_id.len() + 4);
    input.extend_from_slice(&padded);
    input.extend_from_slice(o_bytes);
    input.extend_from_slice(&p_val.to_le_bytes());
    input.extend_from_slice(file_id);
    if revision >= 4 && !encrypt_metadata {
        input.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    }
    let mut digest = md5(&input);
    if revision >= 3 {
        for _ in 0..50 {
            digest = md5(&digest[..key_len]);
        }
    }
    digest[..key_len].to_vec()
}

/// Algorithm 4 (R2) and Algorithm 5 (R3/R4): Compute expected `/U` value.
pub fn compute_user_entry_r2_r4(file_key: &[u8], file_id: &[u8], revision: i64) -> [u8; 32] {
    if revision == 2 {
        let enc = rc4(file_key, &PDF_PADDING);
        let mut out = [0u8; 32];
        out.copy_from_slice(&enc[..32]);
        out
    } else {
        let mut h_in = Vec::with_capacity(32 + file_id.len());
        h_in.extend_from_slice(&PDF_PADDING);
        h_in.extend_from_slice(file_id);
        let digest = md5(&h_in);
        let mut cur = rc4(file_key, &digest);
        for i in 1u8..=19 {
            let k: Vec<u8> = file_key.iter().map(|&b| b ^ i).collect();
            cur = rc4(&k, &cur);
        }
        let mut out = [0u8; 32];
        out[..16].copy_from_slice(&cur[..16]);
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn authenticate_r2_r4(
    pwd: &[u8],
    o_bytes: &[u8],
    u_bytes: &[u8],
    p_val: i32,
    file_id: &[u8],
    revision: i64,
    key_len: usize,
    encrypt_metadata: bool,
) -> Option<Vec<u8>> {
    if o_bytes.len() < 32 || u_bytes.len() < 32 {
        return None;
    }
    // 1. Try as user password (Algorithm 6)
    let key = compute_file_key_r2_r4(
        pwd,
        &o_bytes[..32],
        p_val,
        file_id,
        revision,
        key_len,
        encrypt_metadata,
    );
    let expected_u = compute_user_entry_r2_r4(&key, file_id, revision);
    let matched = if revision == 2 {
        expected_u[..32] == u_bytes[..32]
    } else {
        expected_u[..16] == u_bytes[..16]
    };
    if matched {
        return Some(key);
    }

    // 2. Try as owner password (Algorithm 7)
    let padded_owner = pad_password_r2_r4(pwd);
    let mut owner_hash = md5(&padded_owner);
    if revision >= 3 {
        for _ in 0..50 {
            owner_hash = md5(&owner_hash);
        }
    }
    let owner_key = if revision == 2 {
        owner_hash[..5].to_vec()
    } else {
        owner_hash[..key_len].to_vec()
    };
    let recovered_user = if revision == 2 {
        rc4(&owner_key, &o_bytes[..32])
    } else {
        let mut cur = o_bytes[..32].to_vec();
        for i in (0u8..=19).rev() {
            let k: Vec<u8> = owner_key.iter().map(|&b| b ^ i).collect();
            cur = rc4(&k, &cur);
        }
        cur
    };
    let key2 = compute_file_key_r2_r4(
        &recovered_user,
        &o_bytes[..32],
        p_val,
        file_id,
        revision,
        key_len,
        encrypt_metadata,
    );
    let expected_u2 = compute_user_entry_r2_r4(&key2, file_id, revision);
    let matched2 = if revision == 2 {
        expected_u2[..32] == u_bytes[..32]
    } else {
        expected_u2[..16] == u_bytes[..16]
    };
    if matched2 { Some(key2) } else { None }
}

/// Algorithm 2.A / 2.B (ISO 32000-2 §7.6.4.3.3): Authenticate R5 or R6 password and unwrap 32-byte key.
fn authenticate_r5_r6(
    pwd_raw: &[u8],
    o_bytes: &[u8],
    u_bytes: &[u8],
    oe_bytes: &[u8],
    ue_bytes: &[u8],
    is_r6: bool,
) -> Option<Vec<u8>> {
    if u_bytes.len() < 48 || o_bytes.len() < 48 || ue_bytes.len() < 32 || oe_bytes.len() < 32 {
        return None;
    }
    let pwd = &pwd_raw[..pwd_raw.len().min(127)];
    let zero_iv = [0u8; 16];

    // 1. Check user password
    let u_val_salt = &u_bytes[32..40];
    let u_key_salt = &u_bytes[40..48];
    let u_hash = if is_r6 {
        compute_r6_hash(pwd, u_val_salt, &[])
    } else {
        let mut buf = Vec::with_capacity(pwd.len() + 8);
        buf.extend_from_slice(pwd);
        buf.extend_from_slice(u_val_salt);
        sha256(&buf)
    };
    if u_hash == u_bytes[0..32] {
        let inter_key = if is_r6 {
            compute_r6_hash(pwd, u_key_salt, &[])
        } else {
            let mut buf = Vec::with_capacity(pwd.len() + 8);
            buf.extend_from_slice(pwd);
            buf.extend_from_slice(u_key_salt);
            sha256(&buf)
        };
        return aes_256_cbc_decrypt(&inter_key, &zero_iv, &ue_bytes[..32], false).ok();
    }

    // 2. Check owner password
    let o_val_salt = &o_bytes[32..40];
    let o_key_salt = &o_bytes[40..48];
    let u48 = &u_bytes[0..48];
    let o_hash = if is_r6 {
        compute_r6_hash(pwd, o_val_salt, u48)
    } else {
        let mut buf = Vec::with_capacity(pwd.len() + 8 + 48);
        buf.extend_from_slice(pwd);
        buf.extend_from_slice(o_val_salt);
        buf.extend_from_slice(u48);
        sha256(&buf)
    };
    if o_hash == o_bytes[0..32] {
        let inter_key = if is_r6 {
            compute_r6_hash(pwd, o_key_salt, u48)
        } else {
            let mut buf = Vec::with_capacity(pwd.len() + 8 + 48);
            buf.extend_from_slice(pwd);
            buf.extend_from_slice(o_key_salt);
            buf.extend_from_slice(u48);
            sha256(&buf)
        };
        return aes_256_cbc_decrypt(&inter_key, &zero_iv, &oe_bytes[..32], false).ok();
    }

    None
}

/// ISO 32000-2 §7.6.4.3.4 Algorithm 2.B hardened hash function for Revision 6.
pub fn compute_r6_hash(pwd: &[u8], salt: &[u8], user_key_48: &[u8]) -> [u8; 32] {
    let mut init = Vec::with_capacity(pwd.len() + salt.len() + user_key_48.len());
    init.extend_from_slice(pwd);
    init.extend_from_slice(salt);
    init.extend_from_slice(user_key_48);
    let mut k: Vec<u8> = sha256(&init).to_vec();

    let mut round: u32 = 0;
    loop {
        let unit_len = pwd.len() + k.len() + user_key_48.len();
        let mut k1 = Vec::with_capacity(unit_len * 64);
        for _ in 0..64 {
            k1.extend_from_slice(pwd);
            k1.extend_from_slice(&k);
            k1.extend_from_slice(user_key_48);
        }
        let [aes_key, aes_iv, ..] = k.as_chunks::<16>().0 else {
            break;
        };
        let e = aes_128_cbc_encrypt_nopad(aes_key, aes_iv, &k1);

        // Compute (big_endian_uint128(E[0..16]) mod 3)
        let [first_block, ..] = e.as_chunks::<16>().0 else {
            break;
        };
        let first16 = u128::from_be_bytes(*first_block);
        match first16 % 3 {
            0 => k = sha256(&e).to_vec(),
            1 => k = sha384(&e).to_vec(),
            _ => k = sha512(&e).to_vec(),
        }

        round += 1;
        if round >= 64 && u32::from(*e.last().unwrap_or(&0)) <= round - 32 {
            break;
        }
        // Defensive ceiling to prevent pathological loops
        if round >= 4096 {
            break;
        }
    }

    let mut out = [0u8; 32];
    out.copy_from_slice(&k[..32]);
    out
}

/// Algorithm 1 (ISO 32000-1 §7.6.2): Derive per-object encryption key (R2–R4).
pub fn derive_object_key(file_key: &[u8], obj_num: u32, gen_num: u16, is_aes: bool) -> Vec<u8> {
    let mut buf = Vec::with_capacity(file_key.len() + 9);
    buf.extend_from_slice(file_key);
    let obj_le = obj_num.to_le_bytes();
    buf.extend_from_slice(&obj_le[..3]);
    let gen_le = gen_num.to_le_bytes();
    buf.extend_from_slice(&gen_le[..2]);
    if is_aes {
        buf.extend_from_slice(b"sAlT");
    }
    let digest = md5(&buf);
    let out_len = (file_key.len() + 5).min(16);
    digest[..out_len].to_vec()
}

// ============================================================================
// Pure-Rust Cryptographic Primitives (MD5, SHA-256, SHA-384, SHA-512, RC4, AES-CBC)
// ============================================================================

/// Pure-Rust RC4 (ARC4) stream cipher.
pub fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    if key.is_empty() {
        return data.to_vec();
    }
    let mut s = [0u8; 256];
    for (i, slot) in s.iter_mut().enumerate() {
        *slot = i as u8;
    }
    let mut j: u8 = 0;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, usize::from(j));
    }
    let mut out = Vec::with_capacity(data.len());
    let mut i: u8 = 0;
    j = 0;
    for &b in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[usize::from(i)]);
        s.swap(usize::from(i), usize::from(j));
        let k = s[usize::from(s[usize::from(i)].wrapping_add(s[usize::from(j)]))];
        out.push(b ^ k);
    }
    out
}

/// AES-128-CBC encryption without padding (input length must be a multiple of 16).
pub fn aes_128_cbc_encrypt_nopad(key: &[u8; 16], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut prev = *iv;
    let mut out = Vec::with_capacity(plaintext.len());
    for chunk in plaintext.chunks(16) {
        if chunk.len() < 16 {
            break;
        }
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev[i];
        }
        let mut ga = GenericArray::from(block);
        cipher.encrypt_block(&mut ga);
        prev.copy_from_slice(&ga);
        out.extend_from_slice(&ga);
    }
    out
}

/// AES-128-CBC encryption with PKCS#7 padding (helper for tests & verification).
pub fn aes_128_cbc_encrypt_pkcs7(key: &[u8; 16], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let pad = 16 - (plaintext.len() % 16);
    let mut padded = Vec::with_capacity(plaintext.len() + pad);
    padded.extend_from_slice(plaintext);
    padded.resize(plaintext.len() + pad, pad as u8);
    aes_128_cbc_encrypt_nopad(key, iv, &padded)
}

/// AES-256-CBC encryption without padding (input length must be a multiple of 16).
pub fn aes_256_cbc_encrypt_nopad(key: &[u8; 32], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut prev = *iv;
    let mut out = Vec::with_capacity(plaintext.len());
    for chunk in plaintext.chunks(16) {
        if chunk.len() < 16 {
            break;
        }
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev[i];
        }
        let mut ga = GenericArray::from(block);
        cipher.encrypt_block(&mut ga);
        prev.copy_from_slice(&ga);
        out.extend_from_slice(&ga);
    }
    out
}

/// AES-256-CBC encryption with PKCS#7 padding (helper for tests & verification).
pub fn aes_256_cbc_encrypt_pkcs7(key: &[u8; 32], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let pad = 16 - (plaintext.len() % 16);
    let mut padded = Vec::with_capacity(plaintext.len() + pad);
    padded.extend_from_slice(plaintext);
    padded.resize(plaintext.len() + pad, pad as u8);
    aes_256_cbc_encrypt_nopad(key, iv, &padded)
}

/// AES-128-CBC decryption with optional PKCS#7 unpadding.
pub fn aes_128_cbc_decrypt(
    key: &[u8; 16],
    iv: &[u8; 16],
    ciphertext: &[u8],
    strip_pkcs7: bool,
) -> Result<Vec<u8>> {
    if ciphertext.is_empty() {
        return Ok(Vec::new());
    }
    let aligned_len = ciphertext.len() - (ciphertext.len() % 16);
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut prev = *iv;
    let mut out = Vec::with_capacity(aligned_len);
    for chunk in ciphertext[..aligned_len].as_chunks::<16>().0 {
        let mut ga = GenericArray::clone_from_slice(chunk);
        cipher.decrypt_block(&mut ga);
        for i in 0..16 {
            out.push(ga[i] ^ prev[i]);
        }
        prev.copy_from_slice(chunk);
    }
    if strip_pkcs7 {
        strip_pkcs7_padding(&mut out);
    }
    Ok(out)
}

/// AES-256-CBC decryption with optional PKCS#7 unpadding.
pub fn aes_256_cbc_decrypt(
    key: &[u8; 32],
    iv: &[u8; 16],
    ciphertext: &[u8],
    strip_pkcs7: bool,
) -> Result<Vec<u8>> {
    if ciphertext.is_empty() {
        return Ok(Vec::new());
    }
    let aligned_len = ciphertext.len() - (ciphertext.len() % 16);
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut prev = *iv;
    let mut out = Vec::with_capacity(aligned_len);
    for chunk in ciphertext[..aligned_len].as_chunks::<16>().0 {
        let mut ga = GenericArray::clone_from_slice(chunk);
        cipher.decrypt_block(&mut ga);
        for i in 0..16 {
            out.push(ga[i] ^ prev[i]);
        }
        prev.copy_from_slice(chunk);
    }
    if strip_pkcs7 {
        strip_pkcs7_padding(&mut out);
    }
    Ok(out)
}

fn strip_pkcs7_padding(buf: &mut Vec<u8>) {
    if let Some(&pad) = buf.last() {
        let p = usize::from(pad);
        if (1..=16).contains(&p) && buf.len() >= p && buf[buf.len() - p..].iter().all(|&b| b == pad)
        {
            buf.truncate(buf.len() - p);
        }
    }
}

/// Pure-Rust MD5 (RFC 1321).
pub fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (word, bytes4) in m.iter_mut().zip(chunk.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes4);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// Pure-Rust SHA-256 (FIPS 180-4).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (slot, bytes4) in w[..16].iter_mut().zip(chunk.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*bytes4);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha512_core(data: &[u8], mut h: [u64; 8]) -> [u64; 8] {
    const K: [u64; 80] = [
        0x428a2f98d728ae22,
        0x7137449123ef65cd,
        0xb5c0fbcfec4d3b2f,
        0xe9b5dba58189dbbc,
        0x3956c25bf348b538,
        0x59f111f1b605d019,
        0x923f82a4af194f9b,
        0xab1c5ed5da6d8118,
        0xd807aa98a3030242,
        0x12835b0145706fbe,
        0x243185be4ee4b28c,
        0x550c7dc3d5ffb4e2,
        0x72be5d74f27b896f,
        0x80deb1fe3b1696b1,
        0x9bdc06a725c71235,
        0xc19bf174cf692694,
        0xe49b69c19ef14ad2,
        0xefbe4786384f25e3,
        0x0fc19dc68b8cd5b5,
        0x240ca1cc77ac9c65,
        0x2de92c6f592b0275,
        0x4a7484aa6ea6e483,
        0x5cb0a9dcbd41fbd4,
        0x76f988da831153b5,
        0x983e5152ee66dfab,
        0xa831c66d2db43210,
        0xb00327c898fb213f,
        0xbf597fc7beef0ee4,
        0xc6e00bf33da88fc2,
        0xd5a79147930aa725,
        0x06ca6351e003826f,
        0x142929670a0e6e70,
        0x27b70a8546d22ffc,
        0x2e1b21385c26c926,
        0x4d2c6dfc5ac42aed,
        0x53380d139d95b3df,
        0x650a73548baf63de,
        0x766a0abb3c77b2a8,
        0x81c2c92e47edaee6,
        0x92722c851482353b,
        0xa2bfe8a14cf10364,
        0xa81a664bbc423001,
        0xc24b8b70d0f89791,
        0xc76c51a30654be30,
        0xd192e819d6ef5218,
        0xd69906245565a910,
        0xf40e35855771202a,
        0x106aa07032bbd1b8,
        0x19a4c116b8d2d0c8,
        0x1e376c085141ab53,
        0x2748774cdf8eeb99,
        0x34b0bcb5e19b48a8,
        0x391c0cb3c5c95a63,
        0x4ed8aa4ae3418acb,
        0x5b9cca4f7763e373,
        0x682e6ff3d6b2b8a3,
        0x748f82ee5defb2fc,
        0x78a5636f43172f60,
        0x84c87814a1f0ab72,
        0x8cc702081a6439ec,
        0x90befffa23631e28,
        0xa4506cebde82bde9,
        0xbef9a3f7b2c67915,
        0xc67178f2e372532b,
        0xca273eceea26619c,
        0xd186b8c721c0c207,
        0xeada7dd6cde0eb1e,
        0xf57d4f7fee6ed178,
        0x06f067aa72176fba,
        0x0a637dc5a2c898a6,
        0x113f9804bef90dae,
        0x1b710b35131c471b,
        0x28db77f523047d84,
        0x32caab7b40c72493,
        0x3c9ebe0a15c9bebc,
        0x431d67c49c100d4c,
        0x4cc5d4becb3e42b6,
        0x597f299cfc657e2a,
        0x5fcb6fab3ad6faec,
        0x6c44198c4a475817,
    ];

    let mut msg = data.to_vec();
    let bit_len = (data.len() as u128).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 128 != 112 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<128>().0 {
        let mut w = [0u64; 80];
        for (slot, bytes8) in w[..16].iter_mut().zip(chunk.as_chunks::<8>().0) {
            *slot = u64::from_be_bytes(*bytes8);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h
}

/// Pure-Rust SHA-384 (FIPS 180-4).
pub fn sha384(data: &[u8]) -> [u8; 48] {
    let h = sha512_core(
        data,
        [
            0xcbbb9d5dc1059ed8,
            0x629a292a367cd507,
            0x9159015a3070dd17,
            0x152fecd8f70e5939,
            0x67332667ffc00b31,
            0x8eb44a8768581511,
            0xdb0c2e0d64f98fa7,
            0x47b5481dbefa4fa4,
        ],
    );
    let mut out = [0u8; 48];
    for (i, word) in h[..6].iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Pure-Rust SHA-512 (FIPS 180-4).
pub fn sha512(data: &[u8]) -> [u8; 64] {
    let h = sha512_core(
        data,
        [
            0x6a09e667f3bcc908,
            0xbb67ae8584caa73b,
            0x3c6ef372fe94f82b,
            0xa54ff53a5f1d36f1,
            0x510e527fade682d1,
            0x9b05688c2b3e6c1f,
            0x1f83d9abfb41bd6b,
            0x5be0cd19137e2179,
        ],
    );
    let mut out = [0u8; 64];
    for (i, word) in h.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}
