use crate::model::{CharShape, UnderlineKind};
use crate::units::ColorRef;

/// Two-digit decimal lookup table for zero-division/minimal-branch integer formatting.
const DEC_LUT: &[u8; 200] = b"\
00010203040506070809\
10111213141516171819\
20212223242526272829\
30313233343536373839\
40414243444546474849\
50515253545556575859\
60616263646566676869\
70717273747576777879\
80818283848586878889\
90919293949596979899";

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// Zero-allocation fixed-point 2-decimal formatter.
/// Converts `(val * 100.0).round() as i64` directly into ASCII bytes on the stack
/// without invoking `core::fmt::float` (Ryū).
#[inline]
pub fn write_f2(out: &mut String, val: f64) {
    if !val.is_finite() {
        out.push_str("0.00");
        return;
    }
    let scaled_f = (val * 100.0).round();
    if scaled_f.abs() >= 9.0e15 {
        use std::fmt::Write as _;
        let _ = write!(out, "{val:.2}");
        return;
    }
    let scaled = scaled_f as i64;
    if scaled == 0 {
        out.push_str("0.00");
        return;
    }

    let neg = scaled < 0;
    let abs = scaled.unsigned_abs();
    let mut int_part = abs / 100;
    let frac_part = (abs % 100) as usize;

    let mut buf = [0u8; 32];
    let mut pos = buf.len();

    // Fractional two digits + decimal point
    let lut_idx = frac_part * 2;
    pos -= 2;
    buf[pos] = DEC_LUT[lut_idx];
    buf[pos + 1] = DEC_LUT[lut_idx + 1];
    pos -= 1;
    buf[pos] = b'.';

    // Integer part in 2-digit chunks
    if int_part == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while int_part >= 100 {
            let rem = (int_part % 100) as usize;
            int_part /= 100;
            let idx = rem * 2;
            pos -= 2;
            buf[pos] = DEC_LUT[idx];
            buf[pos + 1] = DEC_LUT[idx + 1];
        }
        if int_part >= 10 {
            let idx = (int_part as usize) * 2;
            pos -= 2;
            buf[pos] = DEC_LUT[idx];
            buf[pos + 1] = DEC_LUT[idx + 1];
        } else {
            pos -= 1;
            buf[pos] = b'0' + (int_part as u8);
        }
    }

    if neg {
        pos -= 1;
        buf[pos] = b'-';
    }

    if let Ok(s) = std::str::from_utf8(&buf[pos..]) {
        out.push_str(s);
    }
}

/// Zero-allocation fixed-point 3-decimal formatter (for PDF RGB `0.000..1.000` and SVG scale factors).
#[inline]
pub fn write_f3(out: &mut String, val: f64) {
    if !val.is_finite() {
        out.push_str("0.000");
        return;
    }
    let scaled_f = (val * 1000.0).round();
    if scaled_f.abs() >= 9.0e15 {
        use std::fmt::Write as _;
        let _ = write!(out, "{val:.3}");
        return;
    }
    let scaled = scaled_f as i64;
    if scaled == 0 {
        out.push_str("0.000");
        return;
    }

    let neg = scaled < 0;
    let abs = scaled.unsigned_abs();
    let mut int_part = abs / 1000;
    let frac_part = (abs % 1000) as usize;

    let mut buf = [0u8; 32];
    let mut pos = buf.len();

    // Fractional three digits + decimal point
    let last2 = (frac_part % 100) * 2;
    pos -= 2;
    buf[pos] = DEC_LUT[last2];
    buf[pos + 1] = DEC_LUT[last2 + 1];
    pos -= 1;
    buf[pos] = b'0' + ((frac_part / 100) as u8);
    pos -= 1;
    buf[pos] = b'.';

    if int_part == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while int_part >= 100 {
            let rem = (int_part % 100) as usize;
            int_part /= 100;
            let idx = rem * 2;
            pos -= 2;
            buf[pos] = DEC_LUT[idx];
            buf[pos + 1] = DEC_LUT[idx + 1];
        }
        if int_part >= 10 {
            let idx = (int_part as usize) * 2;
            pos -= 2;
            buf[pos] = DEC_LUT[idx];
            buf[pos + 1] = DEC_LUT[idx + 1];
        } else {
            pos -= 1;
            buf[pos] = b'0' + (int_part as u8);
        }
    }

    if neg {
        pos -= 1;
        buf[pos] = b'-';
    }

    if let Ok(s) = std::str::from_utf8(&buf[pos..]) {
        out.push_str(s);
    }
}

