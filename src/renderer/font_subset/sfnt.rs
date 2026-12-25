//! SFNT / TrueType Collection (`.ttf` / `.ttc`) binary parser, SHA-256 tagger,
//! and 4-byte-aligned table directory serializer.

use std::collections::BTreeMap;

/// Maximum accepted font binary size (64 MiB preflight guard).
pub const MAX_FONT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum accepted SFNT table directory count.
pub const MAX_SFNT_TABLES: usize = 64;
/// TrueType `head.checkSumAdjustment` magic constant.
pub const SFNT_CHECKSUM_MAGIC: u32 = 0xB1B0_AFBA;

/// SFNT flavor / container classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SfntFlavor {
    /// Standard TrueType outlines (`0x00010000` or `true`).
    TrueType,
    /// OpenType CFF outlines (`OTTO`).
    OpenTypeCff,
    /// Unknown / unsupported SFNT tag.
    Unknown(u32),
}

/// Errors produced by TrueType SFNT parsing and subsetting.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubsetError {
    #[error("input font exceeds 64 MiB safety limit ({0} bytes)")]
    FontTooLarge(usize),
    #[error("truncated or malformed SFNT header")]
    TruncatedHeader,
    #[error("TrueType collection face index {face_index} out of bounds (num_fonts={num_fonts})")]
    FaceIndexOutOfBounds { face_index: u32, num_fonts: u32 },
    #[error("unsupported SFNT flavor 0x{0:08X} (CFF/OTTO fonts require outline or CFF fallback)")]
    UnsupportedFlavor(u32),
    #[error("invalid SFNT table count {0}")]
    InvalidTableCount(u16),
    #[error("missing required TrueType table '{0}'")]
    MissingTable(&'static str),
    #[error("malformed or truncated '{0}' table")]
    MalformedTable(&'static str),
    #[error("font contains zero glyphs")]
    EmptyGlyphSet,
    #[error("font license forbids embedding (OS/2 fsType=0x{0:04X})")]
    RestrictedLicense(u16),
    #[error("subset glyph count exceeds 65,535")]
    TooManyGlyphs,
}

/// Raw parsed table slices for a single TrueType face extracted from a `.ttf` or `.ttc`.
#[derive(Debug, Clone)]
pub struct SfntFace<'a> {
    pub raw_bytes: &'a [u8],
    pub flavor: SfntFlavor,
    pub tables: BTreeMap<[u8; 4], &'a [u8]>,
}

impl<'a> SfntFace<'a> {
    /// Parse a single SFNT face from `.ttf` or `.ttc` bytes at `face_index`.
    pub fn parse(font_bytes: &'a [u8], face_index: u32) -> Result<Self, SubsetError> {
        if font_bytes.len() > MAX_FONT_BYTES {
            return Err(SubsetError::FontTooLarge(font_bytes.len()));
        }
        if font_bytes.len() < 12 {
            return Err(SubsetError::TruncatedHeader);
        }

        let tag0 = read_u32_be(font_bytes, 0).ok_or(SubsetError::TruncatedHeader)?;
        let face_offset = if &font_bytes[0..4] == b"ttcf" {
            // TrueType Collection Header (v1.0 or v2.0)
            let num_fonts = read_u32_be(font_bytes, 8).ok_or(SubsetError::TruncatedHeader)?;
            if face_index >= num_fonts {
                return Err(SubsetError::FaceIndexOutOfBounds {
                    face_index,
                    num_fonts,
                });
            }
            let entry_pos = 12usize
                .checked_add((face_index as usize).saturating_mul(4))
                .ok_or(SubsetError::TruncatedHeader)?;
            read_u32_be(font_bytes, entry_pos).ok_or(SubsetError::TruncatedHeader)? as usize
        } else {
            if face_index != 0 {
                return Err(SubsetError::FaceIndexOutOfBounds {
                    face_index,
                    num_fonts: 1,
                });
            }
            let _ = tag0;
            0usize
        };

        let header_end = face_offset
            .checked_add(12)
            .ok_or(SubsetError::TruncatedHeader)?;
        if header_end > font_bytes.len() {
            return Err(SubsetError::TruncatedHeader);
        }

        let sfnt_version =
            read_u32_be(font_bytes, face_offset).ok_or(SubsetError::TruncatedHeader)?;
        let flavor = match sfnt_version {
            0x0001_0000 | 0x7472_7565 /* 'true' */ => SfntFlavor::TrueType,
            0x4F54_544F /* 'OTTO' */ => SfntFlavor::OpenTypeCff,
            other => SfntFlavor::Unknown(other),
        };

        let num_tables =
            read_u16_be(font_bytes, face_offset + 4).ok_or(SubsetError::TruncatedHeader)?;
        if num_tables == 0 || usize::from(num_tables) > MAX_SFNT_TABLES {
            return Err(SubsetError::InvalidTableCount(num_tables));
        }

        let records_start = face_offset + 12;
        let records_end = records_start
            .checked_add(usize::from(num_tables) * 16)
            .ok_or(SubsetError::TruncatedHeader)?;
        if records_end > font_bytes.len() {
            return Err(SubsetError::TruncatedHeader);
        }

        let mut tables = BTreeMap::new();
        for i in 0..usize::from(num_tables) {
            let rec = records_start + i * 16;
            let tag = [
                font_bytes[rec],
                font_bytes[rec + 1],
                font_bytes[rec + 2],
                font_bytes[rec + 3],
            ];
            let offset =
                read_u32_be(font_bytes, rec + 8).ok_or(SubsetError::TruncatedHeader)? as usize;
            let length =
                read_u32_be(font_bytes, rec + 12).ok_or(SubsetError::TruncatedHeader)? as usize;
            let end = offset
                .checked_add(length)
                .ok_or(SubsetError::TruncatedHeader)?;
            if end > font_bytes.len() {
                return Err(SubsetError::TruncatedHeader);
            }
            tables.insert(tag, &font_bytes[offset..end]);
        }

        Ok(Self {
            raw_bytes: font_bytes,
            flavor,
            tables,
        })
    }

