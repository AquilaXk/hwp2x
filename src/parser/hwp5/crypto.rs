use crate::error::{Hwp2xError, Result};
use crate::parser::hwp5::record::{parse_records, tags, write_record};
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes256};

/// MSVC-compatible linear congruential generator specified by Hancom HWP 5.0
/// for distribution-document (`ViewText`) key unmasking.
struct MsvcLcg {
    state: u32,
}

impl MsvcLcg {
    fn new(seed: u32) -> Self {
        Self { state: seed }
    }

    fn next_rand(&mut self) -> u32 {
        self.state = self.state.wrapping_mul(214_013).wrapping_add(2_531_011);
        (self.state >> 16) & 0x7FFF
    }
}

/// Derive the 16-byte AES-128 key from a 256-byte `DISTRIBUTE_DOC_DATA` record payload.
pub fn derive_distribution_key(dist_data: &[u8]) -> Result<[u8; 16]> {
    if dist_data.len() < 256 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "DISTRIBUTE_DOC_DATA payload too short: {} bytes",
            dist_data.len()
        )));
    }
    let seed = u32::from_le_bytes([dist_data[0], dist_data[1], dist_data[2], dist_data[3]]);
    let mut rng = MsvcLcg::new(seed);
    let mut unmasked = [0u8; 256];
    unmasked[..4].copy_from_slice(&dist_data[..4]);

    let mut mask_val = 0u8;
    let mut repeat = 0usize;
    for pos in 0..256 {
        if repeat == 0 {
            mask_val = (rng.next_rand() & 0xFF) as u8;
            repeat = ((rng.next_rand() & 0x0F) as usize) + 1;
        }
        if pos >= 4 {
            unmasked[pos] = dist_data[pos] ^ mask_val;
        }
        repeat -= 1;
    }

    let key_offset = 4 + ((seed & 0x0F) as usize);
    let mut key = [0u8; 16];
    key.copy_from_slice(&unmasked[key_offset..key_offset + 16]);
    Ok(key)
}

/// Decrypt a `/ViewText/Section*` distribution stream into the raw (possibly deflate-compressed) section payload.
pub fn decrypt_distribution_stream(raw: &[u8]) -> Result<Vec<u8>> {
    // First record in ViewText stream is DISTRIBUTE_DOC_DATA (tag 28, 256 bytes).
    if raw.len() < 4 {
        return Err(Hwp2xError::InvalidFormat(
            "ViewText stream too short".to_string(),
        ));
    }
    let recs = parse_records(&raw[..raw.len().min(264)])?;
    let first = recs.first().ok_or_else(|| {
        Hwp2xError::InvalidFormat("Missing DISTRIBUTE_DOC_DATA record in ViewText".to_string())
    })?;
    if first.tag_id != tags::DISTRIBUTE_DOC_DATA || first.data.len() < 256 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Unexpected ViewText header record tag {} (len {})",
            first.tag_id,
            first.data.len()
        )));
    }
    let key = derive_distribution_key(&first.data)?;
    let cipher = Aes128::new_from_slice(&key)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid AES-128 key: {e}")))?;

    let header_bytes = 4 + first.data.len();
    let encrypted = &raw[header_bytes..];
    let block_count = encrypted.len() / 16;
    let mut out = Vec::with_capacity(block_count * 16);
    for chunk in encrypted.chunks_exact(16) {
        let mut arr = [0u8; 16];
        arr.copy_from_slice(chunk);
        let mut block = aes::Block::from(arr);
        cipher.decrypt_block(&mut block);
        out.extend_from_slice(&block);
    }
    Ok(out)
}

