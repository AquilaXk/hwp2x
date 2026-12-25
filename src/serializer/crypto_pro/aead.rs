//! Pure-Rust Authenticated Encryption with Associated Data (AEAD):
//! - NIST SP 800-38D **AES-256-GCM** (full pure-Rust FIPS 197 AES-256 key schedule + GCTR +
//!   constant-time GF(2^128) GHASH authentication tag)
//! - RFC 8439 **ChaCha20-Poly1305** (ChaCha20 quarter-round stream cipher + constant-time
//!   5×26-bit limb Poly1305 MAC over $2^{130}-5$)
//!
//! 100% clean-room, WASM-safe, deterministic, constant-time tag verification, zero `unsafe`.

use crate::error::{Hwp2xError, Result};
use crate::serializer::crypto_pro::hashes::ct_eq_fixed;
use serde::{Deserialize, Serialize};

/// AEAD key length in bytes (256 bits) for both AES-256-GCM and ChaCha20-Poly1305.
pub const AEAD_KEY_LEN: usize = 32;

/// Standard AEAD nonce length in bytes (96 bits) for both AES-256-GCM and ChaCha20-Poly1305.
pub const AEAD_NONCE_LEN: usize = 12;

/// AEAD authentication tag length in bytes (128 bits).
pub const AEAD_TAG_LEN: usize = 16;

/// Supported AEAD cipher suites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AeadAlgorithm {
    #[default]
    Aes256Gcm,
    ChaCha20Poly1305,
}

impl AeadAlgorithm {
    /// Stable ASCII identifier used in key-derivation domain separation and wire formats.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Aes256Gcm => "AES-256-GCM",
            Self::ChaCha20Poly1305 => "ChaCha20-Poly1305",
        }
    }

    /// Compact wire-format tag byte.
    pub fn wire_id(self) -> u8 {
        match self {
            Self::Aes256Gcm => 1,
            Self::ChaCha20Poly1305 => 2,
        }
    }

    /// Parse compact wire-format tag byte.
    pub fn from_wire_id(id: u8) -> Result<Self> {
        match id {
            1 => Ok(Self::Aes256Gcm),
            2 => Ok(Self::ChaCha20Poly1305),
            _ => Err(Hwp2xError::InvalidFormat(format!(
                "Unknown AEAD algorithm wire id: {id}"
            ))),
        }
    }
}