/// Zero-allocation `#RRGGBB` hex color writer.
#[inline]
pub fn write_hex_color(out: &mut String, color: ColorRef) {
    let bytes = [
        b'#',
        HEX_UPPER[(color.r >> 4) as usize],
        HEX_UPPER[(color.r & 0x0F) as usize],
        HEX_UPPER[(color.g >> 4) as usize],
        HEX_UPPER[(color.g & 0x0F) as usize],
        HEX_UPPER[(color.b >> 4) as usize],
        HEX_UPPER[(color.b & 0x0F) as usize],
    ];
    if let Ok(s) = std::str::from_utf8(&bytes) {
        out.push_str(s);
    }
}

/// Write a PDF `r g b` RGB color triplet using zero-allocation `write_f3`.
#[inline]
pub fn write_pdf_rgb(out: &mut String, color: ColorRef) {
    let (r, g, b) = color.to_pdf_rgb();
    write_f3(out, r);
    out.push(' ');
    write_f3(out, g);
    out.push(' ');
    write_f3(out, b);
}

/// Zero-allocation fixed-point 4-decimal formatter (for SVG/PDF opacity and affine matrices).
#[inline]
pub fn write_f4(out: &mut String, val: f64) {
    if !val.is_finite() {
        out.push_str("0.0000");
        return;
    }
    let scaled_f = (val * 10000.0).round();
    if scaled_f.abs() >= 9.0e15 {
        use std::fmt::Write as _;
        let _ = write!(out, "{val:.4}");
        return;
    }
    let scaled = scaled_f as i64;
    if scaled == 0 {
        out.push_str("0.0000");
        return;
    }

    let neg = scaled < 0;
    let abs = scaled.unsigned_abs();
    let mut int_part = abs / 10000;
    let frac_part = (abs % 10000) as usize;

    let mut buf = [0u8; 32];
    let mut pos = buf.len();

    let low2 = (frac_part % 100) * 2;
    let high2 = (frac_part / 100) * 2;
    pos -= 2;
    buf[pos] = DEC_LUT[low2];
    buf[pos + 1] = DEC_LUT[low2 + 1];
    pos -= 2;
    buf[pos] = DEC_LUT[high2];
    buf[pos + 1] = DEC_LUT[high2 + 1];
    pos -= 1;
    buf[pos] = b'.';

    if int_part == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while int_part >= 100 {
            let rem = (int_part % 100) as usize;
            int_part /= 100;
            let idx = rem * 2;
            pos -= 2;
            buf[pos] = DEC_LUT[idx];
            buf[pos + 1] = DEC_LUT[idx + 1];
        }
        if int_part >= 10 {
            let idx = (int_part as usize) * 2;
            pos -= 2;
            buf[pos] = DEC_LUT[idx];
            buf[pos + 1] = DEC_LUT[idx + 1];
        } else {
            pos -= 1;
            buf[pos] = b'0' + (int_part as u8);
        }
    }

    if neg {
        pos -= 1;
        buf[pos] = b'-';
    }

    if let Ok(s) = std::str::from_utf8(&buf[pos..]) {
        out.push_str(s);
    }
}

/// Zero-allocation `#RRGGBB` hex color writer for [`crate::paint::PaintColor`].
#[inline]
pub fn write_paint_hex_color(out: &mut String, color: crate::paint::PaintColor) {
    write_hex_color(out, color.to_color_ref());
}