/// Encrypt a (possibly compressed) section payload into a spec-compliant `/ViewText/Section*` distribution stream.
pub fn encrypt_distribution_stream(payload: &[u8], seed: u32, key: [u8; 16]) -> Result<Vec<u8>> {
    let mut plain_dist = [0u8; 256];
    plain_dist[0..4].copy_from_slice(&seed.to_le_bytes());
    let key_offset = 4 + ((seed & 0x0F) as usize);
    plain_dist[key_offset..key_offset + 16].copy_from_slice(&key);

    // Apply XOR mask with MSVC LCG (HWP 5.0 spec advances LCG from byte 0, XORs bytes 4..256)
    let mut rng = MsvcLcg::new(seed);
    let mut masked = plain_dist;
    let mut mask_val = 0u8;
    let mut repeat = 0usize;
    for pos in 0..256 {
        if repeat == 0 {
            mask_val = (rng.next_rand() & 0xFF) as u8;
            repeat = ((rng.next_rand() & 0x0F) as usize) + 1;
        }
        if pos >= 4 {
            masked[pos] = plain_dist[pos] ^ mask_val;
        }
        repeat -= 1;
    }

    let mut out = Vec::new();
    write_record(&mut out, tags::DISTRIBUTE_DOC_DATA, 0, &masked);

    let cipher = Aes128::new_from_slice(&key)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid AES-128 key: {e}")))?;
    let pad_len = (16 - (payload.len() % 16)) % 16;
    let mut padded = payload.to_vec();
    padded.resize(payload.len() + pad_len, 0u8);

    for chunk in padded.as_chunks::<16>().0 {
        let mut block = aes::Block::from(*chunk);
        cipher.encrypt_block(&mut block);
        out.extend_from_slice(&block);
    }
    Ok(out)
}

// ============================================================================
// Pure-Rust SHA-1, SHA-256, HMAC, PBKDF2 & AES-CBC-PKCS7
// ============================================================================

/// Compute SHA-1 digest (FIPS 180-4 / RFC 3174).
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0x00);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6_u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Compute SHA-256 digest (FIPS 180-4).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0x00);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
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
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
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
    for (i, &val) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&val.to_be_bytes());
    }
    out
}

/// Compute HMAC-SHA1 (RFC 2104).
pub fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let h = sha1(key);
        k_block[..20].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = Vec::with_capacity(64 + data.len());
    for &b in &k_block {
        ipad.push(b ^ 0x36);
    }
    ipad.extend_from_slice(data);
    let inner = sha1(&ipad);

    let mut opad = [0u8; 64 + 20];
    for (i, &b) in k_block.iter().enumerate() {
        opad[i] = b ^ 0x5c;
    }
    opad[64..].copy_from_slice(&inner);
    sha1(&opad)
}

/// Compute HMAC-SHA256 (RFC 2104 / RFC 4231).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let h = sha256(key);
        k_block[..32].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = Vec::with_capacity(64 + data.len());
    for &b in &k_block {
        ipad.push(b ^ 0x36);
    }
    ipad.extend_from_slice(data);
    let inner = sha256(&ipad);

    let mut opad = [0u8; 64 + 32];
    for (i, &b) in k_block.iter().enumerate() {
        opad[i] = b ^ 0x5c;
    }
    opad[64..].copy_from_slice(&inner);
    sha256(&opad)
}

/// Derive a key of `dk_len` bytes via PBKDF2-HMAC-SHA1 (RFC 8018).
pub fn pbkdf2_hmac_sha1(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    if dk_len == 0 {
        return Vec::new();
    }
    let iters = iterations.max(1);
    let block_count = dk_len.div_ceil(20);
    let mut out = Vec::with_capacity(block_count * 20);
    let mut salt_block = Vec::with_capacity(salt.len() + 4);
    salt_block.extend_from_slice(salt);
    salt_block.extend_from_slice(&[0u8; 4]);

    for block_idx in 1..=block_count {
        let idx_bytes = (block_idx as u32).to_be_bytes();
        salt_block[salt.len()..].copy_from_slice(&idx_bytes);
        let mut u = hmac_sha1(password, &salt_block);
        let mut t = u;
        for _ in 1..iters {
            u = hmac_sha1(password, &u);
            for (tb, ub) in t.iter_mut().zip(u.iter()) {
                *tb ^= *ub;
            }
        }
        out.extend_from_slice(&t);
    }
    out.truncate(dk_len);
    out
}