/// Seal `plaintext` and authenticate `aad` with the selected [`AeadAlgorithm`].
pub fn aead_seal(
    algorithm: AeadAlgorithm,
    key: &[u8; AEAD_KEY_LEN],
    nonce: &[u8; AEAD_NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> (Vec<u8>, [u8; AEAD_TAG_LEN]) {
    match algorithm {
        AeadAlgorithm::Aes256Gcm => aes256_gcm_seal(key, nonce, aad, plaintext),
        AeadAlgorithm::ChaCha20Poly1305 => chacha20_poly1305_seal(key, nonce, aad, plaintext),
    }
}

/// Verify authentication `tag` in constant time and decrypt `ciphertext` with [`AeadAlgorithm`].
pub fn aead_open(
    algorithm: AeadAlgorithm,
    key: &[u8; AEAD_KEY_LEN],
    nonce: &[u8; AEAD_NONCE_LEN],
    aad: &[u8],
    ciphertext: &[u8],
    tag: &[u8; AEAD_TAG_LEN],
) -> Result<Vec<u8>> {
    match algorithm {
        AeadAlgorithm::Aes256Gcm => aes256_gcm_open(key, nonce, aad, ciphertext, tag),
        AeadAlgorithm::ChaCha20Poly1305 => chacha20_poly1305_open(key, nonce, aad, ciphertext, tag),
    }
}

// ============================================================================
// Pure-Rust FIPS 197 AES-256 Block Cipher & NIST SP 800-38D AES-256-GCM
// ============================================================================

/// FIPS 197 AES SubBytes substitution box.
const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

/// AES-256 key-expansion round constants (`Rcon[1..=7]`).
const AES256_RCON: [u32; 8] = [
    0x0000_0000,
    0x0100_0000,
    0x0200_0000,
    0x0400_0000,
    0x0800_0000,
    0x1000_0000,
    0x2000_0000,
    0x4000_0000,
];

#[inline]
fn xtime(a: u8) -> u8 {
    let hi = (a >> 7) & 1;
    (a << 1) ^ (0x1b_u8.wrapping_mul(hi))
}

#[inline]
fn sub_word(w: u32) -> u32 {
    let b = w.to_be_bytes();
    u32::from_be_bytes([
        AES_SBOX[b[0] as usize],
        AES_SBOX[b[1] as usize],
        AES_SBOX[b[2] as usize],
        AES_SBOX[b[3] as usize],
    ])
}

/// Expanded FIPS 197 AES-256 round keys (15 × 16-byte round keys for 14 rounds).
#[derive(Clone)]
pub struct Aes256KeySchedule {
    round_keys: [[u8; 16]; 15],
}

impl Aes256KeySchedule {
    /// Expand a 256-bit AES key into 15 round keys per FIPS 197 §5.2.
    pub fn new(key: &[u8; 32]) -> Self {
        let mut w = [0u32; 60];
        for (slot, chunk) in w[..8].iter_mut().zip(key.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*chunk);
        }
        for i in 8..60 {
            let mut temp = w[i - 1];
            if i.is_multiple_of(8) {
                temp = sub_word(temp.rotate_left(8)) ^ AES256_RCON[i / 8];
            } else if i % 8 == 4 {
                temp = sub_word(temp);
            }
            w[i] = w[i - 8] ^ temp;
        }

        let mut round_keys = [[0u8; 16]; 15];
        for (rk, words) in round_keys.iter_mut().zip(w.as_chunks::<4>().0) {
            rk[0..4].copy_from_slice(&words[0].to_be_bytes());
            rk[4..8].copy_from_slice(&words[1].to_be_bytes());
            rk[8..12].copy_from_slice(&words[2].to_be_bytes());
            rk[12..16].copy_from_slice(&words[3].to_be_bytes());
        }
        Self { round_keys }
    }

    /// Encrypt a single 16-byte block in place using 14-round AES-256 (FIPS 197 §5.1).
    pub fn encrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s = *block;
        add_round_key(&mut s, &self.round_keys[0]);

        for rk in &self.round_keys[1..14] {
            sub_bytes(&mut s);
            s = shift_rows(s);
            mix_columns(&mut s);
            add_round_key(&mut s, rk);
        }

        sub_bytes(&mut s);
        s = shift_rows(s);
        add_round_key(&mut s, &self.round_keys[14]);
        s
    }
}

#[inline]
fn add_round_key(state: &mut [u8; 16], rk: &[u8; 16]) {
    for (s, &k) in state.iter_mut().zip(rk.iter()) {
        *s ^= k;
    }
}

#[inline]
fn sub_bytes(state: &mut [u8; 16]) {
    for byte in state.iter_mut() {
        *byte = AES_SBOX[*byte as usize];
    }
}

#[inline]
fn shift_rows(s: [u8; 16]) -> [u8; 16] {
    [
        s[0], s[5], s[10], s[15], s[4], s[9], s[14], s[3], s[8], s[13], s[2], s[7], s[12], s[1],
        s[6], s[11],
    ]
}

#[inline]
fn mix_columns(s: &mut [u8; 16]) {
    for col in s.as_chunks_mut::<4>().0 {
        let (a0, a1, a2, a3) = (col[0], col[1], col[2], col[3]);
        let t = a0 ^ a1 ^ a2 ^ a3;
        col[0] = a0 ^ t ^ xtime(a0 ^ a1);
        col[1] = a1 ^ t ^ xtime(a1 ^ a2);
        col[2] = a2 ^ t ^ xtime(a2 ^ a3);
        col[3] = a3 ^ t ^ xtime(a3 ^ a0);
    }
}

