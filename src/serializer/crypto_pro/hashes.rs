//! Pure-Rust FIPS 180-4 SHA-384 / SHA-512, RFC 2104/4231 HMAC-SHA384 / HMAC-SHA512,
//! RFC 5869 HKDF-SHA256 / HKDF-SHA384 / HKDF-SHA512, and constant-time comparison.
//!
//! 100% clean-room, WASM-safe, deterministic, and zero `unsafe`.

use crate::error::{Hwp2xError, Result};
use crate::parser::hwp5::crypto::{hmac_sha256, sha256};

/// SHA-512 / SHA-384 compression block size in bytes (1024 bits).
pub const SHA512_BLOCK_SIZE: usize = 128;

/// SHA-256 digest size in bytes.
pub const SHA256_DIGEST_LEN: usize = 32;

/// SHA-384 digest size in bytes.
pub const SHA384_DIGEST_LEN: usize = 48;

/// SHA-512 digest size in bytes.
pub const SHA512_DIGEST_LEN: usize = 64;

/// FIPS 180-4 initial hash values for SHA-512.
const SHA512_IV: [u64; 8] = [
    0x6a09_e667_f3bc_c908,
    0xbb67_ae85_84ca_a73b,
    0x3c6e_f372_fe94_f82b,
    0xa54f_f53a_5f1d_36f1,
    0x510e_527f_ade6_82d1,
    0x9b05_688c_2b3e_6c1f,
    0x1f83_d9ab_fb41_bd6b,
    0x5be0_cd19_137e_2179,
];

/// FIPS 180-4 initial hash values for SHA-384.
const SHA384_IV: [u64; 8] = [
    0xcbbb_9d5d_c105_9ed8,
    0x629a_292a_367c_d507,
    0x9159_015a_3070_dd17,
    0x152f_ecd8_f70e_5939,
    0x6733_2667_ffc0_0b31,
    0x8eb4_4a87_6858_1511,
    0xdb0c_2e0d_64f9_8fa7,
    0x47b5_481d_befa_4fa4,
];

/// FIPS 180-4 80-round constants for SHA-384 and SHA-512 (first 64 bits of the fractional
/// parts of the cube roots of the first 80 prime numbers).
#[allow(clippy::unreadable_literal)]
const SHA512_K: [u64; 80] = [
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

/// Internal SHA-512/384 64-bit compression core shared by [`Sha512Hasher`] and [`Sha384Hasher`].
#[derive(Debug, Clone)]
struct Sha512Core {
    state: [u64; 8],
    block: [u8; SHA512_BLOCK_SIZE],
    block_len: usize,
    total_bits: u128,
}

impl Sha512Core {
    fn new(iv: [u64; 8]) -> Self {
        Self {
            state: iv,
            block: [0u8; SHA512_BLOCK_SIZE],
            block_len: 0,
            total_bits: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u128) << 3);

        if self.block_len > 0 {
            let needed = SHA512_BLOCK_SIZE - self.block_len;
            let take = data.len().min(needed);
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];

            if self.block_len == SHA512_BLOCK_SIZE {
                let blk = self.block;
                compress_sha512_block(&mut self.state, &blk);
                self.block_len = 0;
            }
        }

        let (chunks, rem) = data.as_chunks::<SHA512_BLOCK_SIZE>();
        for blk in chunks {
            compress_sha512_block(&mut self.state, blk);
        }

        if !rem.is_empty() {
            self.block[..rem.len()].copy_from_slice(rem);
            self.block_len = rem.len();
        }
    }

    fn finalize_state(mut self) -> [u64; 8] {
        self.block[self.block_len] = 0x80;
        self.block_len += 1;

        if self.block_len > 112 {
            self.block[self.block_len..SHA512_BLOCK_SIZE].fill(0);
            let blk = self.block;
            compress_sha512_block(&mut self.state, &blk);
            self.block.fill(0);
        } else {
            self.block[self.block_len..112].fill(0);
        }

        self.block[112..SHA512_BLOCK_SIZE].copy_from_slice(&self.total_bits.to_be_bytes());
        let blk = self.block;
        compress_sha512_block(&mut self.state, &blk);
        self.state
    }
}