/// Derive a key of `dk_len` bytes via PBKDF2-HMAC-SHA256 (RFC 8018).
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    if dk_len == 0 {
        return Vec::new();
    }
    let iters = iterations.max(1);
    let block_count = dk_len.div_ceil(32);
    let mut out = Vec::with_capacity(block_count * 32);
    let mut salt_block = Vec::with_capacity(salt.len() + 4);
    salt_block.extend_from_slice(salt);
    salt_block.extend_from_slice(&[0u8; 4]);

    for block_idx in 1..=block_count {
        let idx_bytes = (block_idx as u32).to_be_bytes();
        salt_block[salt.len()..].copy_from_slice(&idx_bytes);
        let mut u = hmac_sha256(password, &salt_block);
        let mut t = u;
        for _ in 1..iters {
            u = hmac_sha256(password, &u);
            for (tb, ub) in t.iter_mut().zip(u.iter()) {
                *tb ^= *ub;
            }
        }
        out.extend_from_slice(&t);
    }
    out.truncate(dk_len);
    out
}

/// Derive a 16-byte AES-128 key from a password and salt using PBKDF2-HMAC-SHA256.
pub fn derive_password_key_sha256(password: &str, salt: &[u8], iterations: u32) -> [u8; 16] {
    let dk = pbkdf2_hmac_sha256(password.as_bytes(), salt, iterations, 16);
    let mut key = [0u8; 16];
    key.copy_from_slice(&dk[..16]);
    key
}

/// Derive a 32-byte AES-256 key from a password and salt using PBKDF2-HMAC-SHA256.
pub fn derive_password_key_sha256_256(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let dk = pbkdf2_hmac_sha256(password.as_bytes(), salt, iterations, 32);
    let mut key = [0u8; 32];
    key.copy_from_slice(&dk[..32]);
    key
}

/// Encrypt plaintext using AES-128-CBC with PKCS#7 padding (RFC 5652 / NIST SP 800-38A).
pub fn encrypt_aes128_cbc_pkcs7(
    plaintext: &[u8],
    key: &[u8; 16],
    iv: &[u8; 16],
) -> Result<Vec<u8>> {
    let cipher = Aes128::new_from_slice(key)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid AES-128 key: {e}")))?;
    let pad_len = 16 - (plaintext.len() % 16);
    let mut padded = Vec::with_capacity(plaintext.len() + pad_len);
    padded.extend_from_slice(plaintext);
    padded.resize(plaintext.len() + pad_len, pad_len as u8);

    let mut out = Vec::with_capacity(padded.len());
    let mut prev = *iv;
    for chunk in padded.as_chunks::<16>().0 {
        let mut block_bytes = *chunk;
        for (b, p) in block_bytes.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        let mut block = aes::Block::from(block_bytes);
        cipher.encrypt_block(&mut block);
        prev.copy_from_slice(&block);
        out.extend_from_slice(&block);
    }
    Ok(out)
}

/// Decrypt AES-128-CBC ciphertext without stripping padding.
pub fn decrypt_aes128_cbc_raw(ciphertext: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Result<Vec<u8>> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid AES-128-CBC ciphertext length: {} (must be a non-zero multiple of 16)",
            ciphertext.len()
        )));
    }
    let cipher = Aes128::new_from_slice(key)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid AES-128 key: {e}")))?;

    let mut out = Vec::with_capacity(ciphertext.len());
    let mut prev = *iv;
    for chunk in ciphertext.as_chunks::<16>().0 {
        let mut block = aes::Block::from(*chunk);
        cipher.decrypt_block(&mut block);
        for (b, p) in block.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        out.extend_from_slice(&block);
        prev = *chunk;
    }
    Ok(out)
}

/// Decrypt AES-128-CBC ciphertext and validate/strip PKCS#7 padding.
pub fn decrypt_aes128_cbc_pkcs7(
    ciphertext: &[u8],
    key: &[u8; 16],
    iv: &[u8; 16],
) -> Result<Vec<u8>> {
    let mut out = decrypt_aes128_cbc_raw(ciphertext, key, iv)?;
    strip_pkcs7_padding(&mut out)?;
    Ok(out)
}

