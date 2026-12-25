//! Clean-room PDF Font Encoding, CMap, Adobe Glyph List (AGL), and Glyph Width Engine
//! (ISO 32000-1 §9.6–§9.10 & Annex D).

use crate::pdf_import::parser::{PdfDocument, PdfObj};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Base 8-bit or composite font encoding when no `/ToUnicode` CMap applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontBaseEncoding {
    #[default]
    WinAnsi,
    MacRoman,
    Standard,
    PdfDoc,
    Symbol,
    ZapfDingbats,
    Identity,
}

/// Codespace range entry parsed from `begincodespacerange` .. `endcodespacerange`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodespaceRange {
    pub low: u32,
    pub high: u32,
    pub byte_len: usize,
}

impl CodespaceRange {
    /// Check per-byte containment per ISO 32000-1 §9.7.6.2 (each byte in `[low_i, high_i]`).
    fn matches(&self, bytes: &[u8]) -> bool {
        if bytes.len() < self.byte_len {
            return false;
        }
        let lo = self.low.to_be_bytes();
        let hi = self.high.to_be_bytes();
        let offset = 4 - self.byte_len;
        for i in 0..self.byte_len {
            let b = bytes[i];
            if b < lo[offset + i] || b > hi[offset + i] {
                return false;
            }
        }
        true
    }
}

/// Parsed `/ToUnicode` CMap supporting `begincodespacerange`, `beginbfchar`, and `beginbfrange`.
#[derive(Debug, Clone, Default)]
pub struct ToUnicodeCMap {
    codespaces: Vec<CodespaceRange>,
    code_lengths: Vec<usize>,
    map_1: HashMap<u8, String>,
    map_2: HashMap<u16, String>,
    map_3: HashMap<u32, String>,
    map_4: HashMap<u32, String>,
}