/// One-shot pure-Rust FIPS 197 AES-256 single-block encryption.
pub fn aes256_encrypt_block(key: &[u8; 32], block: &[u8; 16]) -> [u8; 16] {
    Aes256KeySchedule::new(key).encrypt_block(block)
}

/// Constant-time GF($2^{128}$) multiplication per NIST SP 800-38D Algorithm 1
/// with irreducible polynomial $x^{128} + x^7 + x^2 + x + 1$.
fn gf128_mul(x: u128, y: u128) -> u128 {
    const R: u128 = 0xe100_0000_0000_0000_0000_0000_0000_0000;
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        let x_bit = (x >> (127 - i)) & 1;
        let x_mask = 0u128.wrapping_sub(x_bit);
        z ^= v & x_mask;

        let lsb = v & 1;
        let r_mask = 0u128.wrapping_sub(lsb);
        v = (v >> 1) ^ (R & r_mask);
    }
    z
}

/// Incremental NIST SP 800-38D GHASH accumulator over GF($2^{128}$).
struct GhashState {
    h: u128,
    y: u128,
}

impl GhashState {
    fn new(h_block: &[u8; 16]) -> Self {
        Self {
            h: u128::from_be_bytes(*h_block),
            y: 0,
        }
    }

    fn update_block(&mut self, block: &[u8; 16]) {
        let x = u128::from_be_bytes(*block);
        self.y = gf128_mul(self.y ^ x, self.h);
    }

    fn update_padded(&mut self, data: &[u8]) {
        let (chunks, rem) = data.as_chunks::<16>();
        for blk in chunks {
            self.update_block(blk);
        }
        if !rem.is_empty() {
            let mut blk = [0u8; 16];
            blk[..rem.len()].copy_from_slice(rem);
            self.update_block(&blk);
        }
    }

    fn finalize(self) -> [u8; 16] {
        self.y.to_be_bytes()
    }
}

#[inline]
fn gcm_inc32(counter_block: &mut [u8; 16]) {
    let ctr = u32::from_be_bytes([
        counter_block[12],
        counter_block[13],
        counter_block[14],
        counter_block[15],
    ])
    .wrapping_add(1);
    counter_block[12..16].copy_from_slice(&ctr.to_be_bytes());
}

fn compute_j0(h: &[u8; 16], iv: &[u8]) -> [u8; 16] {
    if iv.len() == 12 {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        j0
    } else {
        let mut ghash = GhashState::new(h);
        ghash.update_padded(iv);
        let mut len_blk = [0u8; 16];
        let iv_bits = (iv.len() as u64).wrapping_mul(8);
        len_blk[8..16].copy_from_slice(&iv_bits.to_be_bytes());
        ghash.update_block(&len_blk);
        ghash.finalize()
    }
}

fn gcm_ctr_xor(aes: &Aes256KeySchedule, j0: &[u8; 16], input: &[u8]) -> Vec<u8> {
    let mut counter = *j0;
    let mut out = Vec::with_capacity(input.len());
    for chunk in input.chunks(16) {
        gcm_inc32(&mut counter);
        let keystream = aes.encrypt_block(&counter);
        for (&b, &k) in chunk.iter().zip(keystream.iter()) {
            out.push(b ^ k);
        }
    }
    out
}

