//! Clean-Room PDF Standard Security Encryptor (ISO 32000-1 R4 AES-128 & ISO 32000-2 R6 AES-256).
//!
//! Pure-Rust, 100% deterministic, WASM-safe implementation (zero `SystemTime::now()` / `rand`):
//! - **Revision 4 (V=4, R=4, AES-128-CBC)**: ISO 32000-1 §7.6.3 Algorithms 1, 2, 3, 5
//!   (MD5 + RC4 `/O`/`/U` + MD5 per-object `"sAlT"` key derivation + AES-128-CBC PKCS#7)
//! - **Revision 6 (V=5, R=6, AES-256-CBC)**: ISO 32000-2 §7.6.4 Algorithms 2.A, 2.B, 8, 9, 10
//!   (SHA-256/384/512 hardened KDF + AES-256-CBC key wrapping `/UE`/`/OE` + `/Perms` + AES-256-CBC PKCS#7)
//! - Full 32-bit ISO 32000-1 Table 22 [`PdfPermissions`] bitflag codec
//! - Full PDF-to-Encrypted-PDF pipeline [`encrypt_pdf_bytes`] self-verified by round-tripping
//!   through `crate::pdf_import`!

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::crypto::{
    aes_128_cbc_encrypt_pkcs7, aes_256_cbc_encrypt_nopad, aes_256_cbc_encrypt_pkcs7,
    compute_file_key_r2_r4, compute_r6_hash, compute_user_entry_r2_r4, derive_object_key, md5,
    pad_password_r2_r4, rc4, sha256,
};
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::{PdfObjectWriter, pdf_hex_string, serialize_pdf_obj};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// PDF Standard Security encryption revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PdfEncryptionRevision {
    /// ISO 32000-1 Revision 4: V=4, R=4, 128-bit AES-CBC (`/CFM /AESV2`).
    R4Aes128,
    /// ISO 32000-2 Revision 6: V=5, R=6, 256-bit AES-CBC (`/CFM /AESV3`, Algorithm 2.B).
    #[default]
    R6Aes256,
}

/// ISO 32000-1 Table 22 PDF user access permission flags (`/P` 32-bit signed integer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfPermissions {
    /// Bit 3 (`0x0004`): Print document (low resolution or full if `print_high_res` also set).
    pub print: bool,
    /// Bit 12 (`0x0800`): Print faithful high-resolution representation.
    pub print_high_res: bool,
    /// Bit 5 (`0x0010`): Copy or extract text and graphics.
    pub copy: bool,
    /// Bit 4 (`0x0008`): Modify document contents.
    pub modify: bool,
    /// Bit 6 (`0x0020`): Add or modify annotations and fill form fields.
    pub annotate: bool,
    /// Bit 9 (`0x0100`): Fill in existing interactive form fields.
    pub fill_forms: bool,
    /// Bit 10 (`0x0200`): Extract text and graphics for accessibility / screen readers.
    pub accessibility: bool,
    /// Bit 11 (`0x0400`): Assemble document (insert, rotate, delete pages, create bookmarks).
    pub assemble: bool,
}

impl Default for PdfPermissions {
    fn default() -> Self {
        Self::allow_all()
    }
}

impl PdfPermissions {
    /// Allow all user actions (`/P = -4`).
    pub const fn allow_all() -> Self {
        Self {
            print: true,
            print_high_res: true,
            copy: true,
            modify: true,
            annotate: true,
            fill_forms: true,
            accessibility: true,
            assemble: true,
        }
    }

    /// Deny all user actions except viewing (`/P = -3904`).
    pub const fn read_only() -> Self {
        Self {
            print: false,
            print_high_res: false,
            copy: false,
            modify: false,
            annotate: false,
            fill_forms: false,
            accessibility: false,
            assemble: false,
        }
    }