/// Zero-allocation PDF `r g b` RGB color triplet writer for [`crate::paint::PaintColor`].
#[inline]
pub fn write_paint_pdf_rgb(out: &mut String, color: crate::paint::PaintColor) {
    write_pdf_rgb(out, color.to_color_ref());
}

/// Zero-allocation SVG `d` path writer for Paint IR v2 [`crate::paint::VectorPath`].
pub fn write_vector_path_svg_d(out: &mut String, path: &crate::paint::VectorPath) {
    use crate::paint::PathVerb;
    for (idx, &verb) in path.verbs.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        match verb {
            PathVerb::MoveTo { x, y } => {
                out.push('M');
                write_f2(out, x);
                out.push(' ');
                write_f2(out, y);
            }
            PathVerb::LineTo { x, y } => {
                out.push('L');
                write_f2(out, x);
                out.push(' ');
                write_f2(out, y);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                out.push('Q');
                write_f2(out, x1);
                out.push(' ');
                write_f2(out, y1);
                out.push(' ');
                write_f2(out, x);
                out.push(' ');
                write_f2(out, y);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                out.push('C');
                write_f2(out, x1);
                out.push(' ');
                write_f2(out, y1);
                out.push(' ');
                write_f2(out, x2);
                out.push(' ');
                write_f2(out, y2);
                out.push(' ');
                write_f2(out, x);
                out.push(' ');
                write_f2(out, y);
            }
            PathVerb::Close => {
                out.push('Z');
            }
        }
    }
}

/// Zero-allocation SVG `matrix(a b c d e f)` writer for Paint IR v2 [`crate::paint::Transform2D`].
#[inline]
pub fn write_transform_svg_matrix(out: &mut String, m: &crate::paint::Transform2D) {
    out.push_str("matrix(");
    write_f4(out, m.a);
    out.push(' ');
    write_f4(out, m.b);
    out.push(' ');
    write_f4(out, m.c);
    out.push(' ');
    write_f4(out, m.d);
    out.push(' ');
    write_f2(out, m.e);
    out.push(' ');
    write_f2(out, m.f);
    out.push(')');
}

/// Bit-packed 16-bit text style flags for compact cache keys and branchless style checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TextStyleBits(pub u16);

impl TextStyleBits {
    pub const NONE: u16 = 0;
    pub const BOLD: u16 = 1 << 0;
    pub const ITALIC: u16 = 1 << 1;
    pub const UNDERLINE: u16 = 1 << 2;
    pub const STRIKEOUT: u16 = 1 << 3;
    pub const SHADOW: u16 = 1 << 4;
    pub const OUTLINE: u16 = 1 << 5;
    pub const EMBOSS: u16 = 1 << 6;
    pub const ENGRAVE: u16 = 1 << 7;
    pub const SUP: u16 = 1 << 8;
    pub const SUB: u16 = 1 << 9;

    #[inline(always)]
    pub const fn new(bits: u16) -> Self {
        Self(bits)
    }

    #[inline(always)]
    pub const fn raw(self) -> u16 {
        self.0
    }

    #[inline]
    pub fn from_char_shape(cs: &CharShape) -> Self {
        let mut bits = 0u16;
        if cs.bold {
            bits |= Self::BOLD;
        }
        if cs.italic {
            bits |= Self::ITALIC;
        }
        if cs.underline != UnderlineKind::None {
            bits |= Self::UNDERLINE;
        }
        if cs.strikeout {
            bits |= Self::STRIKEOUT;
        }
        if cs.shadow {
            bits |= Self::SHADOW;
        }
        if cs.outline {
            bits |= Self::OUTLINE;
        }
        if cs.emboss {
            bits |= Self::EMBOSS;
        }
        if cs.engrave {
            bits |= Self::ENGRAVE;
        }
        if cs.superscript {
            bits |= Self::SUP;
        }
        if cs.subscript {
            bits |= Self::SUB;
        }
        Self(bits)
    }