/// Encrypt plaintext using AES-256-CBC with PKCS#7 padding.
pub fn encrypt_aes256_cbc_pkcs7(
    plaintext: &[u8],
    key: &[u8; 32],
    iv: &[u8; 16],
) -> Result<Vec<u8>> {
    let cipher = Aes256::new_from_slice(key)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid AES-256 key: {e}")))?;
    let pad_len = 16 - (plaintext.len() % 16);
    let mut padded = Vec::with_capacity(plaintext.len() + pad_len);
    padded.extend_from_slice(plaintext);
    padded.resize(plaintext.len() + pad_len, pad_len as u8);

    let mut out = Vec::with_capacity(padded.len());
    let mut prev = *iv;
    for chunk in padded.as_chunks::<16>().0 {
        let mut block_bytes = *chunk;
        for (b, p) in block_bytes.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        let mut block = aes::Block::from(block_bytes);
        cipher.encrypt_block(&mut block);
        prev.copy_from_slice(&block);
        out.extend_from_slice(&block);
    }
    Ok(out)
}

/// Decrypt AES-256-CBC ciphertext without stripping padding.
pub fn decrypt_aes256_cbc_raw(ciphertext: &[u8], key: &[u8; 32], iv: &[u8; 16]) -> Result<Vec<u8>> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid AES-256-CBC ciphertext length: {} (must be a non-zero multiple of 16)",
            ciphertext.len()
        )));
    }
    let cipher = Aes256::new_from_slice(key)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid AES-256 key: {e}")))?;

    let mut out = Vec::with_capacity(ciphertext.len());
    let mut prev = *iv;
    for chunk in ciphertext.as_chunks::<16>().0 {
        let mut block = aes::Block::from(*chunk);
        cipher.decrypt_block(&mut block);
        for (b, p) in block.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        out.extend_from_slice(&block);
        prev = *chunk;
    }
    Ok(out)
}

/// Decrypt AES-256-CBC ciphertext and validate/strip PKCS#7 padding.
pub fn decrypt_aes256_cbc_pkcs7(
    ciphertext: &[u8],
    key: &[u8; 32],
    iv: &[u8; 16],
) -> Result<Vec<u8>> {
    let mut out = decrypt_aes256_cbc_raw(ciphertext, key, iv)?;
    strip_pkcs7_padding(&mut out)?;
    Ok(out)
}

fn strip_pkcs7_padding(buf: &mut Vec<u8>) -> Result<()> {
    let pad = *buf.last().ok_or_else(|| {
        Hwp2xError::InvalidFormat("Empty decrypted buffer for PKCS#7 unpadding".to_string())
    })? as usize;
    if pad == 0 || pad > 16 || pad > buf.len() {
        return Err(Hwp2xError::InvalidFormat(
            "Invalid PKCS#7 padding (wrong password or corrupted ciphertext)".to_string(),
        ));
    }
    let mut diff = 0u8;
    for &b in &buf[buf.len() - pad..] {
        diff |= b ^ (pad as u8);
    }
    if diff != 0 {
        return Err(Hwp2xError::InvalidFormat(
            "Invalid PKCS#7 padding bytes (wrong password or corrupted ciphertext)".to_string(),
        ));
    }
    buf.truncate(buf.len() - pad);
    Ok(())
}

/// Active HWP 5.0 stream cipher context for password-encrypted documents.
#[derive(Debug, Clone)]
pub enum Hwp5StreamCipher {
    Aes128Cbc { key: [u8; 16], iv: [u8; 16] },
    Aes256Cbc { key: [u8; 32], iv: [u8; 16] },
}

impl Hwp5StreamCipher {
    pub fn decrypt_stream(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        match self {
            Self::Aes128Cbc { key, iv } => decrypt_aes128_cbc_pkcs7(ciphertext, key, iv),
            Self::Aes256Cbc { key, iv } => decrypt_aes256_cbc_pkcs7(ciphertext, key, iv),
        }
    }

    pub fn encrypt_stream(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        match self {
            Self::Aes128Cbc { key, iv } => encrypt_aes128_cbc_pkcs7(plaintext, key, iv),
            Self::Aes256Cbc { key, iv } => encrypt_aes256_cbc_pkcs7(plaintext, key, iv),
        }
    }
}

/// Hash algorithm selector for HWP 5.0 `EncryptVersion = 4` key derivation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncryptV4Hash {
    Sha1,
    Sha256,
}