    /// Allow printing and accessibility extraction only.
    pub const fn print_and_accessibility_only() -> Self {
        Self {
            print: true,
            print_high_res: true,
            copy: false,
            modify: false,
            annotate: false,
            fill_forms: false,
            accessibility: true,
            assemble: false,
        }
    }

    /// Encode permissions into the ISO 32000-1 Table 22 32-bit signed `/P` integer.
    ///
    /// Bits 1–2 are always 0; bits 7–8 (`0xC0`) and bits 13–32 (`0xFFFF_F000`) are always 1.
    pub const fn to_p_flags(self) -> i32 {
        let mut bits: u32 = 0xFFFF_F0C0;
        if self.print {
            bits |= 1 << 2; // Bit 3
        }
        if self.modify {
            bits |= 1 << 3; // Bit 4
        }
        if self.copy {
            bits |= 1 << 4; // Bit 5
        }
        if self.annotate {
            bits |= 1 << 5; // Bit 6
        }
        if self.fill_forms {
            bits |= 1 << 8; // Bit 9
        }
        if self.accessibility {
            bits |= 1 << 9; // Bit 10
        }
        if self.assemble {
            bits |= 1 << 10; // Bit 11
        }
        if self.print_high_res {
            bits |= 1 << 11; // Bit 12
        }
        bits as i32
    }

    /// Decode an ISO 32000-1 Table 22 `/P` integer into [`PdfPermissions`].
    pub const fn from_p_flags(p: i32) -> Self {
        let bits = p as u32;
        Self {
            print: (bits & (1 << 2)) != 0,
            modify: (bits & (1 << 3)) != 0,
            copy: (bits & (1 << 4)) != 0,
            annotate: (bits & (1 << 5)) != 0,
            fill_forms: (bits & (1 << 8)) != 0,
            accessibility: (bits & (1 << 9)) != 0,
            assemble: (bits & (1 << 10)) != 0,
            print_high_res: (bits & (1 << 11)) != 0,
        }
    }
}

/// Configuration options for PDF Standard Security encryption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfEncryptionOptions {
    pub revision: PdfEncryptionRevision,
    /// User (open) password (may be empty to allow opening without prompt while restricting permissions).
    pub user_password: String,
    /// Owner (permissions) password (if empty, defaults to `user_password`).
    pub owner_password: String,
    pub permissions: PdfPermissions,
    /// Whether to encrypt `/Type /Metadata` XMP streams (default `true`).
    pub encrypt_metadata: bool,
}

impl Default for PdfEncryptionOptions {
    fn default() -> Self {
        Self {
            revision: PdfEncryptionRevision::R6Aes256,
            user_password: String::new(),
            owner_password: String::new(),
            permissions: PdfPermissions::allow_all(),
            encrypt_metadata: true,
        }
    }
}

/// Authenticated PDF Standard Security Encryptor ready to encrypt PDF strings/streams
/// and emit the `/Encrypt` dictionary object.
#[derive(Debug, Clone)]
pub struct PdfEncryptor {
    pub revision: PdfEncryptionRevision,
    pub file_id: [u8; 16],
    pub file_key: Vec<u8>,
    pub p_val: i32,
    pub o_entry: Vec<u8>,
    pub u_entry: Vec<u8>,
    pub oe_entry: Option<Vec<u8>>,
    pub ue_entry: Option<Vec<u8>>,
    pub perms_entry: Option<[u8; 16]>,
    pub encrypt_metadata: bool,
}

impl PdfEncryptor {
    /// Construct a deterministic [`PdfEncryptor`] for `options` and 16-byte trailer `file_id`.
    pub fn new(options: &PdfEncryptionOptions, file_id: [u8; 16]) -> Self {
        let p_val = options.permissions.to_p_flags();
        let effective_owner = if options.owner_password.is_empty() {
            options.user_password.as_str()
        } else {
            options.owner_password.as_str()
        };

        match options.revision {
            PdfEncryptionRevision::R4Aes128 => Self::build_r4(
                options.user_password.as_bytes(),
                effective_owner.as_bytes(),
                p_val,
                options.encrypt_metadata,
                file_id,
            ),
            PdfEncryptionRevision::R6Aes256 => Self::build_r6(
                options.user_password.as_bytes(),
                effective_owner.as_bytes(),
                p_val,
                options.encrypt_metadata,
                file_id,
            ),
        }
    }