fn gcm_compute_tag(
    aes: &Aes256KeySchedule,
    h: &[u8; 16],
    j0: &[u8; 16],
    aad: &[u8],
    ciphertext: &[u8],
) -> [u8; 16] {
    let mut ghash = GhashState::new(h);
    ghash.update_padded(aad);
    ghash.update_padded(ciphertext);
    let mut len_blk = [0u8; 16];
    let aad_bits = (aad.len() as u64).wrapping_mul(8);
    let ct_bits = (ciphertext.len() as u64).wrapping_mul(8);
    len_blk[0..8].copy_from_slice(&aad_bits.to_be_bytes());
    len_blk[8..16].copy_from_slice(&ct_bits.to_be_bytes());
    ghash.update_block(&len_blk);

    let s = ghash.finalize();
    let e_j0 = aes.encrypt_block(j0);
    let mut tag = [0u8; 16];
    for (t, (&sb, &eb)) in tag.iter_mut().zip(s.iter().zip(e_j0.iter())) {
        *t = sb ^ eb;
    }
    tag
}

/// Encrypt and authenticate with NIST SP 800-38D **AES-256-GCM** using a standard 96-bit nonce.
pub fn aes256_gcm_seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> (Vec<u8>, [u8; 16]) {
    let aes = Aes256KeySchedule::new(key);
    let h = aes.encrypt_block(&[0u8; 16]);
    let j0 = compute_j0(&h, nonce);
    let ciphertext = gcm_ctr_xor(&aes, &j0, plaintext);
    let tag = gcm_compute_tag(&aes, &h, &j0, aad, &ciphertext);
    (ciphertext, tag)
}

/// Verify authentication tag in constant time and decrypt with NIST SP 800-38D **AES-256-GCM**.
///
/// Plaintext is never returned if authentication fails.
pub fn aes256_gcm_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext: &[u8],
    tag: &[u8; 16],
) -> Result<Vec<u8>> {
    let aes = Aes256KeySchedule::new(key);
    let h = aes.encrypt_block(&[0u8; 16]);
    let j0 = compute_j0(&h, nonce);
    let expected_tag = gcm_compute_tag(&aes, &h, &j0, aad, ciphertext);
    if !ct_eq_fixed(&expected_tag, tag) {
        return Err(Hwp2xError::InvalidFormat(
            "AES-256-GCM authentication tag mismatch".to_string(),
        ));
    }
    Ok(gcm_ctr_xor(&aes, &j0, ciphertext))
}

/// Encrypt and authenticate with NIST SP 800-38D **AES-256-GCM** supporting arbitrary non-empty IVs.
pub fn aes256_gcm_seal_with_iv(
    key: &[u8; 32],
    iv: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<(Vec<u8>, [u8; 16])> {
    if iv.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "AES-256-GCM IV must not be empty".to_string(),
        ));
    }
    let aes = Aes256KeySchedule::new(key);
    let h = aes.encrypt_block(&[0u8; 16]);
    let j0 = compute_j0(&h, iv);
    let ciphertext = gcm_ctr_xor(&aes, &j0, plaintext);
    let tag = gcm_compute_tag(&aes, &h, &j0, aad, &ciphertext);
    Ok((ciphertext, tag))
}

/// Verify authentication tag in constant time and decrypt with NIST SP 800-38D **AES-256-GCM**
/// supporting arbitrary non-empty IVs.
pub fn aes256_gcm_open_with_iv(
    key: &[u8; 32],
    iv: &[u8],
    aad: &[u8],
    ciphertext: &[u8],
    tag: &[u8; 16],
) -> Result<Vec<u8>> {
    if iv.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "AES-256-GCM IV must not be empty".to_string(),
        ));
    }
    let aes = Aes256KeySchedule::new(key);
    let h = aes.encrypt_block(&[0u8; 16]);
    let j0 = compute_j0(&h, iv);
    let expected_tag = gcm_compute_tag(&aes, &h, &j0, aad, ciphertext);
    if !ct_eq_fixed(&expected_tag, tag) {
        return Err(Hwp2xError::InvalidFormat(
            "AES-256-GCM authentication tag mismatch".to_string(),
        ));
    }
    Ok(gcm_ctr_xor(&aes, &j0, ciphertext))
}

// ============================================================================
// Pure-Rust RFC 8439 ChaCha20, Poly1305, and AEAD_CHACHA20_POLY1305
// ============================================================================