impl ToUnicodeCMap {
    pub fn parse(data: &[u8]) -> Self {
        let mut cmap = Self::default();
        let tokens = tokenize_cmap(data);
        let mut i = 0usize;
        let mut seen_lengths: HashSet<usize> = HashSet::new();

        while i < tokens.len() {
            match tokens[i].as_str() {
                "begincodespacerange" => {
                    i += 1;
                    while i + 1 < tokens.len() && tokens[i] != "endcodespacerange" {
                        if let (Some(lo_bytes), Some(hi_bytes)) =
                            (parse_cmap_hex(&tokens[i]), parse_cmap_hex(&tokens[i + 1]))
                            && lo_bytes.len() == hi_bytes.len()
                            && matches!(lo_bytes.len(), 1..=4)
                        {
                            let len = lo_bytes.len();
                            seen_lengths.insert(len);
                            cmap.codespaces.push(CodespaceRange {
                                low: bytes_to_u32_be(&lo_bytes),
                                high: bytes_to_u32_be(&hi_bytes),
                                byte_len: len,
                            });
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                }
                "beginbfchar" => {
                    i += 1;
                    while i + 1 < tokens.len() && tokens[i] != "endbfchar" {
                        if let (Some(src), Some(dst)) =
                            (parse_cmap_hex(&tokens[i]), parse_cmap_hex(&tokens[i + 1]))
                        {
                            let decoded = decode_utf16be_hex_bytes(&dst);
                            if !decoded.is_empty() {
                                cmap.insert_code(&src, decoded, &mut seen_lengths);
                            }
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                }
                "beginbfrange" => {
                    i += 1;
                    while i + 2 < tokens.len() && tokens[i] != "endbfrange" {
                        let Some(start_bytes) = parse_cmap_hex(&tokens[i]) else {
                            i += 1;
                            continue;
                        };
                        let Some(end_bytes) = parse_cmap_hex(&tokens[i + 1]) else {
                            i += 1;
                            continue;
                        };
                        let code_len = start_bytes.len();
                        let start_val = bytes_to_u32_be(&start_bytes);
                        let end_val = bytes_to_u32_be(&end_bytes);
                        i += 2;

                        if i >= tokens.len() {
                            break;
                        }

                        if tokens[i] == "[" {
                            i += 1;
                            let mut cur = start_val;
                            while i < tokens.len() && tokens[i] != "]" {
                                if let Some(dst) = parse_cmap_hex(&tokens[i])
                                    && cur <= end_val
                                {
                                    let decoded = decode_utf16be_hex_bytes(&dst);
                                    if !decoded.is_empty() {
                                        let src = u32_to_bytes_be(cur, code_len);
                                        cmap.insert_code(&src, decoded, &mut seen_lengths);
                                    }
                                    cur = cur.saturating_add(1);
                                }
                                i += 1;
                            }
                            if i < tokens.len() && tokens[i] == "]" {
                                i += 1;
                            }
                        } else if let Some(dst_start) = parse_cmap_hex(&tokens[i]) {
                            i += 1;
                            let count = end_val.saturating_sub(start_val).min(65_535);
                            for offset in 0..=count {
                                let code = start_val.saturating_add(offset);
                                if let Some(decoded) = increment_utf16be_bytes(&dst_start, offset) {
                                    let src = u32_to_bytes_be(code, code_len);
                                    cmap.insert_code(&src, decoded, &mut seen_lengths);
                                }
                            }
                        } else {
                            i += 1;
                        }
                    }
                }
                _ => {
                    i += 1;
                }
            }
        }

        // Order codespace ranges shortest-first for variable-width prefix matching (ISO 32000-1 §9.7.6.2).
        cmap.codespaces.sort_by_key(|r| r.byte_len);

        let mut lengths: Vec<usize> = seen_lengths.into_iter().collect();
        lengths.sort_unstable_by(|a, b| b.cmp(a));
        cmap.code_lengths = lengths;
        cmap
    }

    fn insert_code(&mut self, src: &[u8], val: String, seen_lengths: &mut HashSet<usize>) {
        match src.len() {
            1 => {
                self.map_1.insert(src[0], val);
                seen_lengths.insert(1);
            }
            2 => {
                self.map_2.insert(u16::from_be_bytes([src[0], src[1]]), val);
                seen_lengths.insert(2);
            }
            3 => {
                let k = (u32::from(src[0]) << 16) | (u32::from(src[1]) << 8) | u32::from(src[2]);
                self.map_3.insert(k, val);
                seen_lengths.insert(3);
            }
            4 => {
                self.map_4
                    .insert(u32::from_be_bytes([src[0], src[1], src[2], src[3]]), val);
                seen_lengths.insert(4);
            }
            _ => {}
        }
    }

    pub fn is_empty(&self) -> bool {
        self.map_1.is_empty()
            && self.map_2.is_empty()
            && self.map_3.is_empty()
            && self.map_4.is_empty()
    }

    fn lookup(&self, slice: &[u8]) -> Option<&str> {
        match slice.len() {
            1 => self.map_1.get(&slice[0]).map(String::as_str),
            2 => self
                .map_2
                .get(&u16::from_be_bytes([slice[0], slice[1]]))
                .map(String::as_str),
            3 => {
                let k =
                    (u32::from(slice[0]) << 16) | (u32::from(slice[1]) << 8) | u32::from(slice[2]);
                self.map_3.get(&k).map(String::as_str)
            }
            4 => self
                .map_4
                .get(&u32::from_be_bytes([
                    slice[0], slice[1], slice[2], slice[3],
                ]))
                .map(String::as_str),
            _ => None,
        }
    }

    /// Decode a raw PDF string into `(raw_code, byte_len, unicode_text)` tuples.
    pub fn decode_glyphs(&self, raw: &[u8]) -> Vec<(u32, usize, String)> {
        let mut out = Vec::with_capacity(raw.len());
        let mut pos = 0usize;
        let prefers_two = !self.map_2.is_empty() && self.map_1.is_empty();

        while pos < raw.len() {
            let rem = &raw[pos..];

            // 1. If codespace ranges were explicitly declared, match the valid codespace width first.
            if !self.codespaces.is_empty()
                && let Some(cs_len) = self
                    .codespaces
                    .iter()
                    .find(|r| r.matches(rem))
                    .map(|r| r.byte_len)
            {
                let slice = &rem[..cs_len];
                let code = bytes_to_u32_be(slice);
                if let Some(s) = self.lookup(slice) {
                    out.push((code, cs_len, s.to_string()));
                } else {
                    let fallback = fallback_unmapped_code(slice);
                    out.push((code, cs_len, fallback));
                }
                pos += cs_len;
                continue;
            }

            // 2. Otherwise try known code lengths longest-first (4, 3, 2, 1).
            let mut matched = false;
            for &len in &self.code_lengths {
                if rem.len() < len {
                    continue;
                }
                let slice = &rem[..len];
                if let Some(s) = self.lookup(slice) {
                    out.push((bytes_to_u32_be(slice), len, s.to_string()));
                    pos += len;
                    matched = true;
                    break;
                }
            }

            if !matched {
                if prefers_two && rem.len() >= 2 {
                    let slice = &rem[..2];
                    let code = bytes_to_u32_be(slice);
                    out.push((code, 2, fallback_unmapped_code(slice)));
                    pos += 2;
                } else {
                    let b = rem[0];
                    let text = if (0x20..=0x7E).contains(&b) {
                        (b as char).to_string()
                    } else {
                        String::new()
                    };
                    out.push((u32::from(b), 1, text));
                    pos += 1;
                }
            }
        }
        out
    }

    /// Decode a raw PDF string byte slice through this CMap.
    pub fn decode(&self, raw: &[u8]) -> String {
        let mut out = String::with_capacity(raw.len());
        for (_, _, s) in self.decode_glyphs(raw) {
            out.push_str(&s);
        }
        out
    }
}

fn fallback_unmapped_code(slice: &[u8]) -> String {
    match slice.len() {
        1 => {
            let b = slice[0];
            if (0x20..=0x7E).contains(&b) {
                (b as char).to_string()
            } else {
                String::new()
            }
        }
        2 => {
            let u = u16::from_be_bytes([slice[0], slice[1]]);
            if let Some(c) = char::from_u32(u32::from(u))
                && !c.is_control()
            {
                c.to_string()
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

/// Glyph width table resolved from `/Widths` (simple fonts) or `/W` + `/DW` (Type0 CIDFonts).
#[derive(Debug, Clone)]
pub struct FontWidths {
    /// True if explicit width metrics were loaded from the PDF font dictionary.
    pub has_explicit_widths: bool,
    /// Simple font `/FirstChar`.
    pub first_char: u32,
    /// Simple font `/Widths` entries in 1/1000 glyph space.
    pub simple_widths: Vec<f64>,
    /// CIDFont `/W` individual entries (`cid -> width`).
    pub cid_widths: HashMap<u32, f64>,
    /// CIDFont `/W` range entries (`(first_cid, last_cid, width)`).
    pub cid_ranges: Vec<(u32, u32, f64)>,
    /// Default width (`/DW` for CIDFont, `/MissingWidth` for simple font).
    pub default_width: f64,
    /// Scale multiplier (1.0 normally; `FontMatrix[0] * 1000.0` for Type3).
    pub unit_scale: f64,
}

impl Default for FontWidths {
    fn default() -> Self {
        Self {
            has_explicit_widths: false,
            first_char: 0,
            simple_widths: Vec::new(),
            cid_widths: HashMap::new(),
            cid_ranges: Vec::new(),
            default_width: 0.0,
            unit_scale: 1.0,
        }
    }
}

impl FontWidths {
    /// Lookup glyph width in 1000-unit text space if explicitly defined.
    pub fn lookup_width(&self, code: u32) -> Option<f64> {
        if !self.simple_widths.is_empty()
            && code >= self.first_char
            && let Some(&w) = self.simple_widths.get((code - self.first_char) as usize)
            && w > 0.0
        {
            return Some(w * self.unit_scale);
        }
        if let Some(&w) = self.cid_widths.get(&code) {
            return Some(w * self.unit_scale);
        }
        for &(lo, hi, w) in &self.cid_ranges {
            if code >= lo && code <= hi {
                return Some(w * self.unit_scale);
            }
        }
        if self.has_explicit_widths && self.default_width > 0.0 {
            return Some(self.default_width * self.unit_scale);
        }
        None
    }

    /// Estimate width of the space character in 1000-unit glyph space.
    pub fn space_width_1000(&self) -> f64 {
        self.lookup_width(0x20)
            .filter(|&w| (100.0..=800.0).contains(&w))
            .unwrap_or(280.0)
    }
}

/// Font decoding & style metadata resolved from a PDF `/Font` dictionary.
#[derive(Debug, Clone, Default)]
pub struct PdfFontInfo {
    pub base_font: String,
    pub subtype: String,
    pub bold: bool,
    pub italic: bool,
    pub monospace: bool,
    pub is_identity_cid: bool,
    pub to_unicode: Option<ToUnicodeCMap>,
    pub differences: HashMap<u8, String>,
    pub encoding: FontBaseEncoding,
    pub widths: FontWidths,
    /// Optional reverse GID -> Unicode map extracted from embedded TrueType `/FontFile2`.
    pub ttf_gid_to_char: HashMap<u16, char>,
}

impl PdfFontInfo {
    /// Clean display font name (strips PDF 6-letter subset prefix `ABCDEF+`).
    pub fn clean_family_name(&self) -> &str {
        let bytes = self.base_font.as_bytes();
        if bytes.len() > 7 && bytes[6] == b'+' && bytes[..6].iter().all(|b| b.is_ascii_uppercase())
        {
            &self.base_font[7..]
        } else {
            &self.base_font
        }
    }

    /// Decode a raw PDF string into `(code, byte_len, decoded_text)` glyph entries.
    pub fn decode_glyphs(&self, raw: &[u8]) -> Vec<(u32, usize, String)> {
        if let Some(cmap) = &self.to_unicode
            && !cmap.is_empty()
        {
            return cmap.decode_glyphs(raw);
        }
        if self.is_identity_cid && raw.len() >= 2 && raw.len().is_multiple_of(2) {
            let mut out = Vec::with_capacity(raw.len() / 2);
            for pair in raw.as_chunks::<2>().0 {
                let code = u16::from_be_bytes(*pair);
                let s = if let Some(&ch) = self.ttf_gid_to_char.get(&code) {
                    ch.to_string()
                } else {
                    decode_utf16be_hex_bytes(pair)
                };
                out.push((u32::from(code), 2, s));
            }
            return out;
        }
        let mut out = Vec::with_capacity(raw.len());
        for &b in raw {
            let text = if let Some(diff_str) = self.differences.get(&b) {
                diff_str.clone()
            } else {
                let ch = match self.encoding {
                    FontBaseEncoding::WinAnsi | FontBaseEncoding::Identity => win_ansi_decode(b),
                    FontBaseEncoding::MacRoman => mac_roman_decode(b),
                    FontBaseEncoding::Standard => standard_encoding_decode(b),
                    FontBaseEncoding::PdfDoc => pdf_doc_decode(b),
                    FontBaseEncoding::Symbol => symbol_encoding_decode(b),
                    FontBaseEncoding::ZapfDingbats => zapf_dingbats_decode(b),
                };
                if ch != '\0' {
                    ch.to_string()
                } else {
                    String::new()
                }
            };
            out.push((u32::from(b), 1, text));
        }
        out
    }

    /// Decode a raw PDF string byte slice to Unicode text.
    pub fn decode_text(&self, raw: &[u8]) -> String {
        let mut out = String::with_capacity(raw.len());
        for (_, _, s) in self.decode_glyphs(raw) {
            out.push_str(&s);
        }
        out
    }

    /// Decode a raw PDF string and compute its exact horizontal advance in text space
    /// using `/Widths` / `/W` metrics when present, honoring `font_size`, `horiz_scale`,
    /// `char_spacing`, and `word_spacing` (ISO 32000-1 §9.4.4).
    pub fn decode_and_advance(
        &self,
        raw: &[u8],
        font_size: f64,
        horiz_scale: f64,
        char_spacing: f64,
        word_spacing: f64,
    ) -> (String, f64) {
        let glyphs = self.decode_glyphs(raw);
        let scale = horiz_scale / 100.0;
        let mut text = String::with_capacity(raw.len());
        let mut advance = 0.0f64;

        for (code, byte_len, piece) in glyphs {
            let w0 = if let Some(w_1000) = self.widths.lookup_width(code) {
                (w_1000 / 1000.0) * font_size
            } else {
                heuristic_piece_width(&piece, font_size)
            };
            // Per ISO 32000-1 §9.3.3: Tw applies ONLY to single-byte code 0x20.
            let tw = if byte_len == 1 && code == 0x20 {
                word_spacing
            } else {
                0.0
            };
            advance += (w0 + char_spacing + tw) * scale;
            text.push_str(&piece);
        }
        (text, advance)
    }
}

fn heuristic_piece_width(piece: &str, font_size: f64) -> f64 {
    if piece.is_empty() {
        return 0.5 * font_size;
    }
    let mut sum = 0.0;
    for ch in piece.chars() {
        let em = if ch == ' ' {
            0.28
        } else if matches!(
            ch,
            'i' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '!' | '|'
        ) {
            0.30
        } else if ch.is_ascii() {
            0.54
        } else {
            1.0
        };
        sum += em * font_size;
    }
    sum
}

/// Resolve a `/Font` dictionary into a complete `PdfFontInfo` including CMap, encodings,
/// `/Differences`, `/Widths`/`/W`/`/DW`, descriptor flags, and optional TrueType cmap fallback.
pub fn load_font_info(doc: &PdfDocument, font_obj: &PdfObj) -> PdfFontInfo {
    let Some(dict) = doc.resolve(font_obj).and_then(PdfObj::as_dict) else {
        return PdfFontInfo::default();
    };
    let subtype = dict
        .get("Subtype")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .unwrap_or("Type1")
        .to_string();
    let base_font = dict
        .get("BaseFont")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .unwrap_or("Helvetica")
        .to_string();

    let lower = base_font.to_ascii_lowercase();
    let mut bold = lower.contains("bold")
        || lower.contains("black")
        || lower.contains("heavy")
        || lower.contains("demi")
        || lower.contains("semibold")
        || lower.contains("medi");
    let mut italic = lower.contains("italic")
        || lower.contains("oblique")
        || lower.contains("slant")
        || lower.ends_with("-it");
    let mut monospace = lower.contains("courier")
        || lower.contains("mono")
        || lower.contains("consolas")
        || lower.contains("d2coding");

    let to_unicode = dict
        .get("ToUnicode")
        .and_then(|v| doc.decode_stream_obj(v).ok())
        .map(|bytes| ToUnicodeCMap::parse(&bytes));

    // Default encoding based on standard font name (Symbol / ZapfDingbats / Standard / WinAnsi).
    let mut encoding = if lower == "symbol" || lower.ends_with("+symbol") {
        FontBaseEncoding::Symbol
    } else if lower == "zapfdingbats" || lower.ends_with("+zapfdingbats") {
        FontBaseEncoding::ZapfDingbats
    } else {
        FontBaseEncoding::WinAnsi
    };
    let mut is_identity_cid = false;
    let mut differences: HashMap<u8, String> = HashMap::new();

    if let Some(enc_obj) = dict.get("Encoding").and_then(|v| doc.resolve(v)) {
        match enc_obj {
            PdfObj::Name(name) => match name.as_str() {
                "MacRomanEncoding" => encoding = FontBaseEncoding::MacRoman,
                "WinAnsiEncoding" => encoding = FontBaseEncoding::WinAnsi,
                "StandardEncoding" => encoding = FontBaseEncoding::Standard,
                "PDFDocEncoding" => encoding = FontBaseEncoding::PdfDoc,
                "Identity-H" | "Identity-V" => {
                    encoding = FontBaseEncoding::Identity;
                    is_identity_cid = true;
                }
                _ => {}
            },
            PdfObj::Dict(enc_dict) => {
                if let Some(base) = enc_dict
                    .get("BaseEncoding")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_name)
                {
                    match base {
                        "MacRomanEncoding" => encoding = FontBaseEncoding::MacRoman,
                        "WinAnsiEncoding" => encoding = FontBaseEncoding::WinAnsi,
                        "StandardEncoding" => encoding = FontBaseEncoding::Standard,
                        "PDFDocEncoding" => encoding = FontBaseEncoding::PdfDoc,
                        _ => {}
                    }
                }
                if let Some(diffs) = enc_dict
                    .get("Differences")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_array)
                {
                    let mut code = 0u32;
                    for entry in diffs {
                        match doc.resolve(entry).unwrap_or(entry) {
                            PdfObj::Int(n) if *n >= 0 => code = *n as u32,
                            PdfObj::Name(gname) => {
                                if code <= 255
                                    && let Some(u) = glyph_name_to_unicode(gname)
                                {
                                    differences.insert(code as u8, u);
                                }
                                code = code.saturating_add(1);
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let mut widths = FontWidths::default();
    let mut ttf_gid_to_char = HashMap::new();

    // Scale for Type3 fonts (`/FontMatrix`).
    if subtype == "Type3"
        && let Some(mat) = dict
            .get("FontMatrix")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_array)
        && let Some(sx) = mat
            .first()
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_f64)
        && sx.abs() > 1e-6
    {
        widths.unit_scale = sx.abs() * 1000.0;
    }

    // Simple font `/FirstChar` & `/Widths`.
    if let Some(w_arr) = dict
        .get("Widths")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
    {
        let first_char = dict
            .get("FirstChar")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_i64)
            .unwrap_or(0)
            .max(0) as u32;
        widths.first_char = first_char;
        widths.simple_widths = w_arr
            .iter()
            .map(|v| {
                doc.resolve(v)
                    .and_then(PdfObj::as_f64)
                    .unwrap_or(0.0)
                    .max(0.0)
            })
            .collect();
        if !widths.simple_widths.is_empty() {
            widths.has_explicit_widths = true;
        }
    }

    // Inspect `/FontDescriptor` on simple font.
    if let Some(fd) = dict
        .get("FontDescriptor")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)
    {
        apply_font_descriptor(
            doc,
            fd,
            &mut bold,
            &mut italic,
            &mut monospace,
            &mut widths,
            to_unicode.is_none(),
            &mut ttf_gid_to_char,
        );
    }

    // Composite Type0 `/DescendantFonts` (CIDFontType0 / CIDFontType2) `/W`, `/DW`, `/FontDescriptor`.
    if subtype == "Type0"
        && let Some(desc_arr) = dict
            .get("DescendantFonts")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_array)
        && let Some(cid_dict) = desc_arr
            .first()
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
    {
        if let Some(dw) = cid_dict
            .get("DW")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_f64)
        {
            widths.default_width = dw.max(0.0);
            widths.has_explicit_widths = true;
        } else {
            widths.default_width = 1000.0;
        }
        if let Some(w_arr) = cid_dict
            .get("W")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_array)
        {
            parse_cid_w_array(doc, w_arr, &mut widths);
            widths.has_explicit_widths = true;
        }
        if let Some(fd) = cid_dict
            .get("FontDescriptor")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
        {
            apply_font_descriptor(
                doc,
                fd,
                &mut bold,
                &mut italic,
                &mut monospace,
                &mut widths,
                to_unicode.is_none(),
                &mut ttf_gid_to_char,
            );
        }
    }

    PdfFontInfo {
        base_font,
        subtype,
        bold,
        italic,
        monospace,
        is_identity_cid,
        to_unicode,
        differences,
        encoding,
        widths,
        ttf_gid_to_char,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_font_descriptor(
    doc: &PdfDocument,
    fd: &BTreeMap<String, PdfObj>,
    bold: &mut bool,
    italic: &mut bool,
    monospace: &mut bool,
    widths: &mut FontWidths,
    want_ttf_cmap: bool,
    ttf_gid_to_char: &mut HashMap<u16, char>,
) {
    if let Some(flags) = fd
        .get("Flags")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_i64)
    {
        if (flags & 1) != 0 {
            *monospace = true;
        }
        if (flags & 64) != 0 {
            *italic = true;
        }
        if (flags & (1 << 18)) != 0 {
            *bold = true;
        }
    }
    if let Some(weight) = fd
        .get("FontWeight")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_f64)
        && weight >= 600.0
    {
        *bold = true;
    }
    if let Some(angle) = fd
        .get("ItalicAngle")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_f64)
        && angle.abs() > 1.0
    {
        *italic = true;
    }
    if widths.default_width == 0.0
        && let Some(mw) = fd
            .get("MissingWidth")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_f64)
        && mw > 0.0
    {
        widths.default_width = mw;
    }
    if want_ttf_cmap
        && ttf_gid_to_char.is_empty()
        && let Some(ff2) = fd.get("FontFile2")
        && let Ok(ttf_bytes) = doc.decode_stream_obj(ff2)
    {
        load_ttf_reverse_cmap(&ttf_bytes, ttf_gid_to_char);
    }
}

fn load_ttf_reverse_cmap(ttf_bytes: &[u8], out: &mut HashMap<u16, char>) {
    let Ok(face) = ttf_parser::Face::parse(ttf_bytes, 0) else {
        return;
    };
    let Some(cmap) = face.tables().cmap else {
        return;
    };
    for subtable in cmap.subtables {
        if !subtable.is_unicode() {
            continue;
        }
        subtable.codepoints(|cp| {
            if let Some(ch) = char::from_u32(cp)
                && let Some(gid) = subtable.glyph_index(cp)
                && gid.0 != 0
            {
                out.entry(gid.0).or_insert(ch);
            }
        });
    }
}

/// Parse CIDFont `/W` array per ISO 32000-1 §9.7.4.3:
/// - `c [w1 w2 ... wn]` -> `cid_widths`
/// - `c_first c_last w` -> `cid_ranges`
fn parse_cid_w_array(doc: &PdfDocument, arr: &[PdfObj], widths: &mut FontWidths) {
    let mut i = 0usize;
    while i + 1 < arr.len() {
        let Some(c_first) = doc.resolve(&arr[i]).and_then(PdfObj::as_i64) else {
            i += 1;
            continue;
        };
        if c_first < 0 {
            i += 1;
            continue;
        }
        let next = doc.resolve(&arr[i + 1]).unwrap_or(&arr[i + 1]);
        match next {
            PdfObj::Array(w_list) => {
                for (offset, w_obj) in w_list.iter().enumerate() {
                    if let Some(w) = doc.resolve(w_obj).and_then(PdfObj::as_f64) {
                        widths
                            .cid_widths
                            .insert((c_first as u32).saturating_add(offset as u32), w.max(0.0));
                    }
                }
                i += 2;
            }
            PdfObj::Int(c_last) => {
                if i + 2 < arr.len()
                    && *c_last >= c_first
                    && let Some(w) = doc.resolve(&arr[i + 2]).and_then(PdfObj::as_f64)
                {
                    widths
                        .cid_ranges
                        .push((c_first as u32, *c_last as u32, w.max(0.0)));
                }
                i += 3;
            }
            _ => {
                i += 1;
            }
        }
    }
}

/// Decode PDF metadata / text strings (UTF-16BE BOM, UTF-8 BOM, or PDFDocEncoding).
pub fn decode_pdf_text_string(raw: &[u8]) -> String {
    if raw.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16be_hex_bytes(&raw[2..]);
    }
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&raw[3..]).into_owned();
    }
    raw.iter()
        .map(|&b| pdf_doc_decode(b))
        .filter(|&c| c != '\0')
        .collect()
}

pub fn decode_utf16be_hex_bytes(bytes: &[u8]) -> String {
    if bytes.len() == 1 {
        return char::from_u32(u32::from(bytes[0]))
            .map(|c| c.to_string())
            .unwrap_or_default();
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes(*c))
        .collect();
    char::decode_utf16(units)
        .filter_map(|r| r.ok())
        .filter(|&c| c != '\0')
        .collect()
}

fn increment_utf16be_bytes(base: &[u8], offset: u32) -> Option<String> {
    if base.is_empty() {
        return None;
    }
    let mut buf = base.to_vec();
    if buf.len() >= 4 {
        // Check if trailing 4 bytes form a UTF-16 surrogate pair.
        let hi_idx = buf.len() - 4;
        let hi = u16::from_be_bytes([buf[hi_idx], buf[hi_idx + 1]]);
        let lo = u16::from_be_bytes([buf[hi_idx + 2], buf[hi_idx + 3]]);
        if (0xD800..=0xDBFF).contains(&hi) && (0xDC00..=0xDFFF).contains(&lo) {
            let scalar = 0x10000 + (((u32::from(hi) - 0xD800) << 10) | (u32::from(lo) - 0xDC00));
            let next_scalar = scalar.checked_add(offset)?;
            let ch = char::from_u32(next_scalar)?;
            let mut enc = [0u16; 2];
            let units = ch.encode_utf16(&mut enc);
            if units.len() == 2 {
                let b0 = units[0].to_be_bytes();
                let b1 = units[1].to_be_bytes();
                buf[hi_idx..hi_idx + 2].copy_from_slice(&b0);
                buf[hi_idx + 2..hi_idx + 4].copy_from_slice(&b1);
                return Some(decode_utf16be_hex_bytes(&buf));
            }
        }
    }
    if buf.len() >= 2 {
        let last_idx = buf.len() - 2;
        let last_unit = u16::from_be_bytes([buf[last_idx], buf[last_idx + 1]]);
        let next_unit = u32::from(last_unit).checked_add(offset)?;
        if next_unit > 0xFFFF {
            return None;
        }
        let be = (next_unit as u16).to_be_bytes();
        buf[last_idx] = be[0];
        buf[last_idx + 1] = be[1];
        Some(decode_utf16be_hex_bytes(&buf))
    } else {
        let next = u32::from(buf[0]).checked_add(offset)?;
        char::from_u32(next).map(|c| c.to_string())
    }
}

fn tokenize_cmap(data: &[u8]) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let b = data[i];
        if is_pdf_ws(b) {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < data.len() && data[i] != b'\n' && data[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'<' {
            let start = i;
            i += 1;
            while i < data.len() && data[i] != b'>' {
                i += 1;
            }
            if i < data.len() {
                i += 1;
            }
            tokens.push(String::from_utf8_lossy(&data[start..i]).into_owned());
        } else if b == b'[' || b == b']' {
            tokens.push((b as char).to_string());
            i += 1;
        } else {
            let start = i;
            while i < data.len() && !is_pdf_ws(data[i]) && !is_pdf_delim(data[i]) {
                i += 1;
            }
            if i > start {
                tokens.push(String::from_utf8_lossy(&data[start..i]).into_owned());
            } else {
                i += 1;
            }
        }
    }
    tokens
}

fn parse_cmap_hex(tok: &str) -> Option<Vec<u8>> {
    let inner = tok.strip_prefix('<')?.strip_suffix('>')?;
    let mut out = Vec::with_capacity(inner.len() / 2);
    let mut high: Option<u8> = None;
    for b in inner.bytes() {
        if is_pdf_ws(b) {
            continue;
        }
        let n = hex_nibble(b)?;
        if let Some(h) = high.take() {
            out.push((h << 4) | n);
        } else {
            high = Some(n);
        }
    }
    if let Some(h) = high {
        out.push(h << 4);
    }
    Some(out)
}

fn bytes_to_u32_be(b: &[u8]) -> u32 {
    let mut v = 0u32;
    for &byte in b {
        v = (v << 8) | u32::from(byte);
    }
    v
}

fn u32_to_bytes_be(val: u32, len: usize) -> Vec<u8> {
    let be = val.to_be_bytes();
    let take = len.min(4);
    be[4 - take..].to_vec()
}

#[inline]
fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

#[inline]
fn is_pdf_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ============================================================================
// Standard PDF 1.7 Encodings (ISO 32000-1 Annex D)
// ============================================================================

/// WinAnsiEncoding (Windows Code Page 1252 / ISO 32000-1 Annex D.2).
pub fn win_ansi_decode(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        other => other as char,
    }
}