    #[inline(always)]
    pub const fn contains(self, mask: u16) -> bool {
        (self.0 & mask) == mask
    }

    #[inline(always)]
    pub const fn any(self, mask: u16) -> bool {
        (self.0 & mask) != 0
    }

    #[inline(always)]
    pub const fn with(self, mask: u16) -> Self {
        Self(self.0 | mask)
    }

    #[inline(always)]
    pub const fn without(self, mask: u16) -> Self {
        Self(self.0 & !mask)
    }

    #[inline(always)]
    pub const fn is_bold(self) -> bool {
        (self.0 & Self::BOLD) != 0
    }

    #[inline(always)]
    pub const fn is_italic(self) -> bool {
        (self.0 & Self::ITALIC) != 0
    }

    #[inline(always)]
    pub const fn has_underline(self) -> bool {
        (self.0 & Self::UNDERLINE) != 0
    }

    #[inline(always)]
    pub const fn has_strikeout(self) -> bool {
        (self.0 & Self::STRIKEOUT) != 0
    }

    #[inline(always)]
    pub const fn has_shadow(self) -> bool {
        (self.0 & Self::SHADOW) != 0
    }

    #[inline(always)]
    pub const fn has_outline(self) -> bool {
        (self.0 & Self::OUTLINE) != 0
    }

    #[inline(always)]
    pub const fn has_emboss(self) -> bool {
        (self.0 & Self::EMBOSS) != 0
    }

    #[inline(always)]
    pub const fn has_engrave(self) -> bool {
        (self.0 & Self::ENGRAVE) != 0
    }

    #[inline(always)]
    pub const fn is_sup(self) -> bool {
        (self.0 & Self::SUP) != 0
    }