    /// ISO 32000-1 §7.6.3 Revision 4 (V=4, R=4, AES-128-CBC).
    fn build_r4(
        user_pwd: &[u8],
        owner_pwd: &[u8],
        p_val: i32,
        encrypt_metadata: bool,
        file_id: [u8; 16],
    ) -> Self {
        // Algorithm 3: Compute 32-byte /O entry
        let padded_owner = pad_password_r2_r4(owner_pwd);
        let mut owner_hash = md5(&padded_owner);
        for _ in 0..50 {
            owner_hash = md5(&owner_hash);
        }
        let owner_key = &owner_hash[..16];
        let padded_user = pad_password_r2_r4(user_pwd);
        let mut o_cur = rc4(owner_key, &padded_user);
        for i in 1u8..=19 {
            let k: Vec<u8> = owner_key.iter().map(|&b| b ^ i).collect();
            o_cur = rc4(&k, &o_cur);
        }

        // Algorithm 2: Compute 16-byte file encryption key
        let file_key =
            compute_file_key_r2_r4(user_pwd, &o_cur, p_val, &file_id, 4, 16, encrypt_metadata);

        // Algorithm 5: Compute 32-byte /U entry (16-byte encrypted hash + 16-byte deterministic pad)
        let mut u_entry = compute_user_entry_r2_r4(&file_key, &file_id, 4);
        let mut pad_seed = Vec::with_capacity(32);
        pad_seed.extend_from_slice(b"hwp2x-r4-upad");
        pad_seed.extend_from_slice(&file_id);
        let u_pad = md5(&pad_seed);
        u_entry[16..32].copy_from_slice(&u_pad);

        Self {
            revision: PdfEncryptionRevision::R4Aes128,
            file_id,
            file_key,
            p_val,
            o_entry: o_cur,
            u_entry: u_entry.to_vec(),
            oe_entry: None,
            ue_entry: None,
            perms_entry: None,
            encrypt_metadata,
        }
    }

