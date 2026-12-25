//! ICC-style RGB → CMYK color separation (UCR / GCR) & PDF `k`/`K` DeviceCMYK emitter.
//!
//! Pure-Rust, deterministic, WASM-safe prepress color separation implementing:
//! - Subtractive CMY + Under-Color Removal (UCR) and Gray Component Replacement (GCR)
//! - Black generation gamma shaping and pure-black preservation (100% K text without CMY halos)
//! - Total Area Coverage (TAC / total ink limit) enforcement preserving hue proportions
//! - Standard press profiles (FOGRA39, SWOP v2, Japan Color 2001, Classic UCR)
//! - PDF `k` (non-stroking) / `K` (stroking) DeviceCMYK operator formatting and content-stream rewriting

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::filters::decode_stream_bytes;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::fast_fmt::write_f3;
use crate::renderer::pdf_pro::{PdfObjectWriter, serialize_pdf_obj, zlib_compress};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// DeviceCMYK color with normalized components in `0.0..=1.0`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CmykColor {
    pub c: f64,
    pub m: f64,
    pub y: f64,
    pub k: f64,
}

impl CmykColor {
    /// Pure Cyan plate (100% C).
    pub const CYAN: Self = Self {
        c: 1.0,
        m: 0.0,
        y: 0.0,
        k: 0.0,
    };
    /// Pure Magenta plate (100% M).
    pub const MAGENTA: Self = Self {
        c: 0.0,
        m: 1.0,
        y: 0.0,
        k: 0.0,
    };
    /// Pure Yellow plate (100% Y).
    pub const YELLOW: Self = Self {
        c: 0.0,
        m: 0.0,
        y: 1.0,
        k: 0.0,
    };
    /// Pure Key/Black plate (100% K) — ideal for body text and hairlines.
    pub const BLACK: Self = Self {
        c: 0.0,
        m: 0.0,
        y: 0.0,
        k: 1.0,
    };
    /// Paper white (0% ink on all plates).
    pub const WHITE: Self = Self {
        c: 0.0,
        m: 0.0,
        y: 0.0,
        k: 0.0,
    };
    /// Prepress Registration color (100% on all 4 plates — used for crop/registration marks).
    pub const REGISTRATION: Self = Self {
        c: 1.0,
        m: 1.0,
        y: 1.0,
        k: 1.0,
    };
    /// Press-safe Rich Black (C60 M40 Y40 K100, TAC = 240%).
    pub const RICH_BLACK: Self = Self {
        c: 0.60,
        m: 0.40,
        y: 0.40,
        k: 1.0,
    };

    /// Construct a clamped CMYK color in `[0.0, 1.0]^4`.
    #[inline]
    pub fn new(c: f64, m: f64, y: f64, k: f64) -> Self {
        Self {
            c: clamp01(c),
            m: clamp01(m),
            y: clamp01(y),
            k: clamp01(k),
        }
    }

    /// Total Area Coverage (sum of C + M + Y + K, in `0.0..=4.0`).
    #[inline]
    pub fn total_ink_coverage(self) -> f64 {
        self.c + self.m + self.y + self.k
    }

    /// Total Area Coverage expressed as a percentage (`0.0..=400.0`).
    #[inline]
    pub fn total_ink_percent(self) -> f64 {
        self.total_ink_coverage() * 100.0
    }