    #[inline(always)]
    pub const fn is_sub(self) -> bool {
        (self.0 & Self::SUB) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;
    use std::time::Instant;

    #[test]
    fn write_f2_exactness_across_edge_cases() {
        let cases: &[(f64, &str)] = &[
            (0.0, "0.00"),
            (-0.0, "0.00"),
            (-0.004, "0.00"),
            (0.004, "0.00"),
            (0.01, "0.01"),
            (-0.01, "-0.01"),
            (0.09, "0.09"),
            (-0.99, "-0.99"),
            (0.996, "1.00"),
            (-0.996, "-1.00"),
            (1.0, "1.00"),
            (9.99, "9.99"),
            (10.0, "10.00"),
            (12.34, "12.34"),
            (-12.34, "-12.34"),
            (123.456, "123.46"),
            (-123.456, "-123.46"),
            (793.70, "793.70"),
            (1122.52, "1122.52"),
            (123456.78, "123456.78"),
            (-987654.32, "-987654.32"),
            (f64::NAN, "0.00"),
            (f64::INFINITY, "0.00"),
            (f64::NEG_INFINITY, "0.00"),
        ];

        let mut buf = String::new();
        for &(val, expected) in cases {
            buf.clear();
            write_f2(&mut buf, val);
            assert_eq!(buf, expected, "write_f2 mismatch for {val}");
        }

        // Cross-check 2,000 values against standard `{val:.2}` (allowing round-half-away vs round-half-even on exact .xx5 ties)
        let mut std_buf = String::new();
        for i in -1000..=1000 {
            let v = (i as f64) * 0.3713;
            buf.clear();
            std_buf.clear();
            write_f2(&mut buf, v);
            let _ = write!(std_buf, "{v:.2}");
            if std_buf == "-0.00" {
                std_buf = "0.00".to_string();
            }
            let is_halfway = ((v * 100.0).fract().abs() - 0.5).abs() < 1e-6;
            if is_halfway {
                let parsed: f64 = buf.parse().expect("valid decimal");
                assert!(
                    (parsed - v).abs() <= 0.0051,
                    "Bad halfway round for v={v}: {buf}"
                );
            } else {
                assert_eq!(buf, std_buf, "Mismatch vs std fmt for v={v}");
            }
        }
    }

    #[test]
    fn write_f2_speedup_over_std_fmt() {
        let count = 10_000usize;
        let vals: Vec<f64> = (0..count).map(|i| (i as f64) * 0.37 - 1500.0).collect();

        let mut std_out = String::with_capacity(count * 8);
        let t_std = Instant::now();
        for &v in &vals {
            let _ = write!(std_out, "{v:.2} ");
        }
        let d_std = t_std.elapsed();

        let mut fast_out = String::with_capacity(count * 8);
        let t_fast = Instant::now();
        for &v in &vals {
            write_f2(&mut fast_out, v);
            fast_out.push(' ');
        }
        let d_fast = t_fast.elapsed();

        assert_eq!(fast_out.len(), std_out.len());
        // Even in debug builds, fixed-point formatting must beat Ryū float formatting.
        assert!(
            d_fast < d_std,
            "write_f2 ({d_fast:?}) should be faster than core::fmt::float ({d_std:?})"
        );
    }

    #[test]
    fn write_f3_and_hex_color_formatting() {
        let mut s = String::new();
        write_f3(&mut s, 0.5);
        assert_eq!(s, "0.500");
        s.clear();
        write_f3(&mut s, 1.0);
        assert_eq!(s, "1.000");
        s.clear();
        write_f3(&mut s, -0.125);
        assert_eq!(s, "-0.125");
        s.clear();
        write_hex_color(&mut s, ColorRef::rgb(0x1A, 0x73, 0xE8));
        assert_eq!(s, "#1A73E8");
    }

    #[test]
    fn text_style_bits_packs_all_flags_losslessly() {
        let cs = CharShape {
            bold: true,
            italic: true,
            underline: UnderlineKind::Bottom,
            strikeout: true,
            shadow: true,
            outline: true,
            emboss: true,
            engrave: true,
            superscript: true,
            subscript: false,
            ..CharShape::default()
        };
        let bits = TextStyleBits::from_char_shape(&cs);
        assert!(bits.is_bold());
        assert!(bits.is_italic());
        assert!(bits.has_underline());
        assert!(bits.has_strikeout());
        assert!(bits.has_shadow());
        assert!(bits.has_outline());
        assert!(bits.has_emboss());
        assert!(bits.has_engrave());
        assert!(bits.is_sup());
        assert!(!bits.is_sub());
        assert_eq!(std::mem::size_of::<TextStyleBits>(), 2);
        let toggled = bits.without(TextStyleBits::SUP).with(TextStyleBits::SUB);
        assert!(!toggled.is_sup());
        assert!(toggled.is_sub());
    }

    #[test]
    fn write_f4_path_and_transform_formatting() {
        let mut s = String::new();
        write_f4(&mut s, 0.5);
        assert_eq!(s, "0.5000");
        s.clear();
        write_f4(&mut s, -0.00001);
        assert_eq!(s, "0.0000");
        s.clear();
        write_f4(&mut s, -1.2345);
        assert_eq!(s, "-1.2345");
        s.clear();
        write_f4(&mut s, f64::NAN);
        assert_eq!(s, "0.0000");

        let mut path = crate::paint::VectorPath::new();
        path.move_to(1.5, 2.25)
            .line_to(10.0, 20.0)
            .quad_to(15.0, 25.0, 20.0, 30.0)
            .cubic_to(1.0, 2.0, 3.0, 4.0, 5.0, 6.0)
            .close();
        s.clear();
        write_vector_path_svg_d(&mut s, &path);
        assert_eq!(
            s,
            "M1.50 2.25 L10.00 20.00 Q15.00 25.00 20.00 30.00 C1.00 2.00 3.00 4.00 5.00 6.00 Z"
        );

        let tf = crate::paint::Transform2D::translate(12.5, -3.25);
        s.clear();
        write_transform_svg_matrix(&mut s, &tf);
        assert_eq!(s, "matrix(1.0000 0.0000 0.0000 1.0000 12.50 -3.25)");
    }
}