    /// ISO 32000-2 §7.6.4 Revision 6 (V=5, R=6, AES-256-CBC, Algorithm 2.A / 2.B / 8 / 9 / 10).
    fn build_r6(
        user_pwd_raw: &[u8],
        owner_pwd_raw: &[u8],
        p_val: i32,
        encrypt_metadata: bool,
        file_id: [u8; 16],
    ) -> Self {
        let user_pwd = &user_pwd_raw[..user_pwd_raw.len().min(127)];
        let owner_pwd = &owner_pwd_raw[..owner_pwd_raw.len().min(127)];

        // Deterministic 32-byte File Encryption Key (FEK)
        let mut fek_seed = Vec::with_capacity(64 + user_pwd.len() + owner_pwd.len());
        fek_seed.extend_from_slice(b"hwp2x-r6-fek-v1|");
        fek_seed.extend_from_slice(&file_id);
        fek_seed.extend_from_slice(&p_val.to_le_bytes());
        fek_seed.push(u8::from(encrypt_metadata));
        fek_seed.extend_from_slice(owner_pwd);
        fek_seed.push(0);
        fek_seed.extend_from_slice(user_pwd);
        let fek: [u8; 32] = sha256(&fek_seed);

        let derive_salt8 = |tag: &[u8]| -> [u8; 8] {
            let mut buf = Vec::with_capacity(tag.len() + 48);
            buf.extend_from_slice(tag);
            buf.extend_from_slice(&file_id);
            buf.extend_from_slice(&fek);
            let h = sha256(&buf);
            let mut s = [0u8; 8];
            s.copy_from_slice(&h[..8]);
            s
        };

        let zero_iv = [0u8; 16];

        // Algorithm 8: Compute 48-byte /U and 32-byte /UE
        let u_val_salt = derive_salt8(b"hwp2x-r6-uval");
        let u_key_salt = derive_salt8(b"hwp2x-r6-ukey");
        let u_hash = compute_r6_hash(user_pwd, &u_val_salt, &[]);
        let mut u_entry = Vec::with_capacity(48);
        u_entry.extend_from_slice(&u_hash);
        u_entry.extend_from_slice(&u_val_salt);
        u_entry.extend_from_slice(&u_key_salt);

        let u_inter_key = compute_r6_hash(user_pwd, &u_key_salt, &[]);
        let ue_entry = aes_256_cbc_encrypt_nopad(&u_inter_key, &zero_iv, &fek);

        // Algorithm 9: Compute 48-byte /O and 32-byte /OE (binding all 48 bytes of /U)
        let o_val_salt = derive_salt8(b"hwp2x-r6-oval");
        let o_key_salt = derive_salt8(b"hwp2x-r6-okey");
        let o_hash = compute_r6_hash(owner_pwd, &o_val_salt, &u_entry);
        let mut o_entry = Vec::with_capacity(48);
        o_entry.extend_from_slice(&o_hash);
        o_entry.extend_from_slice(&o_val_salt);
        o_entry.extend_from_slice(&o_key_salt);

        let o_inter_key = compute_r6_hash(owner_pwd, &o_key_salt, &u_entry);
        let oe_entry = aes_256_cbc_encrypt_nopad(&o_inter_key, &zero_iv, &fek);

        // Algorithm 10: Compute 16-byte encrypted /Perms entry (AES-256-ECB = 1-block CBC w/ zero IV)
        let mut perms_plain = [0u8; 16];
        perms_plain[0..4].copy_from_slice(&p_val.to_le_bytes());
        perms_plain[4..8].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        perms_plain[8] = if encrypt_metadata { b'T' } else { b'F' };
        perms_plain[9..12].copy_from_slice(b"adb");
        let perms_pad = derive_salt8(b"hwp2x-r6-perms");
        perms_plain[12..16].copy_from_slice(&perms_pad[..4]);
        let perms_ct = aes_256_cbc_encrypt_nopad(&fek, &zero_iv, &perms_plain);
        let mut perms_entry = [0u8; 16];
        perms_entry.copy_from_slice(&perms_ct[..16]);

        Self {
            revision: PdfEncryptionRevision::R6Aes256,
            file_id,
            file_key: fek.to_vec(),
            p_val,
            o_entry,
            u_entry,
            oe_entry: Some(oe_entry),
            ue_entry: Some(ue_entry),
            perms_entry: Some(perms_entry),
            encrypt_metadata,
        }
    }

    /// Encrypt a raw string or stream payload for indirect object `(obj_num, gen_num)`.
    ///
    /// `item_seq` ensures every distinct string/stream within an object receives a unique,
    /// deterministic 16-byte IV.
    pub fn encrypt_bytes(
        &self,
        obj_num: u32,
        gen_num: u16,
        item_seq: u32,
        plaintext: &[u8],
    ) -> Vec<u8> {
        if plaintext.is_empty() {
            return Vec::new();
        }
        match self.revision {
            PdfEncryptionRevision::R4Aes128 => {
                let obj_key = derive_object_key(&self.file_key, obj_num, gen_num, true);
                let mut key16 = [0u8; 16];
                let n = obj_key.len().min(16);
                key16[..n].copy_from_slice(&obj_key[..n]);
                let iv = self.derive_iv_r4(obj_num, gen_num, item_seq);
                let ct = aes_128_cbc_encrypt_pkcs7(&key16, &iv, plaintext);
                let mut out = Vec::with_capacity(16 + ct.len());
                out.extend_from_slice(&iv);
                out.extend_from_slice(&ct);
                out
            }
            PdfEncryptionRevision::R6Aes256 => {
                let mut key32 = [0u8; 32];
                key32.copy_from_slice(&self.file_key[..32]);
                let iv = self.derive_iv_r6(obj_num, gen_num, item_seq);
                let ct = aes_256_cbc_encrypt_pkcs7(&key32, &iv, plaintext);
                let mut out = Vec::with_capacity(16 + ct.len());
                out.extend_from_slice(&iv);
                out.extend_from_slice(&ct);
                out
            }
        }
    }