/// Parsed HWP 5.0 `EncryptVersion = 4` encryption parameter & password-verifier block.
///
/// Layout (68+ bytes inside `FileHeader[48..]` or `/EncryptionInfo` stream):
/// - `[0..4]`: iterations (`u32` LE)
/// - `[4..8]`: cipher_bits (`u32` LE: `128` or `256`)
/// - `[8..12]`: hash_alg (`u32` LE: `0` = SHA-256, `1` = SHA-1)
/// - `[12..28]`: 16-byte salt
/// - `[28..44]`: 16-byte IV
/// - `[44..76]`: 32-byte verifier (`SHA-256(derived_key || salt)`) for SHA-256 or 20-byte verifier for SHA-1
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptV4Params {
    pub iterations: u32,
    pub key_bits: u32,
    pub hash: EncryptV4Hash,
    pub salt: [u8; 16],
    pub iv: [u8; 16],
    pub verifier: Vec<u8>,
}

/// Default maximum PBKDF2 iteration count accepted for HWP 5.0 `EncryptVersion = 4` headers.
pub const DEFAULT_MAX_PBKDF2_ITERATIONS: u32 = 1_000_000;

impl EncryptV4Params {
    /// Encode `EncryptV4Params` into a canonical binary block (76 bytes for SHA-256, 64 for SHA-1).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(44 + self.verifier.len());
        out.extend_from_slice(&self.iterations.to_le_bytes());
        out.extend_from_slice(&self.key_bits.to_le_bytes());
        let hash_code: u32 = match self.hash {
            EncryptV4Hash::Sha256 => 0,
            EncryptV4Hash::Sha1 => 1,
        };
        out.extend_from_slice(&hash_code.to_le_bytes());
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&self.iv);
        out.extend_from_slice(&self.verifier);
        out
    }

    /// Parse `EncryptV4Params` from raw parameter block bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 64 {
            return None;
        }
        let iterations = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let key_bits = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let hash_code = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if key_bits != 128 && key_bits != 256 {
            return None;
        }
        let hash = match hash_code {
            0 => EncryptV4Hash::Sha256,
            1 => EncryptV4Hash::Sha1,
            _ => return None,
        };
        let mut salt = [0u8; 16];
        salt.copy_from_slice(&bytes[12..28]);
        let mut iv = [0u8; 16];
        iv.copy_from_slice(&bytes[28..44]);
        let vlen = match hash {
            EncryptV4Hash::Sha256 => 32,
            EncryptV4Hash::Sha1 => 20,
        };
        if bytes.len() < 44 + vlen {
            return None;
        }
        let verifier = bytes[44..44 + vlen].to_vec();
        if salt == [0u8; 16] && iv == [0u8; 16] && verifier.iter().all(|&b| b == 0) {
            return None;
        }
        Some(Self {
            iterations: iterations.max(1),
            key_bits,
            hash,
            salt,
            iv,
            verifier,
        })
    }

    /// Build fresh `EncryptV4Params` and matching [`Hwp5StreamCipher`] from a UTF-16LE password.
    pub fn create(
        password: &str,
        salt: [u8; 16],
        iv: [u8; 16],
        iterations: u32,
        key_bits: u32,
        hash: EncryptV4Hash,
    ) -> Result<(Self, Hwp5StreamCipher)> {
        if iterations > DEFAULT_MAX_PBKDF2_ITERATIONS {
            return Err(Hwp2xError::LimitExceeded(format!(
                "HWP 5.0 PBKDF2 iteration count ({iterations}) exceeds maximum allowed limit ({DEFAULT_MAX_PBKDF2_ITERATIONS})"
            )));
        }
        let dk_len = if key_bits == 256 { 32 } else { 16 };
        let dk = derive_encrypt_v4_key(password, &salt, iterations, dk_len, hash);
        let verifier = compute_encrypt_v4_verifier(&dk, &salt, hash);
        let cipher = if dk_len == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&dk[..32]);
            Hwp5StreamCipher::Aes256Cbc { key, iv }
        } else {
            let mut key = [0u8; 16];
            key.copy_from_slice(&dk[..16]);
            Hwp5StreamCipher::Aes128Cbc { key, iv }
        };
        Ok((
            Self {
                iterations: iterations.max(1),
                key_bits: if dk_len == 32 { 256 } else { 128 },
                hash,
                salt,
                iv,
                verifier,
            },
            cipher,
        ))
    }

    /// Verify `password` against the stored verifier and return the stream cipher
    /// using [`DEFAULT_MAX_PBKDF2_ITERATIONS`].
    ///
    /// Returns explicit `WrongPassword` error on verification mismatch and `LimitExceeded`
    /// if the header's PBKDF2 iteration count exceeds the cap.
    pub fn unlock(&self, password: &str) -> Result<Hwp5StreamCipher> {
        self.unlock_with_max_iterations(password, DEFAULT_MAX_PBKDF2_ITERATIONS)
    }

    /// Verify `password` against the stored verifier with a configurable PBKDF2 iteration ceiling.
    pub fn unlock_with_max_iterations(
        &self,
        password: &str,
        max_iterations: u32,
    ) -> Result<Hwp5StreamCipher> {
        if self.iterations > max_iterations {
            return Err(Hwp2xError::LimitExceeded(format!(
                "HWP 5.0 PBKDF2 iteration count ({}) exceeds maximum allowed limit ({max_iterations})",
                self.iterations
            )));
        }
        let dk_len = if self.key_bits == 256 { 32 } else { 16 };
        let dk = derive_encrypt_v4_key(password, &self.salt, self.iterations, dk_len, self.hash);
        let actual = compute_encrypt_v4_verifier(&dk, &self.salt, self.hash);
        // Constant-time comparison
        let mut diff = 0u8;
        if actual.len() != self.verifier.len() {
            diff = 1;
        } else {
            for (&a, &b) in actual.iter().zip(self.verifier.iter()) {
                diff |= a ^ b;
            }
        }
        if diff != 0 {
            return Err(Hwp2xError::InvalidFormat(
                "WrongPassword: HWP 5.0 EncryptVersion=4 password verification failed".to_string(),
            ));
        }
        if dk_len == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&dk[..32]);
            Ok(Hwp5StreamCipher::Aes256Cbc { key, iv: self.iv })
        } else {
            let mut key = [0u8; 16];
            key.copy_from_slice(&dk[..16]);
            Ok(Hwp5StreamCipher::Aes128Cbc { key, iv: self.iv })
        }
    }
}