/// PDFDocEncoding (ISO 32000-1 Annex D.2).
pub fn pdf_doc_decode(b: u8) -> char {
    match b {
        0x18 => '\u{02D8}',
        0x19 => '\u{02C7}',
        0x1A => '\u{02C6}',
        0x1B => '\u{02D9}',
        0x1C => '\u{02DD}',
        0x1D => '\u{02DB}',
        0x1E => '\u{02DA}',
        0x1F => '\u{02DC}',
        0x80 => '\u{2022}',
        0x81 => '\u{2020}',
        0x82 => '\u{2021}',
        0x83 => '\u{2026}',
        0x84 => '\u{2014}',
        0x85 => '\u{2013}',
        0x86 => '\u{0192}',
        0x87 => '\u{2044}',
        0x88 => '\u{2039}',
        0x89 => '\u{203A}',
        0x8A => '\u{2212}',
        0x8B => '\u{2030}',
        0x8C => '\u{201E}',
        0x8D => '\u{201C}',
        0x8E => '\u{201D}',
        0x8F => '\u{2018}',
        0x90 => '\u{2019}',
        0x91 => '\u{201A}',
        0x92 => '\u{2122}',
        0x93 => '\u{FB01}',
        0x94 => '\u{FB02}',
        0x95 => '\u{0141}',
        0x96 => '\u{0152}',
        0x97 => '\u{0160}',
        0x98 => '\u{0178}',
        0x99 => '\u{017D}',
        0x9A => '\u{0131}',
        0x9B => '\u{0142}',
        0x9C => '\u{0153}',
        0x9D => '\u{0161}',
        0x9E => '\u{017E}',
        0xA0 => '\u{20AC}',
        other => other as char,
    }
}