    /// Encrypt all strings and stream bodies inside an indirect `PdfObj` in-place.
    pub fn encrypt_object(&self, obj_num: u32, gen_num: u16, obj: &mut PdfObj) {
        let mut seq = 0u32;
        self.encrypt_object_inner(obj_num, gen_num, &mut seq, obj);
    }

    fn encrypt_object_inner(&self, obj_num: u32, gen_num: u16, seq: &mut u32, obj: &mut PdfObj) {
        match obj {
            PdfObj::String(bytes) => {
                *seq = seq.wrapping_add(1);
                *bytes = self.encrypt_bytes(obj_num, gen_num, *seq, bytes);
            }
            PdfObj::Array(items) => {
                for item in items {
                    self.encrypt_object_inner(obj_num, gen_num, seq, item);
                }
            }
            PdfObj::Dict(map) => {
                for val in map.values_mut() {
                    self.encrypt_object_inner(obj_num, gen_num, seq, val);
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
                for val in dict.values_mut() {
                    self.encrypt_object_inner(obj_num, gen_num, seq, val);
                }
                *seq = seq.wrapping_add(1);
                let encrypted = self.encrypt_bytes(obj_num, gen_num, *seq, data);
                dict.insert("Length".to_string(), PdfObj::Int(encrypted.len() as i64));
                *data = encrypted;
            }
            _ => {}
        }
    }

    /// Serialize the PDF `/Encrypt` indirect dictionary object bytes.
    pub fn build_encrypt_dict(&self) -> Vec<u8> {
        let em = if self.encrypt_metadata {
            "true"
        } else {
            "false"
        };
        match self.revision {
            PdfEncryptionRevision::R4Aes128 => format!(
                "<< /Filter /Standard /V 4 /R 4 /Length 128 /P {} /O {} /U {} /EncryptMetadata {em} /CF << /StdCF << /Type /CryptFilter /CFM /AESV2 /AuthEvent /DocOpen /Length 16 >> >> /StmF /StdCF /StrF /StdCF >>",
                self.p_val,
                pdf_hex_string(&self.o_entry),
                pdf_hex_string(&self.u_entry),
            )
            .into_bytes(),
            PdfEncryptionRevision::R6Aes256 => {
                let oe = self.oe_entry.as_deref().unwrap_or(&[]);
                let ue = self.ue_entry.as_deref().unwrap_or(&[]);
                let perms = self.perms_entry.as_ref().map_or(&[][..], |p| &p[..]);
                format!(
                    "<< /Filter /Standard /V 5 /R 6 /Length 256 /P {} /O {} /U {} /OE {} /UE {} /Perms {} /EncryptMetadata {em} /CF << /StdCF << /Type /CryptFilter /CFM /AESV3 /AuthEvent /DocOpen /Length 32 >> >> /StmF /StdCF /StrF /StdCF >>",
                    self.p_val,
                    pdf_hex_string(&self.o_entry),
                    pdf_hex_string(&self.u_entry),
                    pdf_hex_string(oe),
                    pdf_hex_string(ue),
                    pdf_hex_string(perms),
                )
                .into_bytes()
            }
        }
    }

    fn derive_iv_r4(&self, obj_num: u32, gen_num: u16, seq: u32) -> [u8; 16] {
        let mut seed = Vec::with_capacity(40);
        seed.extend_from_slice(b"hwp2x-iv-r4");
        seed.extend_from_slice(&self.file_id);
        seed.extend_from_slice(&obj_num.to_le_bytes());
        seed.extend_from_slice(&gen_num.to_le_bytes());
        seed.extend_from_slice(&seq.to_le_bytes());
        md5(&seed)
    }

    fn derive_iv_r6(&self, obj_num: u32, gen_num: u16, seq: u32) -> [u8; 16] {
        let mut seed = Vec::with_capacity(40);
        seed.extend_from_slice(b"hwp2x-iv-r6");
        seed.extend_from_slice(&self.file_id);
        seed.extend_from_slice(&obj_num.to_le_bytes());
        seed.extend_from_slice(&gen_num.to_le_bytes());
        seed.extend_from_slice(&seq.to_le_bytes());
        let h = sha256(&seed);
        let mut iv = [0u8; 16];
        iv.copy_from_slice(&h[..16]);
        iv
    }
}

/// Encrypt an unencrypted PDF byte buffer with Standard Security R4 (AES-128) or R6 (AES-256).
///
/// Re-serializes every indirect object with encrypted strings/streams, attaches the `/Encrypt`
/// dictionary and deterministic trailer `/ID`, and produces a 100% deterministic encrypted PDF
/// that decrypts cleanly through `crate::pdf_import`.
pub fn encrypt_pdf_bytes(pdf_bytes: &[u8], options: &PdfEncryptionOptions) -> Result<Vec<u8>> {
    let mut doc = PdfDocument::parse(pdf_bytes, &PdfResourceProfile::standard())?;
    let root_ref = doc
        .trailer
        .get("Root")
        .and_then(PdfObj::as_ref)
        .ok_or_else(|| Hwp2xError::InvalidFormat("PDF missing /Root catalog".to_string()))?;
    let info_ref = doc.trailer.get("Info").and_then(PdfObj::as_ref);

    // Reuse existing 16-byte trailer /ID[0] if present, otherwise derive deterministically via MD5.
    let existing_id = doc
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
    let file_id = existing_id.unwrap_or_else(|| md5(pdf_bytes));

    let encryptor = PdfEncryptor::new(options, file_id);

    // Encrypt every indirect object in-place (excluding any XRef / ObjStm objects).
    let ids: Vec<u32> = doc.objects.keys().copied().collect();
    for obj_num in ids {
        let gen_num = doc.generations.get(&obj_num).copied().unwrap_or(0);
        if let Some(obj) = doc.objects.get_mut(&obj_num) {
            if let PdfObj::Stream { dict, .. } = obj
                && matches!(
                    dict.get("Type").and_then(PdfObj::as_name),
                    Some("XRef" | "ObjStm")
                )
            {
                continue;
            }
            encryptor.encrypt_object(obj_num, gen_num, obj);
        }
    }

    let max_id = doc.objects.keys().copied().max().unwrap_or(0);
    let mut writer = PdfObjectWriter::with_capacity(max_id as usize + 2);
    for id in 1..=max_id {
        if let Some(obj) = doc.objects.get(&id) {
            if let PdfObj::Stream { dict, .. } = obj
                && matches!(
                    dict.get("Type").and_then(PdfObj::as_name),
                    Some("XRef" | "ObjStm")
                )
            {
                writer.set_free_slot(id);
            } else {
                writer.set_slot(id, serialize_pdf_obj(obj));
            }
        } else {
            writer.set_free_slot(id);
        }
    }

    let encrypt_id = writer.alloc(encryptor.build_encrypt_dict());
    let mut extra_trailer = BTreeMap::new();
    if let Some((iid, igen)) = info_ref {
        extra_trailer.insert("Info".to_string(), format!("{iid} {igen} R"));
    }
    extra_trailer.insert("Encrypt".to_string(), format!("{encrypt_id} 0 R"));

    let version = match options.revision {
        PdfEncryptionRevision::R4Aes128 => "1.6",
        PdfEncryptionRevision::R6Aes256 => "1.7",
    };

    Ok(writer.finish(version, root_ref.0, Some(file_id), &extra_trailer, true))
}