fn compress_sha512_block(state: &mut [u64; 8], block: &[u8; SHA512_BLOCK_SIZE]) {
    let mut w = [0u64; 80];
    for (slot, chunk) in w[..16].iter_mut().zip(block.as_chunks::<8>().0) {
        *slot = u64::from_be_bytes(*chunk);
    }
    for i in 16..80 {
        let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
        let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (&k_i, &w_i) in SHA512_K.iter().zip(w.iter()) {
        let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(k_i)
            .wrapping_add(w_i);
        let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

/// Streaming FIPS 180-4 SHA-512 hasher.
#[derive(Debug, Clone)]
pub struct Sha512Hasher {
    core: Sha512Core,
}

impl Default for Sha512Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha512Hasher {
    /// Create a new streaming SHA-512 hasher.
    pub fn new() -> Self {
        Self {
            core: Sha512Core::new(SHA512_IV),
        }
    }

    /// Feed incremental input bytes into the hasher.
    pub fn update(&mut self, data: &[u8]) {
        self.core.update(data);
    }

    /// Finalize and return the 64-byte SHA-512 digest.
    pub fn finalize(self) -> [u8; SHA512_DIGEST_LEN] {
        let words = self.core.finalize_state();
        let mut out = [0u8; SHA512_DIGEST_LEN];
        for (dst, &word) in out.as_chunks_mut::<8>().0.iter_mut().zip(words.iter()) {
            *dst = word.to_be_bytes();
        }
        out
    }

    /// Finalize the current digest and reset the hasher to its initial state.
    pub fn finalize_reset(&mut self) -> [u8; SHA512_DIGEST_LEN] {
        let finished = std::mem::take(self);
        finished.finalize()
    }
}

/// Streaming FIPS 180-4 SHA-384 hasher.
#[derive(Debug, Clone)]
pub struct Sha384Hasher {
    core: Sha512Core,
}

impl Default for Sha384Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha384Hasher {
    /// Create a new streaming SHA-384 hasher.
    pub fn new() -> Self {
        Self {
            core: Sha512Core::new(SHA384_IV),
        }
    }

    /// Feed incremental input bytes into the hasher.
    pub fn update(&mut self, data: &[u8]) {
        self.core.update(data);
    }

    /// Finalize and return the 48-byte SHA-384 digest.
    pub fn finalize(self) -> [u8; SHA384_DIGEST_LEN] {
        let words = self.core.finalize_state();
        let mut out = [0u8; SHA384_DIGEST_LEN];
        for (dst, &word) in out.as_chunks_mut::<8>().0.iter_mut().zip(words[..6].iter()) {
            *dst = word.to_be_bytes();
        }
        out
    }

    /// Finalize the current digest and reset the hasher to its initial state.
    pub fn finalize_reset(&mut self) -> [u8; SHA384_DIGEST_LEN] {
        let finished = std::mem::take(self);
        finished.finalize()
    }
}

/// Compute one-shot FIPS 180-4 SHA-512 digest.
pub fn sha512(data: &[u8]) -> [u8; SHA512_DIGEST_LEN] {
    let mut hasher = Sha512Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

/// Compute one-shot FIPS 180-4 SHA-384 digest.
pub fn sha384(data: &[u8]) -> [u8; SHA384_DIGEST_LEN] {
    let mut hasher = Sha384Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

/// Compute one-shot FIPS 180-4 SHA-256 digest (delegating to core clean-room SHA-256).
pub fn sha256_digest(data: &[u8]) -> [u8; SHA256_DIGEST_LEN] {
    sha256(data)
}

/// Compute RFC 2104 / RFC 4231 HMAC-SHA256.
pub fn hmac_sha256_mac(key: &[u8], data: &[u8]) -> [u8; SHA256_DIGEST_LEN] {
    hmac_sha256(key, data)
}

/// Compute RFC 2104 / RFC 4231 HMAC-SHA384 (128-byte block size, 48-byte tag).
pub fn hmac_sha384(key: &[u8], data: &[u8]) -> [u8; SHA384_DIGEST_LEN] {
    let mut k_block = [0u8; SHA512_BLOCK_SIZE];
    if key.len() > SHA512_BLOCK_SIZE {
        let kh = sha384(key);
        k_block[..SHA384_DIGEST_LEN].copy_from_slice(&kh);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0u8; SHA512_BLOCK_SIZE];
    let mut opad = [0u8; SHA512_BLOCK_SIZE];
    for ((ip, op), &kb) in ipad.iter_mut().zip(opad.iter_mut()).zip(k_block.iter()) {
        *ip = kb ^ 0x36;
        *op = kb ^ 0x5c;
    }

    let mut inner = Sha384Hasher::new();
    inner.update(&ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha384Hasher::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize()
}

/// Compute RFC 2104 / RFC 4231 HMAC-SHA512 (128-byte block size, 64-byte tag).
pub fn hmac_sha512(key: &[u8], data: &[u8]) -> [u8; SHA512_DIGEST_LEN] {
    let mut k_block = [0u8; SHA512_BLOCK_SIZE];
    if key.len() > SHA512_BLOCK_SIZE {
        let kh = sha512(key);
        k_block[..SHA512_DIGEST_LEN].copy_from_slice(&kh);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0u8; SHA512_BLOCK_SIZE];
    let mut opad = [0u8; SHA512_BLOCK_SIZE];
    for ((ip, op), &kb) in ipad.iter_mut().zip(opad.iter_mut()).zip(k_block.iter()) {
        *ip = kb ^ 0x36;
        *op = kb ^ 0x5c;
    }

    let mut inner = Sha512Hasher::new();
    inner.update(&ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha512Hasher::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize()
}

/// Constant-time byte-slice equality comparison.
///
/// Returns `false` immediately only when slice lengths differ; when lengths match,
/// inspects every byte without data-dependent branches.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Constant-time equality comparison for fixed-size byte arrays.
pub fn ct_eq_fixed<const N: usize>(a: &[u8; N], b: &[u8; N]) -> bool {
    ct_eq(a.as_slice(), b.as_slice())
}

/// Constant-time verification of an HMAC-SHA256 tag.
pub fn verify_hmac_sha256(key: &[u8], data: &[u8], expected_tag: &[u8]) -> bool {
    let actual = hmac_sha256(key, data);
    ct_eq(&actual, expected_tag)
}

/// Constant-time verification of an HMAC-SHA384 tag.
pub fn verify_hmac_sha384(key: &[u8], data: &[u8], expected_tag: &[u8]) -> bool {
    let actual = hmac_sha384(key, data);
    ct_eq(&actual, expected_tag)
}

/// Constant-time verification of an HMAC-SHA512 tag.
pub fn verify_hmac_sha512(key: &[u8], data: &[u8], expected_tag: &[u8]) -> bool {
    let actual = hmac_sha512(key, data);
    ct_eq(&actual, expected_tag)
}

// ============================================================================
// RFC 5869 HKDF (Extract + Expand) for SHA-256, SHA-384, and SHA-512
// ============================================================================

/// RFC 5869 `HKDF-Extract` using HMAC-SHA256.
///
/// When `salt` is empty, uses a 32-byte all-zero salt per RFC 5869 §2.2.
pub fn hkdf_sha256_extract(salt: &[u8], ikm: &[u8]) -> [u8; SHA256_DIGEST_LEN] {
    if salt.is_empty() {
        let zero_salt = [0u8; SHA256_DIGEST_LEN];
        hmac_sha256(&zero_salt, ikm)
    } else {
        hmac_sha256(salt, ikm)
    }
}

/// RFC 5869 `HKDF-Expand` using HMAC-SHA256 (max `255 * 32 = 8160` bytes).
pub fn hkdf_sha256_expand(
    prk: &[u8; SHA256_DIGEST_LEN],
    info: &[u8],
    okm_len: usize,
) -> Result<Vec<u8>> {
    const MAX_OKM: usize = 255 * SHA256_DIGEST_LEN;
    if okm_len > MAX_OKM {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HKDF-SHA256 requested length {okm_len} exceeds RFC 5869 maximum ({MAX_OKM})"
        )));
    }
    if okm_len == 0 {
        return Ok(Vec::new());
    }
    let blocks = okm_len.div_ceil(SHA256_DIGEST_LEN);
    let mut okm = Vec::with_capacity(blocks * SHA256_DIGEST_LEN);
    let mut prev: Vec<u8> = Vec::new();
    let mut input = Vec::with_capacity(SHA256_DIGEST_LEN + info.len() + 1);

    for counter in 1..=blocks {
        input.clear();
        input.extend_from_slice(&prev);
        input.extend_from_slice(info);
        input.push(counter as u8);
        let t = hmac_sha256(prk, &input);
        okm.extend_from_slice(&t);
        prev.clear();
        prev.extend_from_slice(&t);
    }
    okm.truncate(okm_len);
    Ok(okm)
}

/// One-shot RFC 5869 `HKDF-SHA256` (`extract` followed by `expand`).
pub fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8], okm_len: usize) -> Result<Vec<u8>> {
    let prk = hkdf_sha256_extract(salt, ikm);
    hkdf_sha256_expand(&prk, info, okm_len)
}

/// RFC 5869 `HKDF-Extract` using HMAC-SHA384.
///
/// When `salt` is empty, uses a 48-byte all-zero salt per RFC 5869 §2.2.
pub fn hkdf_sha384_extract(salt: &[u8], ikm: &[u8]) -> [u8; SHA384_DIGEST_LEN] {
    if salt.is_empty() {
        let zero_salt = [0u8; SHA384_DIGEST_LEN];
        hmac_sha384(&zero_salt, ikm)
    } else {
        hmac_sha384(salt, ikm)
    }
}

/// RFC 5869 `HKDF-Expand` using HMAC-SHA384 (max `255 * 48 = 12240` bytes).
pub fn hkdf_sha384_expand(
    prk: &[u8; SHA384_DIGEST_LEN],
    info: &[u8],
    okm_len: usize,
) -> Result<Vec<u8>> {
    const MAX_OKM: usize = 255 * SHA384_DIGEST_LEN;
    if okm_len > MAX_OKM {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HKDF-SHA384 requested length {okm_len} exceeds RFC 5869 maximum ({MAX_OKM})"
        )));
    }
    if okm_len == 0 {
        return Ok(Vec::new());
    }
    let blocks = okm_len.div_ceil(SHA384_DIGEST_LEN);
    let mut okm = Vec::with_capacity(blocks * SHA384_DIGEST_LEN);
    let mut prev: Vec<u8> = Vec::new();
    let mut input = Vec::with_capacity(SHA384_DIGEST_LEN + info.len() + 1);

    for counter in 1..=blocks {
        input.clear();
        input.extend_from_slice(&prev);
        input.extend_from_slice(info);
        input.push(counter as u8);
        let t = hmac_sha384(prk, &input);
        okm.extend_from_slice(&t);
        prev.clear();
        prev.extend_from_slice(&t);
    }
    okm.truncate(okm_len);
    Ok(okm)
}