/// Complete MacRomanEncoding (ISO 32000-1 Annex D.2).
pub fn mac_roman_decode(b: u8) -> char {
    if b < 0x80 {
        return b as char;
    }
    const HIGH: [char; 128] = [
        '\u{00C4}', '\u{00C5}', '\u{00C7}', '\u{00C9}', '\u{00D1}', '\u{00D6}', '\u{00DC}',
        '\u{00E1}', '\u{00E0}', '\u{00E2}', '\u{00E4}', '\u{00E3}', '\u{00E5}', '\u{00E7}',
        '\u{00E9}', '\u{00E8}', '\u{00EA}', '\u{00EB}', '\u{00ED}', '\u{00EC}', '\u{00EE}',
        '\u{00EF}', '\u{00F1}', '\u{00F3}', '\u{00F2}', '\u{00F4}', '\u{00F6}', '\u{00F5}',
        '\u{00FA}', '\u{00F9}', '\u{00FB}', '\u{00FC}', '\u{2020}', '\u{00B0}', '\u{00A2}',
        '\u{00A3}', '\u{00A7}', '\u{2022}', '\u{00B6}', '\u{00DF}', '\u{00AE}', '\u{00A9}',
        '\u{2122}', '\u{00B4}', '\u{00A8}', '\u{2260}', '\u{00C6}', '\u{00D8}', '\u{221E}',
        '\u{00B1}', '\u{2264}', '\u{2265}', '\u{00A5}', '\u{00B5}', '\u{2202}', '\u{2211}',
        '\u{220F}', '\u{03C0}', '\u{222B}', '\u{00AA}', '\u{00BA}', '\u{03A9}', '\u{00E6}',
        '\u{00F8}', '\u{00BF}', '\u{00A1}', '\u{00AC}', '\u{221A}', '\u{0192}', '\u{2248}',
        '\u{2206}', '\u{00AB}', '\u{00BB}', '\u{2026}', '\u{00A0}', '\u{00C0}', '\u{00C3}',
        '\u{00D5}', '\u{0152}', '\u{0153}', '\u{2013}', '\u{2014}', '\u{201C}', '\u{201D}',
        '\u{2018}', '\u{2019}', '\u{00F7}', '\u{25CA}', '\u{00FF}', '\u{0178}', '\u{2044}',
        '\u{20AC}', '\u{2039}', '\u{203A}', '\u{FB01}', '\u{FB02}', '\u{2021}', '\u{00B7}',
        '\u{201A}', '\u{201E}', '\u{2030}', '\u{00C2}', '\u{00CA}', '\u{00C1}', '\u{00CB}',
        '\u{00C8}', '\u{00CD}', '\u{00CE}', '\u{00CF}', '\u{00CC}', '\u{00D3}', '\u{00D4}',
        '\u{F8FF}', '\u{00D2}', '\u{00DA}', '\u{00DB}', '\u{00D9}', '\u{0131}', '\u{02C6}',
        '\u{02DC}', '\u{00AF}', '\u{02D8}', '\u{02D9}', '\u{02DA}', '\u{00B8}', '\u{02DD}',
        '\u{02DB}', '\u{02C7}',
    ];
    HIGH[(b - 0x80) as usize]
}