    /// Approximate inverse conversion back to sRGB `ColorRef` using standard subtractive model.
    #[inline]
    pub fn to_rgb_approx(self) -> ColorRef {
        let r = ((1.0 - self.c) * (1.0 - self.k) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let g = ((1.0 - self.m) * (1.0 - self.k) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let b = ((1.0 - self.y) * (1.0 - self.k) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        ColorRef::rgb(r, g, b)
    }

    /// Returns `true` if all four components are finite and within `[0.0, 1.0]`.
    #[inline]
    pub fn is_valid(self) -> bool {
        (0.0..=1.0).contains(&self.c)
            && (0.0..=1.0).contains(&self.m)
            && (0.0..=1.0).contains(&self.y)
            && (0.0..=1.0).contains(&self.k)
    }
}

/// Black generation algorithm for RGB → CMYK color separation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BlackGenerationMode {
    /// No black generation (`K = 0`, pure CMY separation).
    None,
    /// Under-Color Removal (UCR): substitutes K only in dark/neutral shadows above `ucr_start`.
    Ucr,
    /// Gray Component Replacement (GCR): replaces neutral gray across the entire tonal range.
    #[default]
    Gcr,
}

/// ICC-style RGB → CMYK color separation profile controlling black generation and TAC limits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CmykProfile {
    pub name: String,
    pub mode: BlackGenerationMode,
    /// GCR replacement strength in `0.0..=1.0` (used when `mode == Gcr`).
    pub gcr_strength: f64,
    /// Minimum neutral gray threshold in `0.0..=0.95` before UCR activates (used when `mode == Ucr`).
    pub ucr_start: f64,
    /// UCR replacement strength in `0.0..=1.0` (used when `mode == Ucr`).
    pub ucr_amount: f64,
    /// Black generation curve exponent (`> 0.0`; values `> 1.0` keep highlights clean of K).
    pub k_gamma: f64,
    /// Maximum black plate coverage in `0.0..=1.0` (e.g. `0.95` or `1.0`).
    pub max_black_ink: f64,
    /// Maximum Total Area Coverage (C + M + Y + K) in `1.0..=4.0` (e.g. `3.0` = 300%).
    pub total_ink_limit: f64,
    /// Map exact black `RGB(0, 0, 0)` to pure `K = 1.0` (0/0/0/100) for crisp text & line art.
    pub preserve_pure_black: bool,
}

impl Default for CmykProfile {
    fn default() -> Self {
        Self::fogra39()
    }
}

impl CmykProfile {
    /// ISO 12647-2 Coated FOGRA39 press profile (GCR 80%, TAC 300%).
    pub fn fogra39() -> Self {
        Self {
            name: "ISO Coated v2 (FOGRA39)".to_string(),
            mode: BlackGenerationMode::Gcr,
            gcr_strength: 0.80,
            ucr_start: 0.35,
            ucr_amount: 0.70,
            k_gamma: 1.20,
            max_black_ink: 0.98,
            total_ink_limit: 3.00,
            preserve_pure_black: true,
        }
    }

    /// US Web Coated (SWOP) v2 press profile (GCR 75%, TAC 300%).
    pub fn swop_v2() -> Self {
        Self {
            name: "US Web Coated (SWOP) v2".to_string(),
            mode: BlackGenerationMode::Gcr,
            gcr_strength: 0.75,
            ucr_start: 0.40,
            ucr_amount: 0.65,
            k_gamma: 1.25,
            max_black_ink: 0.95,
            total_ink_limit: 3.00,
            preserve_pure_black: true,
        }
    }

    /// Japan Color 2001 Coated press profile (GCR 80%, TAC 320%).
    pub fn japan_color_2001() -> Self {
        Self {
            name: "Japan Color 2001 Coated".to_string(),
            mode: BlackGenerationMode::Gcr,
            gcr_strength: 0.80,
            ucr_start: 0.30,
            ucr_amount: 0.70,
            k_gamma: 1.15,
            max_black_ink: 0.98,
            total_ink_limit: 3.20,
            preserve_pure_black: true,
        }
    }

    /// Classic Under-Color Removal (UCR) profile (keeps highlights pure CMY, removes shadow ink).
    pub fn ucr_standard() -> Self {
        Self {
            name: "Standard UCR Press".to_string(),
            mode: BlackGenerationMode::Ucr,
            gcr_strength: 0.0,
            ucr_start: 0.40,
            ucr_amount: 0.75,
            k_gamma: 1.10,
            max_black_ink: 0.95,
            total_ink_limit: 3.20,
            preserve_pure_black: true,
        }
    }

    /// Convert an sRGB [`ColorRef`] into a press-ready [`CmykColor`] honoring UCR/GCR and TAC limits.
    pub fn rgb_to_cmyk(&self, rgb: ColorRef) -> CmykColor {
        self.rgb_f64_to_cmyk(
            f64::from(rgb.r) / 255.0,
            f64::from(rgb.g) / 255.0,
            f64::from(rgb.b) / 255.0,
        )
    }