    /// Return a table slice by 4-byte ASCII tag.
    #[inline]
    pub fn table(&self, tag: &[u8; 4]) -> Option<&'a [u8]> {
        self.tables.get(tag).copied()
    }

    /// Return a required table slice or `SubsetError::MissingTable`.
    #[inline]
    pub fn require_table(
        &self,
        tag: &'static [u8; 4],
        name: &'static str,
    ) -> Result<&'a [u8], SubsetError> {
        self.table(tag).ok_or(SubsetError::MissingTable(name))
    }
}

/// Compute the standard SFNT table checksum (wrapping sum of big-endian `u32` words,
/// logically zero-padded to a 4-byte boundary).
pub fn compute_sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let (chunks, rem) = data.as_chunks::<4>();
    for &c in chunks {
        sum = sum.wrapping_add(u32::from_be_bytes(c));
    }
    if !rem.is_empty() {
        let mut last = [0u8; 4];
        last[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(last));
    }
    sum
}

/// Assemble a complete TrueType SFNT binary from sorted `(tag, payload)` tables,
/// computing per-table checksums, 4-byte padding, and `head.checkSumAdjustment`.
pub fn assemble_sfnt(tables: &BTreeMap<[u8; 4], Vec<u8>>) -> Result<Vec<u8>, SubsetError> {
    let num_tables = tables.len();
    if num_tables == 0 || num_tables > MAX_SFNT_TABLES {
        return Err(SubsetError::InvalidTableCount(num_tables as u16));
    }

    let num_u16 = num_tables as u16;
    let entry_selector = (u16::BITS - 1 - num_u16.leading_zeros()) as u16;
    let max_pow2 = 1u16 << entry_selector;
    let search_range = max_pow2 * 16;
    let range_shift = num_u16 * 16 - search_range;

    let dir_size = 12 + num_tables * 16;
    let total_payload: usize = tables.values().map(|v| (v.len() + 3) & !3).sum();
    let mut out = Vec::with_capacity(dir_size + total_payload);

    // 12-byte Offset Table (TrueType 0x00010000)
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&num_u16.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    // Reserve 16 * N bytes for table directory records
    let records_start = out.len();
    out.resize(dir_size, 0);

    let mut head_offset: Option<usize> = None;

    for (idx, (tag, data)) in tables.iter().enumerate() {
        let offset = out.len();
        let length = data.len();
        if tag == b"head" {
            if length < 54 {
                return Err(SubsetError::MalformedTable("head"));
            }
            head_offset = Some(offset);
        }

        // Write payload (ensuring head.checkSumAdjustment == 0 during checksum)
        out.extend_from_slice(data);
        if tag == b"head" {
            out[offset + 8..offset + 12].copy_from_slice(&0u32.to_be_bytes());
        }
        let pad = (4 - (length % 4)) % 4;
        out.resize(out.len() + pad, 0);

        let checksum = compute_sfnt_checksum(&out[offset..offset + length + pad]);

        let rec = records_start + idx * 16;
        out[rec..rec + 4].copy_from_slice(tag);
        out[rec + 4..rec + 8].copy_from_slice(&checksum.to_be_bytes());
        out[rec + 8..rec + 12].copy_from_slice(&(offset as u32).to_be_bytes());
        out[rec + 12..rec + 16].copy_from_slice(&(length as u32).to_be_bytes());
    }

    let head_off = head_offset.ok_or(SubsetError::MissingTable("head"))?;
    let whole_checksum = compute_sfnt_checksum(&out);
    let adjustment = SFNT_CHECKSUM_MAGIC.wrapping_sub(whole_checksum);
    out[head_off + 8..head_off + 12].copy_from_slice(&adjustment.to_be_bytes());

    Ok(out)
}

/// Derive a deterministic 6-character uppercase ASCII PDF subset tag (`A..=Z`)
/// from SHA-256 over the source font bytes and retained GID sequence.
pub fn compute_subset_tag(font_bytes: &[u8], new_to_old: &[u16]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(font_bytes);
    hasher.update(&(new_to_old.len() as u32).to_be_bytes());
    for &gid in new_to_old {
        hasher.update(&gid.to_be_bytes());
    }
    let digest = hasher.finalize();
    let mut val = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    let mut tag = String::with_capacity(6);
    for _ in 0..6 {
        let ch = b'A' + (val % 26) as u8;
        tag.push(ch as char);
        val /= 26;
    }
    tag
}

/// Minimal self-contained FIPS 180-4 SHA-256 for deterministic subset tags.
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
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

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, &w) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&ki, &wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(ki)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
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

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[inline]
pub fn read_u16_be(buf: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let s = buf.get(offset..end)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
pub fn read_i16_be(buf: &[u8], offset: usize) -> Option<i16> {
    let end = offset.checked_add(2)?;
    let s = buf.get(offset..end)?;
    Some(i16::from_be_bytes([s[0], s[1]]))
}

#[inline]
pub fn read_u32_be(buf: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let s = buf.get(offset..end)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}