/// One-shot RFC 5869 `HKDF-SHA384` (`extract` followed by `expand`).
pub fn hkdf_sha384(salt: &[u8], ikm: &[u8], info: &[u8], okm_len: usize) -> Result<Vec<u8>> {
    let prk = hkdf_sha384_extract(salt, ikm);
    hkdf_sha384_expand(&prk, info, okm_len)
}

/// RFC 5869 `HKDF-Extract` using HMAC-SHA512.
///
/// When `salt` is empty, uses a 64-byte all-zero salt per RFC 5869 §2.2.
pub fn hkdf_sha512_extract(salt: &[u8], ikm: &[u8]) -> [u8; SHA512_DIGEST_LEN] {
    if salt.is_empty() {
        let zero_salt = [0u8; SHA512_DIGEST_LEN];
        hmac_sha512(&zero_salt, ikm)
    } else {
        hmac_sha512(salt, ikm)
    }
}

/// RFC 5869 `HKDF-Expand` using HMAC-SHA512 (max `255 * 64 = 16320` bytes).
pub fn hkdf_sha512_expand(
    prk: &[u8; SHA512_DIGEST_LEN],
    info: &[u8],
    okm_len: usize,
) -> Result<Vec<u8>> {
    const MAX_OKM: usize = 255 * SHA512_DIGEST_LEN;
    if okm_len > MAX_OKM {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HKDF-SHA512 requested length {okm_len} exceeds RFC 5869 maximum ({MAX_OKM})"
        )));
    }
    if okm_len == 0 {
        return Ok(Vec::new());
    }
    let blocks = okm_len.div_ceil(SHA512_DIGEST_LEN);
    let mut okm = Vec::with_capacity(blocks * SHA512_DIGEST_LEN);
    let mut prev: Vec<u8> = Vec::new();
    let mut input = Vec::with_capacity(SHA512_DIGEST_LEN + info.len() + 1);

    for counter in 1..=blocks {
        input.clear();
        input.extend_from_slice(&prev);
        input.extend_from_slice(info);
        input.push(counter as u8);
        let t = hmac_sha512(prk, &input);
        okm.extend_from_slice(&t);
        prev.clear();
        prev.extend_from_slice(&t);
    }
    okm.truncate(okm_len);
    Ok(okm)
}

/// One-shot RFC 5869 `HKDF-SHA512` (`extract` followed by `expand`).
pub fn hkdf_sha512(salt: &[u8], ikm: &[u8], info: &[u8], okm_len: usize) -> Result<Vec<u8>> {
    let prk = hkdf_sha512_extract(salt, ikm);
    hkdf_sha512_expand(&prk, info, okm_len)
}

/// Encode raw bytes as lowercase hexadecimal string.
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode a hexadecimal string (case-insensitive) into raw bytes.
pub fn hex_decode(hex: &str) -> Result<Vec<u8>> {
    let s = hex.trim();
    if !s.len().is_multiple_of(2) {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid hex string length: {}",
            s.len()
        )));
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = decode_nibble(pair[0])?;
        let lo = decode_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn decode_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(Hwp2xError::InvalidFormat(format!(
            "Invalid hexadecimal character byte 0x{b:02x}"
        ))),
    }
}