/// Derive HWP 5.0 `EncryptVersion = 4` key bytes from UTF-16LE password bytes using PBKDF2.
pub fn derive_encrypt_v4_key(
    password: &str,
    salt: &[u8],
    iterations: u32,
    dk_len: usize,
    hash: EncryptV4Hash,
) -> Vec<u8> {
    let pw_utf16 = crate::parser::hwp5::record::encode_utf16le(password);
    match hash {
        EncryptV4Hash::Sha256 => pbkdf2_hmac_sha256(&pw_utf16, salt, iterations, dk_len),
        EncryptV4Hash::Sha1 => pbkdf2_hmac_sha1(&pw_utf16, salt, iterations, dk_len),
    }
}

/// Compute `EncryptVersion = 4` password verification digest over `(derived_key || salt)`.
pub fn compute_encrypt_v4_verifier(dk: &[u8], salt: &[u8], hash: EncryptV4Hash) -> Vec<u8> {
    let mut input = Vec::with_capacity(dk.len() + salt.len());
    input.extend_from_slice(dk);
    input.extend_from_slice(salt);
    match hash {
        EncryptV4Hash::Sha256 => sha256(&input).to_vec(),
        EncryptV4Hash::Sha1 => sha1(&input).to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha1_nist_vectors() {
        assert_eq!(
            to_hex(&sha1(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            to_hex(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            to_hex(&sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn sha256_nist_vectors() {
        assert_eq!(
            to_hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            to_hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            to_hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn hmac_rfc_vectors() {
        // RFC 2202 test case 2 (HMAC-SHA1)
        assert_eq!(
            to_hex(&hmac_sha1(b"Jefe", b"what do ya want for nothing?")),
            "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
        // RFC 4231 test case 2 (HMAC-SHA256)
        assert_eq!(
            to_hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Long key (> 64 bytes)
        let long_key = vec![0xaa; 131];
        assert_eq!(
            to_hex(&hmac_sha256(
                &long_key,
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn pbkdf2_rfc6070_and_sha256_vectors() {
        // RFC 6070 PBKDF2-HMAC-SHA1 (c = 1, 2)
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha1(b"password", b"salt", 1, 20)),
            "0c60c80f961f0e71f3a9b524af6012062fe037a6"
        );
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha1(b"password", b"salt", 2, 20)),
            "ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957"
        );
        // Standard PBKDF2-HMAC-SHA256 vector (password="password", salt="salt", c=1, dkLen=32)
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha256(b"password", b"salt", 1, 32)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        // derive_password_key_sha256 returns the first 16 bytes
        assert_eq!(
            to_hex(&derive_password_key_sha256("password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837"
        );
    }

    #[test]
    fn aes128_and_aes256_cbc_pkcs7_roundtrip_and_tamper_detection() {
        let key128 = derive_password_key_sha256("secret-hwp-pass", b"hwp5-salt-2026", 128);
        let key256 = derive_password_key_sha256_256("secret-hwp-pass", b"hwp5-salt-2026", 128);
        let iv = *b"0123456789ABCDEF";

        for payload in [
            &b""[..],
            &b"A"[..],
            &b"15-byte-payload"[..],
            &b"16-byte-exact-!!"[..],
            "한글 암호화 테스트 HWP 5.0 AES-CBC 스트림 데이터!".as_bytes(),
        ] {
            let ct128 = encrypt_aes128_cbc_pkcs7(payload, &key128, &iv).unwrap();
            assert_eq!(ct128.len() % 16, 0);
            assert!(ct128.len() > payload.len());
            let pt128 = decrypt_aes128_cbc_pkcs7(&ct128, &key128, &iv).unwrap();
            assert_eq!(pt128, payload);

            let ct256 = encrypt_aes256_cbc_pkcs7(payload, &key256, &iv).unwrap();
            let pt256 = decrypt_aes256_cbc_pkcs7(&ct256, &key256, &iv).unwrap();
            assert_eq!(pt256, payload);
        }

        // Wrong password key must fail PKCS#7 validation
        let ct = encrypt_aes128_cbc_pkcs7(b"classified document body", &key128, &iv).unwrap();
        let wrong_key = derive_password_key_sha256("wrong-pass", b"hwp5-salt-2026", 128);
        assert!(decrypt_aes128_cbc_pkcs7(&ct, &wrong_key, &iv).is_err());

        // Non-block-aligned ciphertext must fail
        assert!(decrypt_aes128_cbc_pkcs7(&ct[..ct.len() - 1], &key128, &iv).is_err());
        assert!(decrypt_aes128_cbc_pkcs7(&[], &key128, &iv).is_err());
    }

    #[test]
    fn distribution_stream_roundtrip() {
        let key = [0x11u8; 16];
        let payload = b"Sample section payload 1234567890";
        let encrypted = encrypt_distribution_stream(payload, 0x1234_5678, key).unwrap();
        let decrypted = decrypt_distribution_stream(&encrypted).unwrap();
        assert!(decrypted.starts_with(payload));
    }

    #[test]
    fn distribution_key_derivation_advances_lcg_from_byte_zero() {
        // Verify spec-compliant HWP 5.0 ViewText LCG unmasking starts advancing at i=0
        // (matching real-world ViewText files) while XORing bytes 4..256.
        let seed: u32 = 0x675b_87e5;
        let expected_key: [u8; 16] = [
            0x45, 0x00, 0x35, 0x00, 0x33, 0x00, 0x37, 0x00, 0x34, 0x00, 0x31, 0x00, 0x44, 0x00,
            0x38, 0x00,
        ];
        let mut plain = [0u8; 256];
        plain[0..4].copy_from_slice(&seed.to_le_bytes());
        let key_off = 4 + ((seed & 0x0F) as usize);
        plain[key_off..key_off + 16].copy_from_slice(&expected_key);

        let mut rng = MsvcLcg::new(seed);
        let mut masked = plain;
        let mut val = 0u8;
        let mut rep = 0usize;
        for (pos, byte) in masked.iter_mut().enumerate() {
            if rep == 0 {
                val = (rng.next_rand() & 0xFF) as u8;
                rep = ((rng.next_rand() & 0x0F) as usize) + 1;
            }
            if pos >= 4 {
                *byte ^= val;
            }
            rep -= 1;
        }
        let derived = derive_distribution_key(&masked).expect("derive distribution key");
        assert_eq!(derived, expected_key);
    }
}