/// Complete Adobe StandardEncoding (ISO 32000-1 Annex D.2).
pub fn standard_encoding_decode(b: u8) -> char {
    match b {
        0x27 => '\u{2019}',
        0x60 => '\u{2018}',
        0x00..=0x7F => b as char,
        0xA1 => '\u{00A1}',
        0xA2 => '\u{00A2}',
        0xA3 => '\u{00A3}',
        0xA4 => '\u{2044}',
        0xA5 => '\u{00A5}',
        0xA6 => '\u{0192}',
        0xA7 => '\u{00A7}',
        0xA8 => '\u{00A4}',
        0xA9 => '\'',
        0xAA => '\u{201C}',
        0xAB => '\u{00AB}',
        0xAC => '\u{2039}',
        0xAD => '\u{203A}',
        0xAE => '\u{FB01}',
        0xAF => '\u{FB02}',
        0xB1 => '\u{2013}',
        0xB2 => '\u{2020}',
        0xB3 => '\u{2021}',
        0xB4 => '\u{00B7}',
        0xB6 => '\u{00B6}',
        0xB7 => '\u{2022}',
        0xB8 => '\u{201A}',
        0xB9 => '\u{201E}',
        0xBA => '\u{201D}',
        0xBB => '\u{00BB}',
        0xBC => '\u{2026}',
        0xBD => '\u{2030}',
        0xBF => '\u{00BF}',
        0xC1 => '`',
        0xC2 => '\u{00B4}',
        0xC3 => '\u{02C6}',
        0xC4 => '\u{02DC}',
        0xC5 => '\u{00AF}',
        0xC6 => '\u{02D8}',
        0xC7 => '\u{02D9}',
        0xC8 => '\u{00A8}',
        0xCA => '\u{02DA}',
        0xCB => '\u{00B8}',
        0xCD => '\u{02DD}',
        0xCE => '\u{02DB}',
        0xCF => '\u{02C7}',
        0xD0 => '\u{2014}',
        0xE1 => '\u{00C6}',
        0xE3 => '\u{00AA}',
        0xE8 => '\u{0141}',
        0xE9 => '\u{00D8}',
        0xEA => '\u{0152}',
        0xEB => '\u{00BA}',
        0xF1 => '\u{00E6}',
        0xF5 => '\u{0131}',
        0xF8 => '\u{0142}',
        0xF9 => '\u{00F8}',
        0xFA => '\u{0153}',
        0xFB => '\u{00DF}',
        _ => '\0',
    }
}