/// RFC 8439 ChaCha20 state constants (`"expand 32-byte k"`).
const CHACHA20_CONSTANTS: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

#[inline]
fn chacha_quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);

    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);

    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);

    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

/// Compute one 64-byte RFC 8439 §2.3 ChaCha20 keystream block.
pub fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut initial = [0u32; 16];
    initial[0..4].copy_from_slice(&CHACHA20_CONSTANTS);
    for (slot, chunk) in initial[4..12].iter_mut().zip(key.as_chunks::<4>().0) {
        *slot = u32::from_le_bytes(*chunk);
    }
    initial[12] = counter;
    for (slot, chunk) in initial[13..16].iter_mut().zip(nonce.as_chunks::<4>().0) {
        *slot = u32::from_le_bytes(*chunk);
    }

    let mut working = initial;
    for _ in 0..10 {
        // Column rounds
        chacha_quarter_round(&mut working, 0, 4, 8, 12);
        chacha_quarter_round(&mut working, 1, 5, 9, 13);
        chacha_quarter_round(&mut working, 2, 6, 10, 14);
        chacha_quarter_round(&mut working, 3, 7, 11, 15);
        // Diagonal rounds
        chacha_quarter_round(&mut working, 0, 5, 10, 15);
        chacha_quarter_round(&mut working, 1, 6, 11, 12);
        chacha_quarter_round(&mut working, 2, 7, 8, 13);
        chacha_quarter_round(&mut working, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for ((dst, &w), &init) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(working.iter())
        .zip(initial.iter())
    {
        *dst = w.wrapping_add(init).to_le_bytes();
    }
    out
}

/// Apply RFC 8439 §2.4 ChaCha20 XOR encryption/decryption starting at `initial_counter`.
pub fn chacha20_xor(
    key: &[u8; 32],
    initial_counter: u32,
    nonce: &[u8; 12],
    input: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut counter = initial_counter;
    for chunk in input.chunks(64) {
        let block = chacha20_block(key, counter, nonce);
        for (&b, &k) in chunk.iter().zip(block.iter()) {
            out.push(b ^ k);
        }
        counter = counter.wrapping_add(1);
    }
    out
}

/// Streaming RFC 8439 §2.5 Poly1305 authenticator using constant-time 5×26-bit limbs mod $2^{130}-5$.
pub struct Poly1305 {
    r: [u64; 5],
    s_pre: [u64; 4], // [5*r1, 5*r2, 5*r3, 5*r4]
    pad_s: u128,
    h: [u64; 5],
    buf: [u8; 16],
    buf_len: usize,
}

impl Poly1305 {
    /// Initialize Poly1305 with a 32-byte one-time key `(r || s)` per RFC 8439 §2.5.1.
    pub fn new(one_time_key: &[u8; 32]) -> Self {
        let mut r_bytes = [0u8; 16];
        r_bytes.copy_from_slice(&one_time_key[..16]);
        // RFC 8439 §2.5.1 clamp(r)
        r_bytes[3] &= 15;
        r_bytes[7] &= 15;
        r_bytes[11] &= 15;
        r_bytes[15] &= 15;
        r_bytes[4] &= 252;
        r_bytes[8] &= 252;
        r_bytes[12] &= 252;

        let r_val = u128::from_le_bytes(r_bytes);
        let r0 = (r_val & 0x03ff_ffff) as u64;
        let r1 = ((r_val >> 26) & 0x03ff_ffff) as u64;
        let r2 = ((r_val >> 52) & 0x03ff_ffff) as u64;
        let r3 = ((r_val >> 78) & 0x03ff_ffff) as u64;
        let r4 = ((r_val >> 104) & 0x03ff_ffff) as u64;

        let mut s_bytes = [0u8; 16];
        s_bytes.copy_from_slice(&one_time_key[16..32]);
        let pad_s = u128::from_le_bytes(s_bytes);

        Self {
            r: [r0, r1, r2, r3, r4],
            s_pre: [r1 * 5, r2 * 5, r3 * 5, r4 * 5],
            pad_s,
            h: [0; 5],
            buf: [0; 16],
            buf_len: 0,
        }
    }

    /// Feed incremental message bytes into Poly1305.
    pub fn update(&mut self, mut data: &[u8]) {
        if self.buf_len > 0 {
            let need = 16 - self.buf_len;
            let take = data.len().min(need);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];

            if self.buf_len == 16 {
                let blk = self.buf;
                self.process_block(&blk, 1 << 24);
                self.buf_len = 0;
            }
        }

        let (chunks, rem) = data.as_chunks::<16>();
        for blk in chunks {
            self.process_block(blk, 1 << 24);
        }

        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    fn process_block(&mut self, block: &[u8; 16], hibit: u64) {
        let v = u128::from_le_bytes(*block);
        let h0 = (self.h[0] + (v & 0x03ff_ffff) as u64) as u128;
        let h1 = (self.h[1] + ((v >> 26) & 0x03ff_ffff) as u64) as u128;
        let h2 = (self.h[2] + ((v >> 52) & 0x03ff_ffff) as u64) as u128;
        let h3 = (self.h[3] + ((v >> 78) & 0x03ff_ffff) as u64) as u128;
        let h4 = (self.h[4] + ((v >> 104) & 0x03ff_ffff) as u64 + hibit) as u128;

        let [r0, r1, r2, r3, r4] = [
            self.r[0] as u128,
            self.r[1] as u128,
            self.r[2] as u128,
            self.r[3] as u128,
            self.r[4] as u128,
        ];
        let [s1, s2, s3, s4] = [
            self.s_pre[0] as u128,
            self.s_pre[1] as u128,
            self.s_pre[2] as u128,
            self.s_pre[3] as u128,
        ];

        let d0 = h0 * r0 + h1 * s4 + h2 * s3 + h3 * s2 + h4 * s1;
        let mut d1 = h0 * r1 + h1 * r0 + h2 * s4 + h3 * s3 + h4 * s2;
        let mut d2 = h0 * r2 + h1 * r1 + h2 * r0 + h3 * s4 + h4 * s3;
        let mut d3 = h0 * r3 + h1 * r2 + h2 * r1 + h3 * r0 + h4 * s4;
        let mut d4 = h0 * r4 + h1 * r3 + h2 * r2 + h3 * r1 + h4 * r0;

        let c = d0 >> 26;
        let mut nh0 = (d0 & 0x03ff_ffff) as u64;
        d1 += c;
        let c = d1 >> 26;
        let mut nh1 = (d1 & 0x03ff_ffff) as u64;
        d2 += c;
        let c = d2 >> 26;
        let nh2 = (d2 & 0x03ff_ffff) as u64;
        d3 += c;
        let c = d3 >> 26;
        let nh3 = (d3 & 0x03ff_ffff) as u64;
        d4 += c;
        let c = d4 >> 26;
        let nh4 = (d4 & 0x03ff_ffff) as u64;

        nh0 += (c as u64) * 5;
        let c = nh0 >> 26;
        nh0 &= 0x03ff_ffff;
        nh1 += c;

        self.h = [nh0, nh1, nh2, nh3, nh4];
    }

    /// Finalize and produce the 16-byte Poly1305 authentication tag.
    pub fn finalize(mut self) -> [u8; 16] {
        if self.buf_len > 0 {
            let mut padded = [0u8; 16];
            padded[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
            padded[self.buf_len] = 0x01;
            self.process_block(&padded, 0);
        }

        // Complete carry propagation
        let mut h0 = self.h[0];
        let mut h1 = self.h[1];
        let mut h2 = self.h[2];
        let mut h3 = self.h[3];
        let mut h4 = self.h[4];

        let c = h1 >> 26;
        h1 &= 0x03ff_ffff;
        h2 += c;
        let c = h2 >> 26;
        h2 &= 0x03ff_ffff;
        h3 += c;
        let c = h3 >> 26;
        h3 &= 0x03ff_ffff;
        h4 += c;
        let c = h4 >> 26;
        h4 &= 0x03ff_ffff;
        h0 += c * 5;
        let c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        h1 += c;

        // Constant-time conditional subtraction of p = 2^130 - 5: g = h + 5 - 2^130
        let g0 = h0.wrapping_add(5);
        let c = g0 >> 26;
        let g0 = g0 & 0x03ff_ffff;
        let g1 = h1.wrapping_add(c);
        let c = g1 >> 26;
        let g1 = g1 & 0x03ff_ffff;
        let g2 = h2.wrapping_add(c);
        let c = g2 >> 26;
        let g2 = g2 & 0x03ff_ffff;
        let g3 = h3.wrapping_add(c);
        let c = g3 >> 26;
        let g3 = g3 & 0x03ff_ffff;
        let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);

        let use_g = (g4 >> 63).wrapping_sub(1);
        let keep_h = !use_g;

        h0 = (h0 & keep_h) | (g0 & use_g);
        h1 = (h1 & keep_h) | (g1 & use_g);
        h2 = (h2 & keep_h) | (g2 & use_g);
        h3 = (h3 & keep_h) | (g3 & use_g);
        h4 = (h4 & keep_h) | (g4 & use_g);

        let h_u128 = (h0 as u128)
            .wrapping_add((h1 as u128) << 26)
            .wrapping_add((h2 as u128) << 52)
            .wrapping_add((h3 as u128) << 78)
            .wrapping_add((h4 as u128) << 104);

        h_u128.wrapping_add(self.pad_s).to_le_bytes()
    }
}

/// Compute one-shot RFC 8439 §2.5 Poly1305 authentication tag.
pub fn poly1305_mac(one_time_key: &[u8; 32], message: &[u8]) -> [u8; 16] {
    let mut poly = Poly1305::new(one_time_key);
    poly.update(message);
    poly.finalize()
}

fn poly1305_aead_tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    const ZERO_PAD: [u8; 16] = [0u8; 16];
    let block0 = chacha20_block(key, 0, nonce);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&block0[..32]);

    let mut poly = Poly1305::new(&otk);
    poly.update(aad);
    if !aad.len().is_multiple_of(16) {
        poly.update(&ZERO_PAD[..16 - (aad.len() % 16)]);
    }
    poly.update(ciphertext);
    if !ciphertext.len().is_multiple_of(16) {
        poly.update(&ZERO_PAD[..16 - (ciphertext.len() % 16)]);
    }
    poly.update(&(aad.len() as u64).to_le_bytes());
    poly.update(&(ciphertext.len() as u64).to_le_bytes());
    poly.finalize()
}

/// Encrypt and authenticate with RFC 8439 §2.8 **ChaCha20-Poly1305** AEAD.
pub fn chacha20_poly1305_seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> (Vec<u8>, [u8; 16]) {
    let ciphertext = chacha20_xor(key, 1, nonce, plaintext);
    let tag = poly1305_aead_tag(key, nonce, aad, &ciphertext);
    (ciphertext, tag)
}

/// Verify authentication tag in constant time and decrypt with RFC 8439 §2.8 **ChaCha20-Poly1305**.
///
/// Plaintext is never returned if authentication fails.
pub fn chacha20_poly1305_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext: &[u8],
    tag: &[u8; 16],
) -> Result<Vec<u8>> {
    let expected_tag = poly1305_aead_tag(key, nonce, aad, ciphertext);
    if !ct_eq_fixed(&expected_tag, tag) {
        return Err(Hwp2xError::InvalidFormat(
            "ChaCha20-Poly1305 authentication tag mismatch".to_string(),
        ));
    }
    Ok(chacha20_xor(key, 1, nonce, ciphertext))
}