    /// Convert normalized sRGB channels `(r, g, b)` in `0.0..=1.0` into a press-ready [`CmykColor`].
    pub fn rgb_f64_to_cmyk(&self, r: f64, g: f64, b: f64) -> CmykColor {
        let r = clamp01(r);
        let g = clamp01(g);
        let b = clamp01(b);

        // Pure white -> zero ink
        if r >= 1.0 - 1e-9 && g >= 1.0 - 1e-9 && b >= 1.0 - 1e-9 {
            return CmykColor::WHITE;
        }

        // Pure black preservation -> 100% K only (0/0/0/100) for crisp text registration
        if self.preserve_pure_black && r <= 1e-9 && g <= 1e-9 && b <= 1e-9 {
            return CmykColor::BLACK;
        }

        let c0 = 1.0 - r;
        let m0 = 1.0 - g;
        let y0 = 1.0 - b;
        let gray = c0.min(m0).min(y0);

        let max_k = clamp01(self.max_black_ink);
        let gamma = self.k_gamma.max(0.1);

        let k_raw = match self.mode {
            BlackGenerationMode::None => 0.0,
            BlackGenerationMode::Ucr => {
                let start = self.ucr_start.clamp(0.0, 0.95);
                if gray <= start {
                    0.0
                } else {
                    let t = (gray - start) / (1.0 - start);
                    t.powf(gamma) * clamp01(self.ucr_amount) * gray
                }
            }
            BlackGenerationMode::Gcr => gray.powf(gamma) * clamp01(self.gcr_strength),
        };

        let k = k_raw.min(gray).min(max_k).clamp(0.0, 1.0);

        let (mut c, mut m, mut y) = if k >= 1.0 - 1e-9 {
            (0.0, 0.0, 0.0)
        } else {
            let denom = 1.0 - k;
            (
                clamp01((c0 - k) / denom),
                clamp01((m0 - k) / denom),
                clamp01((y0 - k) / denom),
            )
        };

        // Enforce Total Area Coverage (TAC) limit while preserving K and relative CMY hue ratios.
        let tac_limit = self.total_ink_limit.clamp(1.0, 4.0);
        let sum = c + m + y + k;
        if sum > tac_limit {
            let cmy_sum = c + m + y;
            let allowed_cmy = (tac_limit - k).max(0.0);
            if cmy_sum > 1e-9 {
                let scale = allowed_cmy / cmy_sum;
                c *= scale;
                m *= scale;
                y *= scale;
            } else {
                c = 0.0;
                m = 0.0;
                y = 0.0;
            }
        }

        CmykColor::new(c, m, y, k)
    }

    /// Convert a grayscale intensity (`0.0` = black, `1.0` = white) to pure K-plate DeviceCMYK.
    #[inline]
    pub fn gray_to_cmyk(&self, gray_luminance: f64) -> CmykColor {
        let g = clamp01(gray_luminance);
        if self.preserve_pure_black && g <= 1e-9 {
            return CmykColor::BLACK;
        }
        let k = (1.0 - g).min(clamp01(self.max_black_ink).max(1.0));
        CmykColor::new(0.0, 0.0, 0.0, k)
    }
}

/// Emit a PDF DeviceCMYK non-stroking (fill) color operator: `c m y k k\n`.
#[inline]
pub fn write_pdf_cmyk_fill(out: &mut String, cmyk: CmykColor) {
    write_cmyk_components(out, cmyk);
    out.push_str(" k\n");
}

/// Emit a PDF DeviceCMYK stroking color operator: `c m y k K\n`.
#[inline]
pub fn write_pdf_cmyk_stroke(out: &mut String, cmyk: CmykColor) {
    write_cmyk_components(out, cmyk);
    out.push_str(" K\n");
}

/// Convert `rgb` with `profile` and emit a PDF DeviceCMYK fill operator (`c m y k k\n`).
#[inline]
pub fn write_pdf_rgb_as_cmyk_fill(out: &mut String, rgb: ColorRef, profile: &CmykProfile) {
    write_pdf_cmyk_fill(out, profile.rgb_to_cmyk(rgb));
}

/// Convert `rgb` with `profile` and emit a PDF DeviceCMYK stroke operator (`c m y k K\n`).
#[inline]
pub fn write_pdf_rgb_as_cmyk_stroke(out: &mut String, rgb: ColorRef, profile: &CmykProfile) {
    write_pdf_cmyk_stroke(out, profile.rgb_to_cmyk(rgb));
}

#[inline]
fn write_cmyk_components(out: &mut String, cmyk: CmykColor) {
    write_f3(out, clamp01(cmyk.c));
    out.push(' ');
    write_f3(out, clamp01(cmyk.m));
    out.push(' ');
    write_f3(out, clamp01(cmyk.y));
    out.push(' ');
    write_f3(out, clamp01(cmyk.k));
}

#[inline]
fn clamp01(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        v.clamp(0.0, 1.0)
    }
}