/// Symbol font encoding (ISO 32000-1 Annex D.5).
pub fn symbol_encoding_decode(b: u8) -> char {
    match b {
        0x20 => ' ',
        0x21 => '!',
        0x22 => '\u{2200}', // forall
        0x23 => '#',
        0x24 => '\u{2203}', // exist
        0x25 => '%',
        0x26 => '&',
        0x27 => '\u{220D}', // suchthat
        0x28 => '(',
        0x29 => ')',
        0x2A => '\u{2217}', // asteriskmath
        0x2B => '+',
        0x2C => ',',
        0x2D => '\u{2212}', // minus
        0x2E => '.',
        0x2F => '/',
        0x30..=0x39 => b as char,
        0x3A => ':',
        0x3B => ';',
        0x3C => '<',
        0x3D => '=',
        0x3E => '>',
        0x3F => '?',
        0x40 => '\u{2245}', // congruent
        0x41 => '\u{0391}', // Alpha
        0x42 => '\u{0392}', // Beta
        0x43 => '\u{03A7}', // Chi
        0x44 => '\u{0394}', // Delta
        0x45 => '\u{0395}', // Epsilon
        0x46 => '\u{03A6}', // Phi
        0x47 => '\u{0393}', // Gamma
        0x48 => '\u{0397}', // Eta
        0x49 => '\u{0399}', // Iota
        0x4A => '\u{03D1}', // theta1
        0x4B => '\u{039A}', // Kappa
        0x4C => '\u{039B}', // Lambda
        0x4D => '\u{039C}', // Mu
        0x4E => '\u{039D}', // Nu
        0x4F => '\u{039F}', // Omicron
        0x50 => '\u{03A0}', // Pi
        0x51 => '\u{0398}', // Theta
        0x52 => '\u{03A1}', // Rho
        0x53 => '\u{03A3}', // Sigma
        0x54 => '\u{03A4}', // Tau
        0x55 => '\u{03A5}', // Upsilon
        0x56 => '\u{03C2}', // sigma1
        0x57 => '\u{03A9}', // Omega
        0x58 => '\u{039E}', // Xi
        0x59 => '\u{03A8}', // Psi
        0x5A => '\u{0396}', // Zeta
        0x5B => '[',
        0x5C => '\u{2234}', // therefore
        0x5D => ']',
        0x5E => '\u{22A5}', // perpendicular
        0x5F => '_',
        0x61 => '\u{03B1}', // alpha
        0x62 => '\u{03B2}', // beta
        0x63 => '\u{03C7}', // chi
        0x64 => '\u{03B4}', // delta
        0x65 => '\u{03B5}', // epsilon
        0x66 => '\u{03C6}', // phi
        0x67 => '\u{03B3}', // gamma
        0x68 => '\u{03B7}', // eta
        0x69 => '\u{03B9}', // iota
        0x6A => '\u{03D5}', // phi1
        0x6B => '\u{03BA}', // kappa
        0x6C => '\u{03BB}', // lambda
        0x6D => '\u{03BC}', // mu
        0x6E => '\u{03BD}', // nu
        0x6F => '\u{03BF}', // omicron
        0x70 => '\u{03C0}', // pi
        0x71 => '\u{03B8}', // theta
        0x72 => '\u{03C1}', // rho
        0x73 => '\u{03C3}', // sigma
        0x74 => '\u{03C4}', // tau
        0x75 => '\u{03C5}', // upsilon
        0x76 => '\u{03D6}', // omega1
        0x77 => '\u{03C9}', // omega
        0x78 => '\u{03BE}', // xi
        0x79 => '\u{03C8}', // psi
        0x7A => '\u{03B6}', // zeta
        0x7B => '{',
        0x7C => '|',
        0x7D => '}',
        0x7E => '~',
        0xA0 => '\u{20AC}', // Euro
        0xA2 => '\u{2032}', // minute/prime
        0xA3 => '\u{2264}', // lessequal
        0xA4 => '\u{2044}', // fraction
        0xA5 => '\u{221E}', // infinity
        0xA6 => '\u{0192}', // florin
        0xAB => '\u{2194}', // arrowboth
        0xAC => '\u{2190}', // arrowleft
        0xAD => '\u{2191}', // arrowup
        0xAE => '\u{2192}', // arrowright
        0xAF => '\u{2193}', // arrowdown
        0xB0 => '\u{00B0}', // degree
        0xB1 => '\u{00B1}', // plusminus
        0xB2 => '\u{2033}', // second
        0xB3 => '\u{2265}', // greaterequal
        0xB4 => '\u{00D7}', // multiply
        0xB5 => '\u{221D}', // proportional
        0xB6 => '\u{2202}', // partialdiff
        0xB7 => '\u{2022}', // bullet
        0xB8 => '\u{00F7}', // divide
        0xB9 => '\u{2260}', // notequal
        0xBA => '\u{2261}', // equivalence
        0xBB => '\u{2248}', // approxequal
        0xBC => '\u{2026}', // ellipsis
        0xC4 => '\u{2297}', // circlemultiply
        0xC5 => '\u{2295}', // circleplus
        0xC6 => '\u{2205}', // emptyset
        0xC7 => '\u{2229}', // intersection
        0xC8 => '\u{222A}', // union
        0xC9 => '\u{2283}', // propersuperset
        0xCA => '\u{2287}', // reflexsuperset
        0xCB => '\u{2284}', // notsubset
        0xCC => '\u{2282}', // propersubset
        0xCD => '\u{2286}', // reflexsubset
        0xCE => '\u{2208}', // element
        0xCF => '\u{2209}', // notelement
        0xD0 => '\u{2220}', // angle
        0xD1 => '\u{2207}', // gradient
        0xD5 => '\u{220F}', // product
        0xD6 => '\u{221A}', // radical
        0xD7 => '\u{22C5}', // dotmath
        0xD8 => '\u{00AC}', // logicalnot
        0xD9 => '\u{2227}', // logicaland
        0xDA => '\u{2228}', // logicalor
        0xDB => '\u{21D4}', // arrowdblboth
        0xDC => '\u{21D0}', // arrowdblleft
        0xDD => '\u{21D1}', // arrowdblup
        0xDE => '\u{21D2}', // arrowdblright
        0xDF => '\u{21D3}', // arrowdbldown
        0xE5 => '\u{2211}', // summation
        0xF2 => '\u{222B}', // integral
        _ => '\0',
    }
}

/// ZapfDingbats encoding (ISO 32000-1 Annex D.6).
pub fn zapf_dingbats_decode(b: u8) -> char {
    match b {
        0x20 => ' ',
        0x21..=0x7E => char::from_u32(0x2700 + u32::from(b - 0x20)).unwrap_or('\0'),
        0xA1..=0xAE => char::from_u32(0x2760 + u32::from(b - 0xA0)).unwrap_or('\0'),
        0xAF..=0xDF => char::from_u32(0x2760 + u32::from(b - 0xA0)).unwrap_or('\0'),
        _ => '\0',
    }
}

