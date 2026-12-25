//! Content-addressed deduplicating [`ResourceArena`] for images, fonts, gradients, and clips.
//!
//! Uses pure-Rust SHA-256 (FIPS 180-4) and FNV-1a hashing backed by deterministic `BTreeMap`
//! indices and sequential ID allocation so multi-page SVG `<defs>` and PDF XObjects are
//! byte-for-byte reproducible across platforms.

use crate::paint::commands::PaintBrush;
use crate::paint::tree::ClipShape;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Deterministic 64-bit FNV-1a hash (offset basis `0xcbf29ce484222325`, prime `0x100000001b3`).
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Pure-Rust FIPS 180-4 SHA-256 digest with zero external cryptographic crate dependencies.
pub fn sha256(data: &[u8]) -> [u8; 32] {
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
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, &word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(word);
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
                .wrapping_add(K[i])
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
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Format a 32-byte SHA-256 digest as lowercase hexadecimal.
pub fn sha256_hex(digest: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ImageResourceId(pub u32);

impl ImageResourceId {
    pub fn svg_id(self) -> String {
        format!("img-{}", self.0)
    }

    pub fn pdf_name(self) -> String {
        format!("Im{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FontResourceId(pub u32);

impl FontResourceId {
    pub fn svg_id(self) -> String {
        format!("font-{}", self.0)
    }

    pub fn pdf_name(self) -> String {
        format!("F{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GradientResourceId(pub u32);

impl GradientResourceId {
    pub fn svg_id(self) -> String {
        format!("grad-{}", self.0)
    }

    pub fn pdf_name(self) -> String {
        format!("Sh{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClipResourceId(pub u32);

impl ClipResourceId {
    pub fn svg_id(self) -> String {
        format!("clip-{}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageResource {
    pub id: ImageResourceId,
    pub sha256: [u8; 32],
    pub fnv1a: u64,
    pub mime: String,
    pub width_px: Option<u32>,
    pub height_px: Option<u32>,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FontResource {
    pub id: FontResourceId,
    pub sha256: [u8; 32],
    pub fnv1a: u64,
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GradientResource {
    pub id: GradientResourceId,
    pub sha256: [u8; 32],
    pub brush: PaintBrush,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipResource {
    pub id: ClipResourceId,
    pub sha256: [u8; 32],
    pub shape: ClipShape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceArenaStats {
    pub image_count: usize,
    pub font_count: usize,
    pub gradient_count: usize,
    pub clip_count: usize,
    pub total_image_bytes: usize,
    pub total_font_bytes: usize,
    pub dedup_hits: usize,
}

/// Content-addressed deduplicating arena for images, fonts, gradients, and clip paths.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceArena {
    images: Vec<ImageResource>,
    fonts: Vec<FontResource>,
    gradients: Vec<GradientResource>,
    clips: Vec<ClipResource>,
    #[serde(skip)]
    image_index: BTreeMap<[u8; 32], Vec<ImageResourceId>>,
    #[serde(skip)]
    font_index: BTreeMap<[u8; 32], Vec<FontResourceId>>,
    #[serde(skip)]
    gradient_index: BTreeMap<[u8; 32], Vec<GradientResourceId>>,
    #[serde(skip)]
    clip_index: BTreeMap<[u8; 32], Vec<ClipResourceId>>,
    #[serde(default)]
    dedup_hits: usize,
}

impl ResourceArena {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuild internal content-address lookup tables after deserializing a `ResourceArena`.
    pub fn rebuild_indices(&mut self) {
        self.image_index.clear();
        for img in &self.images {
            self.image_index.entry(img.sha256).or_default().push(img.id);
        }
        self.font_index.clear();
        for font in &self.fonts {
            self.font_index
                .entry(font.sha256)
                .or_default()
                .push(font.id);
        }
        self.gradient_index.clear();
        for grad in &self.gradients {
            self.gradient_index
                .entry(grad.sha256)
                .or_default()
                .push(grad.id);
        }
        self.clip_index.clear();
        for clip in &self.clips {
            self.clip_index
                .entry(clip.sha256)
                .or_default()
                .push(clip.id);
        }
    }

    /// Insert or deduplicate a binary image payload keyed by `(mime, data)`.
    pub fn insert_image(
        &mut self,
        mime: impl Into<String>,
        data: Vec<u8>,
        width_px: Option<u32>,
        height_px: Option<u32>,
    ) -> ImageResourceId {
        let mime = mime.into();
        let mut key_buf = Vec::with_capacity(mime.len() + 1 + data.len());
        key_buf.extend_from_slice(mime.as_bytes());
        key_buf.push(0);
        key_buf.extend_from_slice(&data);
        let digest = sha256(&key_buf);

        if let Some(candidates) = self.image_index.get(&digest) {
            for &id in candidates {
                if let Some(existing) = self.images.get(id.0 as usize)
                    && existing.mime == mime
                    && existing.data == data
                {
                    self.dedup_hits += 1;
                    return id;
                }
            }
        }

        let fnv = fnv1a_64(&data);
        let id = ImageResourceId(self.images.len() as u32);
        self.images.push(ImageResource {
            id,
            sha256: digest,
            fnv1a: fnv,
            mime,
            width_px,
            height_px,
            data,
        });
        self.image_index.entry(digest).or_default().push(id);
        id
    }

    /// Decode base64 image data and insert/deduplicate it into the arena.
    pub fn insert_image_base64(
        &mut self,
        mime: impl Into<String>,
        data_base64: &str,
    ) -> Result<ImageResourceId, String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data_base64.trim())
            .map_err(|e| format!("invalid base64 image payload: {e}"))?;
        Ok(self.insert_image(mime, bytes, None, None))
    }

    /// Insert or deduplicate an embedded font payload keyed by `(family, bold, italic, data)`.
    pub fn insert_font(
        &mut self,
        family: impl Into<String>,
        bold: bool,
        italic: bool,
        data: Vec<u8>,
    ) -> FontResourceId {
        let family = family.into();
        let mut key_buf = Vec::with_capacity(family.len() + 3 + data.len());
        key_buf.extend_from_slice(family.as_bytes());
        key_buf.push(u8::from(bold));
        key_buf.push(u8::from(italic));
        key_buf.push(0);
        key_buf.extend_from_slice(&data);
        let digest = sha256(&key_buf);

        if let Some(candidates) = self.font_index.get(&digest) {
            for &id in candidates {
                if let Some(existing) = self.fonts.get(id.0 as usize)
                    && existing.family == family
                    && existing.bold == bold
                    && existing.italic == italic
                    && existing.data == data
                {
                    self.dedup_hits += 1;
                    return id;
                }
            }
        }

        let fnv = fnv1a_64(&data);
        let id = FontResourceId(self.fonts.len() as u32);
        self.fonts.push(FontResource {
            id,
            sha256: digest,
            fnv1a: fnv,
            family,
            bold,
            italic,
            data,
        });
        self.font_index.entry(digest).or_default().push(id);
        id
    }

    /// Insert or deduplicate a gradient brush definition for SVG `<defs>` / PDF `/Shading`.
    pub fn insert_gradient(&mut self, brush: PaintBrush) -> GradientResourceId {
        let canonical = serde_json::to_vec(&brush).unwrap_or_default();
        let digest = sha256(&canonical);

        if let Some(candidates) = self.gradient_index.get(&digest) {
            for &id in candidates {
                if let Some(existing) = self.gradients.get(id.0 as usize)
                    && existing.brush == brush
                {
                    self.dedup_hits += 1;
                    return id;
                }
            }
        }

        let id = GradientResourceId(self.gradients.len() as u32);
        self.gradients.push(GradientResource {
            id,
            sha256: digest,
            brush,
        });
        self.gradient_index.entry(digest).or_default().push(id);
        id
    }

    /// Insert or deduplicate a clip shape definition for SVG `<clipPath>` reuse.
    pub fn insert_clip(&mut self, shape: ClipShape) -> ClipResourceId {
        let canonical = serde_json::to_vec(&shape).unwrap_or_default();
        let digest = sha256(&canonical);

        if let Some(candidates) = self.clip_index.get(&digest) {
            for &id in candidates {
                if let Some(existing) = self.clips.get(id.0 as usize)
                    && existing.shape == shape
                {
                    self.dedup_hits += 1;
                    return id;
                }
            }
        }

        let id = ClipResourceId(self.clips.len() as u32);
        self.clips.push(ClipResource {
            id,
            sha256: digest,
            shape,
        });
        self.clip_index.entry(digest).or_default().push(id);
        id
    }

    pub fn get_image(&self, id: ImageResourceId) -> Option<&ImageResource> {
        self.images.get(id.0 as usize)
    }

    pub fn get_font(&self, id: FontResourceId) -> Option<&FontResource> {
        self.fonts.get(id.0 as usize)
    }

    pub fn get_gradient(&self, id: GradientResourceId) -> Option<&GradientResource> {
        self.gradients.get(id.0 as usize)
    }

    pub fn get_clip(&self, id: ClipResourceId) -> Option<&ClipResource> {
        self.clips.get(id.0 as usize)
    }

    pub fn contains_image(&self, id: ImageResourceId) -> bool {
        (id.0 as usize) < self.images.len()
    }

    pub fn contains_font(&self, id: FontResourceId) -> bool {
        (id.0 as usize) < self.fonts.len()
    }

    pub fn contains_gradient(&self, id: GradientResourceId) -> bool {
        (id.0 as usize) < self.gradients.len()
    }

    pub fn contains_clip(&self, id: ClipResourceId) -> bool {
        (id.0 as usize) < self.clips.len()
    }

    pub fn images(&self) -> &[ImageResource] {
        &self.images
    }

    pub fn fonts(&self) -> &[FontResource] {
        &self.fonts
    }

    pub fn gradients(&self) -> &[GradientResource] {
        &self.gradients
    }

    pub fn clips(&self) -> &[ClipResource] {
        &self.clips
    }

    pub fn stats(&self) -> ResourceArenaStats {
        ResourceArenaStats {
            image_count: self.images.len(),
            font_count: self.fonts.len(),
            gradient_count: self.gradients.len(),
            clip_count: self.clips.len(),
            total_image_bytes: self.images.iter().map(|i| i.data.len()).sum(),
            total_font_bytes: self.fonts.iter().map(|f| f.data.len()).sum(),
            dedup_hits: self.dedup_hits,
        }
    }
}