/// Rewrite PDF DeviceRGB (`rg`/`RG`) and DeviceGray (`g`/`G`) color operators inside a content
/// stream into DeviceCMYK (`k`/`K`) operators using `profile`.
///
/// Preserves all non-color operators, string literals, hex strings, and geometry intact.
pub fn convert_rgb_content_stream_to_cmyk(stream: &str, profile: &CmykProfile) -> String {
    let mut out = String::with_capacity(stream.len() + stream.len() / 6);
    for line in stream.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(converted) = try_convert_color_line(trimmed, profile) {
            out.push_str(&converted);
            if !line.ends_with('\n') && out.ends_with('\n') {
                out.pop();
            }
        } else {
            out.push_str(line);
        }
    }
    out
}

fn try_convert_color_line(trimmed: &str, profile: &CmykProfile) -> Option<String> {
    if trimmed.is_empty() || trimmed.contains('(') || trimmed.contains('<') {
        return None;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    // Fast path: standalone single color operator line (`r g b rg`, `r g b RG`, `gray g`, `gray G`).
    match tokens.as_slice() {
        [r_s, g_s, b_s, op @ ("rg" | "RG")] => {
            let r: f64 = r_s.parse().ok()?;
            let g: f64 = g_s.parse().ok()?;
            let b: f64 = b_s.parse().ok()?;
            let cmyk = profile.rgb_f64_to_cmyk(r, g, b);
            let mut buf = String::with_capacity(32);
            if *op == "rg" {
                write_pdf_cmyk_fill(&mut buf, cmyk);
            } else {
                write_pdf_cmyk_stroke(&mut buf, cmyk);
            }
            return Some(buf);
        }
        [gray_s, op @ ("g" | "G")] => {
            let gray: f64 = gray_s.parse().ok()?;
            let cmyk = profile.gray_to_cmyk(gray);
            let mut buf = String::with_capacity(32);
            if *op == "g" {
                write_pdf_cmyk_fill(&mut buf, cmyk);
            } else {
                write_pdf_cmyk_stroke(&mut buf, cmyk);
            }
            return Some(buf);
        }
        _ => {}
    }

    // Multi-operator line containing inline `rg`/`RG`/`g`/`G` tokens (e.g. `q 1 0 0 rg 0 0 10 10 re f Q`).
    if !tokens.iter().any(|t| matches!(*t, "rg" | "RG" | "g" | "G")) {
        return None;
    }

    let mut rebuilt: Vec<String> = Vec::with_capacity(tokens.len() + 4);
    let mut i = 0;
    let mut changed = false;
    while i < tokens.len() {
        if i + 3 < tokens.len()
            && matches!(tokens[i + 3], "rg" | "RG")
            && let (Ok(r), Ok(g), Ok(b)) = (
                tokens[i].parse::<f64>(),
                tokens[i + 1].parse::<f64>(),
                tokens[i + 2].parse::<f64>(),
            )
        {
            let cmyk = profile.rgb_f64_to_cmyk(r, g, b);
            let mut s = String::with_capacity(28);
            write_cmyk_components(&mut s, cmyk);
            rebuilt.push(s);
            rebuilt.push(if tokens[i + 3] == "rg" { "k" } else { "K" }.to_string());
            i += 4;
            changed = true;
            continue;
        }
        if i + 1 < tokens.len()
            && matches!(tokens[i + 1], "g" | "G")
            && let Ok(gray) = tokens[i].parse::<f64>()
        {
            let cmyk = profile.gray_to_cmyk(gray);
            let mut s = String::with_capacity(28);
            write_cmyk_components(&mut s, cmyk);
            rebuilt.push(s);
            rebuilt.push(if tokens[i + 1] == "g" { "k" } else { "K" }.to_string());
            i += 2;
            changed = true;
            continue;
        }
        rebuilt.push(tokens[i].to_string());
        i += 1;
    }

    if changed {
        let mut s = rebuilt.join(" ");
        s.push('\n');
        Some(s)
    } else {
        None
    }
}

/// Convert all page content streams in an existing PDF from DeviceRGB/DeviceGray to DeviceCMYK
/// (`k`/`K` operators) using `profile`.
pub fn convert_pdf_to_cmyk(
    pdf_bytes: &[u8],
    profile: &CmykProfile,
    compress_streams: bool,
) -> Result<Vec<u8>> {
    let mut doc = PdfDocument::parse(pdf_bytes, &PdfResourceProfile::standard())?;
    let root_ref = doc
        .trailer
        .get("Root")
        .and_then(PdfObj::as_ref)
        .ok_or_else(|| Hwp2xError::InvalidFormat("PDF missing /Root catalog".to_string()))?;
    let info_ref = doc.trailer.get("Info").and_then(PdfObj::as_ref);

    // Collect content stream object IDs referenced by Page objects.
    let mut content_ids = Vec::new();
    for obj in doc.objects.values() {
        if let Some(dict) = obj.as_dict()
            && dict.get("Type").and_then(PdfObj::as_name) == Some("Page")
            && let Some(contents) = dict.get("Contents")
        {
            match contents {
                PdfObj::Ref(n, _) => content_ids.push(*n),
                PdfObj::Array(arr) => {
                    for item in arr {
                        if let PdfObj::Ref(n, _) = item {
                            content_ids.push(*n);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    for cid in content_ids {
        let decoded = match doc.objects.get(&cid) {
            Some(PdfObj::Stream { dict, data }) => {
                if dict.contains_key("Filter") {
                    Some(decode_stream_bytes(dict, data, &doc, doc.max_stream_bytes)?)
                } else {
                    Some(data.clone())
                }
            }
            _ => None,
        };
        if let Some(raw_bytes) = decoded
            && let Some(PdfObj::Stream { dict, data }) = doc.objects.get_mut(&cid)
        {
            let text = String::from_utf8_lossy(&raw_bytes);
            let converted = convert_rgb_content_stream_to_cmyk(&text, profile);
            if compress_streams {
                let comp = zlib_compress(converted.as_bytes());
                dict.insert(
                    "Filter".to_string(),
                    PdfObj::Name("FlateDecode".to_string()),
                );
                dict.insert("Length".to_string(), PdfObj::Int(comp.len() as i64));
                *data = comp;
            } else {
                dict.remove("Filter");
                dict.remove("DecodeParms");
                dict.insert("Length".to_string(), PdfObj::Int(converted.len() as i64));
                *data = converted.into_bytes();
            }
        }
    }

    // Re-serialize preserving exact object IDs.
    let max_id = doc.objects.keys().copied().max().unwrap_or(0);
    let mut writer = PdfObjectWriter::with_capacity(max_id as usize);
    for id in 1..=max_id {
        if let Some(obj) = doc.objects.get(&id) {
            writer.set_slot(id, serialize_pdf_obj(obj));
        } else {
            writer.set_free_slot(id);
        }
    }

    let mut extra_trailer: BTreeMap<String, String> = BTreeMap::new();
    if let Some((iid, igen)) = info_ref {
        extra_trailer.insert("Info".to_string(), format!("{iid} {igen} R"));
    }
    Ok(writer.finish("1.4", root_ref.0, None, &extra_trailer, true))
}