// ============================================================================
// Adobe Glyph List (AGL) & Glyph-Name → Unicode Resolution
// ============================================================================

/// Resolve an Adobe Glyph List (AGL) glyph name (including ligatures, `.variant` suffixes,
/// underscore composites `f_i`, `uniXXXX`, and `uXXXXX`) to a Unicode string.
pub fn glyph_name_to_unicode(raw_name: &str) -> Option<String> {
    // 1. Strip `.variant` suffix per AGL specification (e.g., `fi.liga` -> `fi`, `A.sc` -> `A`).
    let base = raw_name.split('.').next().unwrap_or(raw_name);
    if base.is_empty() {
        return None;
    }

    // 2. Direct lookup first (handles standard names & known ligatures).
    if let Some(s) = lookup_agl_single(base) {
        return Some(s);
    }

    // 3. Underscore-separated ligature decomposition (e.g., `f_i`, `f_f_l`).
    if base.contains('_') {
        let mut combined = String::new();
        for part in base.split('_') {
            let resolved = lookup_agl_single(part)?;
            combined.push_str(&resolved);
        }
        if !combined.is_empty() {
            return Some(combined);
        }
    }

    None
}

fn lookup_agl_single(name: &str) -> Option<String> {
    // `uniXXXX` or multi-codepoint `uniXXXXYYYY...` (each 4 uppercase hex digits).
    if let Some(rest) = name.strip_prefix("uni")
        && !rest.is_empty()
        && rest.len().is_multiple_of(4)
        && rest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let mut out = String::new();
        for chunk in rest.as_bytes().as_chunks::<4>().0 {
            let s = std::str::from_utf8(chunk).ok()?;
            let code = u32::from_str_radix(s, 16).ok()?;
            out.push(char::from_u32(code)?);
        }
        if !out.is_empty() {
            return Some(out);
        }
    }

    // `uXXXX` .. `uXXXXXX` (4 to 6 hex digits).
    if let Some(rest) = name.strip_prefix('u')
        && (4..=6).contains(&rest.len())
        && rest.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(code) = u32::from_str_radix(rest, 16)
        && let Some(ch) = char::from_u32(code)
    {
        return Some(ch.to_string());
    }

    // Single ASCII letter (A-Z, a-z)
    if name.len() == 1
        && let Some(ch) = name.chars().next()
        && ch.is_ascii_alphanumeric()
    {
        return Some(ch.to_string());
    }

    // Multi-character ligatures
    let lig: Option<&str> = match name {
        "fi" | "f_i" => Some("fi"),
        "fl" | "f_l" => Some("fl"),
        "ff" | "f_f" => Some("ff"),
        "ffi" | "f_f_i" => Some("ffi"),
        "ffl" | "f_f_l" => Some("ffl"),
        "st" => Some("st"),
        "ct" => Some("ct"),
        "IJ" => Some("IJ"),
        "ij" => Some("ij"),
        _ => None,
    };
    if let Some(s) = lig {
        return Some(s.to_string());
    }

    // Single-character AGL table
    let ch: Option<char> = match name {
        // Digits
        "zero" => Some('0'),
        "one" => Some('1'),
        "two" => Some('2'),
        "three" => Some('3'),
        "four" => Some('4'),
        "five" => Some('5'),
        "six" => Some('6'),
        "seven" => Some('7'),
        "eight" => Some('8'),
        "nine" => Some('9'),
        // ASCII Punctuation & Symbols
        "space" | "nbspace" | "nonbreakingspace" => Some(' '),
        "exclam" => Some('!'),
        "quotedbl" => Some('"'),
        "numbersign" => Some('#'),
        "dollar" => Some('$'),
        "percent" => Some('%'),
        "ampersand" => Some('&'),
        "quotesingle" => Some('\''),
        "parenleft" => Some('('),
        "parenright" => Some(')'),
        "asterisk" => Some('*'),
        "plus" => Some('+'),
        "comma" => Some(','),
        "hyphen" | "sfthyphen" => Some('-'),
        "period" => Some('.'),
        "slash" => Some('/'),
        "colon" => Some(':'),
        "semicolon" => Some(';'),
        "less" => Some('<'),
        "equal" => Some('='),
        "greater" => Some('>'),
        "question" => Some('?'),
        "at" => Some('@'),
        "bracketleft" => Some('['),
        "backslash" => Some('\\'),
        "bracketright" => Some(']'),
        "asciicircum" => Some('^'),
        "underscore" => Some('_'),
        "grave" => Some('`'),
        "braceleft" => Some('{'),
        "bar" => Some('|'),
        "braceright" => Some('}'),
        "asciitilde" => Some('~'),
        // Typographic punctuation & currency
        "bullet" => Some('\u{2022}'),
        "periodcentered" => Some('\u{00B7}'),
        "endash" => Some('\u{2013}'),
        "emdash" => Some('\u{2014}'),
        "figuredash" => Some('\u{2012}'),
        "ellipsis" => Some('\u{2026}'),
        "quoteleft" => Some('\u{2018}'),
        "quoteright" => Some('\u{2019}'),
        "quotesinglbase" => Some('\u{201A}'),
        "quotedblleft" => Some('\u{201C}'),
        "quotedblright" => Some('\u{201D}'),
        "quotedblbase" => Some('\u{201E}'),
        "guilsinglleft" => Some('\u{2039}'),
        "guilsinglright" => Some('\u{203A}'),
        "guillemotleft" => Some('\u{00AB}'),
        "guillemotright" => Some('\u{00BB}'),
        "dagger" => Some('\u{2020}'),
        "daggerdbl" => Some('\u{2021}'),
        "perthousand" => Some('\u{2030}'),
        "trademark" => Some('\u{2122}'),
        "copyright" => Some('\u{00A9}'),
        "registered" => Some('\u{00AE}'),
        "section" => Some('\u{00A7}'),
        "paragraph" => Some('\u{00B6}'),
        "exclamdown" => Some('\u{00A1}'),
        "questiondown" => Some('\u{00BF}'),
        "Euro" => Some('\u{20AC}'),
        "cent" => Some('\u{00A2}'),
        "sterling" => Some('\u{00A3}'),
        "currency" => Some('\u{00A4}'),
        "yen" => Some('\u{00A5}'),
        "won" => Some('\u{20A9}'),
        "florin" => Some('\u{0192}'),
        "brokenbar" => Some('\u{00A6}'),
        "degree" => Some('\u{00B0}'),
        "plusminus" => Some('\u{00B1}'),
        "twosuperior" => Some('\u{00B2}'),
        "threesuperior" => Some('\u{00B3}'),
        "onesuperior" => Some('\u{00B9}'),
        "onequarter" => Some('\u{00BC}'),
        "onehalf" => Some('\u{00BD}'),
        "threequarters" => Some('\u{00BE}'),
        "ordfeminine" => Some('\u{00AA}'),
        "ordmasculine" => Some('\u{00BA}'),
        "fraction" => Some('\u{2044}'),
        "circumflex" => Some('\u{02C6}'),
        "tilde" => Some('\u{02DC}'),
        "macron" => Some('\u{00AF}'),
        "breve" => Some('\u{02D8}'),
        "dotaccent" => Some('\u{02D9}'),
        "dieresis" => Some('\u{00A8}'),
        "ring" => Some('\u{02DA}'),
        "cedilla" => Some('\u{00B8}'),
        "hungarumlaut" => Some('\u{02DD}'),
        "ogonek" => Some('\u{02DB}'),
        "caron" => Some('\u{02C7}'),
        "acute" => Some('\u{00B4}'),
        // Latin Extended Letters
        "Agrave" => Some('\u{00C0}'),
        "Aacute" => Some('\u{00C1}'),
        "Acircumflex" => Some('\u{00C2}'),
        "Atilde" => Some('\u{00C3}'),
        "Adieresis" => Some('\u{00C4}'),
        "Aring" => Some('\u{00C5}'),
        "AE" => Some('\u{00C6}'),
        "Ccedilla" => Some('\u{00C7}'),
        "Egrave" => Some('\u{00C8}'),
        "Eacute" => Some('\u{00C9}'),
        "Ecircumflex" => Some('\u{00CA}'),
        "Edieresis" => Some('\u{00CB}'),
        "Igrave" => Some('\u{00CC}'),
        "Iacute" => Some('\u{00CD}'),
        "Icircumflex" => Some('\u{00CE}'),
        "Idieresis" => Some('\u{00CF}'),
        "Eth" => Some('\u{00D0}'),
        "Ntilde" => Some('\u{00D1}'),
        "Ograve" => Some('\u{00D2}'),
        "Oacute" => Some('\u{00D3}'),
        "Ocircumflex" => Some('\u{00D4}'),
        "Otilde" => Some('\u{00D5}'),
        "Odieresis" => Some('\u{00D6}'),
        "Oslash" => Some('\u{00D8}'),
        "Ugrave" => Some('\u{00D9}'),
        "Uacute" => Some('\u{00DA}'),
        "Ucircumflex" => Some('\u{00DB}'),
        "Udieresis" => Some('\u{00DC}'),
        "Yacute" => Some('\u{00DD}'),
        "Thorn" => Some('\u{00DE}'),
        "germandbls" => Some('\u{00DF}'),
        "agrave" => Some('\u{00E0}'),
        "aacute" => Some('\u{00E1}'),
        "acircumflex" => Some('\u{00E2}'),
        "atilde" => Some('\u{00E3}'),
        "adieresis" => Some('\u{00E4}'),
        "aring" => Some('\u{00E5}'),
        "ae" => Some('\u{00E6}'),
        "ccedilla" => Some('\u{00E7}'),
        "egrave" => Some('\u{00E8}'),
        "eacute" => Some('\u{00E9}'),
        "ecircumflex" => Some('\u{00EA}'),
        "edieresis" => Some('\u{00EB}'),
        "igrave" => Some('\u{00EC}'),
        "iacute" => Some('\u{00ED}'),
        "icircumflex" => Some('\u{00EE}'),
        "idieresis" => Some('\u{00EF}'),
        "eth" => Some('\u{00F0}'),
        "ntilde" => Some('\u{00F1}'),
        "ograve" => Some('\u{00F2}'),
        "oacute" => Some('\u{00F3}'),
        "ocircumflex" => Some('\u{00F4}'),
        "otilde" => Some('\u{00F5}'),
        "odieresis" => Some('\u{00F6}'),
        "oslash" => Some('\u{00F8}'),
        "ugrave" => Some('\u{00F9}'),
        "uacute" => Some('\u{00FA}'),
        "ucircumflex" => Some('\u{00FB}'),
        "udieresis" => Some('\u{00FC}'),
        "yacute" => Some('\u{00FD}'),
        "thorn" => Some('\u{00FE}'),
        "ydieresis" => Some('\u{00FF}'),
        "OE" => Some('\u{0152}'),
        "oe" => Some('\u{0153}'),
        "Scaron" => Some('\u{0160}'),
        "scaron" => Some('\u{0161}'),
        "Ydieresis" => Some('\u{0178}'),
        "Zcaron" => Some('\u{017D}'),
        "zcaron" => Some('\u{017E}'),
        "Lslash" => Some('\u{0141}'),
        "lslash" => Some('\u{0142}'),
        "dotlessi" => Some('\u{0131}'),
        // Greek letters
        "Alpha" => Some('\u{0391}'),
        "Beta" => Some('\u{0392}'),
        "Gamma" => Some('\u{0393}'),
        "Delta" => Some('\u{0394}'),
        "Epsilon" => Some('\u{0395}'),
        "Zeta" => Some('\u{0396}'),
        "Eta" => Some('\u{0397}'),
        "Theta" => Some('\u{0398}'),
        "Iota" => Some('\u{0399}'),
        "Kappa" => Some('\u{039A}'),
        "Lambda" => Some('\u{039B}'),
        "Mu" => Some('\u{039C}'),
        "Nu" => Some('\u{039D}'),
        "Xi" => Some('\u{039E}'),
        "Omicron" => Some('\u{039F}'),
        "Pi" => Some('\u{03A0}'),
        "Rho" => Some('\u{03A1}'),
        "Sigma" => Some('\u{03A3}'),
        "Tau" => Some('\u{03A4}'),
        "Upsilon" => Some('\u{03A5}'),
        "Phi" => Some('\u{03A6}'),
        "Chi" => Some('\u{03A7}'),
        "Psi" => Some('\u{03A8}'),
        "Omega" => Some('\u{03A9}'),
        "alpha" => Some('\u{03B1}'),
        "beta" => Some('\u{03B2}'),
        "gamma" => Some('\u{03B3}'),
        "delta" => Some('\u{03B4}'),
        "epsilon" => Some('\u{03B5}'),
        "zeta" => Some('\u{03B6}'),
        "eta" => Some('\u{03B7}'),
        "theta" => Some('\u{03B8}'),
        "iota" => Some('\u{03B9}'),
        "kappa" => Some('\u{03BA}'),
        "lambda" => Some('\u{03BB}'),
        "mu" => Some('\u{03BC}'),
        "nu" => Some('\u{03BD}'),
        "xi" => Some('\u{03BE}'),
        "omicron" => Some('\u{03BF}'),
        "pi" => Some('\u{03C0}'),
        "rho" => Some('\u{03C1}'),
        "sigma1" | "sigmafinal" => Some('\u{03C2}'),
        "sigma" => Some('\u{03C3}'),
        "tau" => Some('\u{03C4}'),
        "upsilon" => Some('\u{03C5}'),
        "phi" => Some('\u{03C6}'),
        "chi" => Some('\u{03C7}'),
        "psi" => Some('\u{03C8}'),
        "omega" => Some('\u{03C9}'),
        // Math & Logic operators
        "minus" => Some('\u{2212}'),
        "multiply" => Some('\u{00D7}'),
        "divide" => Some('\u{00F7}'),
        "logicalnot" => Some('\u{00AC}'),
        "infinity" => Some('\u{221E}'),
        "lessequal" => Some('\u{2264}'),
        "greaterequal" => Some('\u{2265}'),
        "notequal" => Some('\u{2260}'),
        "approxequal" => Some('\u{2248}'),
        "equivalence" => Some('\u{2261}'),
        "integral" => Some('\u{222B}'),
        "summation" => Some('\u{2211}'),
        "product" => Some('\u{220F}'),
        "radical" => Some('\u{221A}'),
        "partialdiff" => Some('\u{2202}'),
        "element" => Some('\u{2208}'),
        "notelement" => Some('\u{2209}'),
        "emptyset" => Some('\u{2205}'),
        "intersection" => Some('\u{2229}'),
        "union" => Some('\u{222A}'),
        "forall" => Some('\u{2200}'),
        "exist" => Some('\u{2203}'),
        "therefore" => Some('\u{2234}'),
        "perpendicular" => Some('\u{22A5}'),
        "proportional" => Some('\u{221D}'),
        "arrowleft" => Some('\u{2190}'),
        "arrowup" => Some('\u{2191}'),
        "arrowright" => Some('\u{2192}'),
        "arrowdown" => Some('\u{2193}'),
        "arrowboth" => Some('\u{2194}'),
        "arrowdblleft" => Some('\u{21D0}'),
        "arrowdblright" => Some('\u{21D2}'),
        "arrowdblboth" => Some('\u{21D4}'),
        "lozenge" => Some('\u{25CA}'),
        _ => None,
    };
    ch.map(|c| c.to_string())
}
