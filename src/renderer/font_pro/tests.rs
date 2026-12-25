use super::*;
use crate::model::PanoseInfo;
use crate::paint::PathVerb;
use crate::renderer::font_env::FontCategory;
use std::sync::{Arc, Barrier};

// ---------------------------------------------------------------------------
// Synthetic CFF v1.0 & Type 2 CharString test helpers
// ---------------------------------------------------------------------------

fn encode_cff_index(items: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    let count = items.len() as u16;
    out.extend_from_slice(&count.to_be_bytes());
    if items.is_empty() {
        return out;
    }
    let total_data: usize = items.iter().map(|s| s.len()).sum();
    let max_off = total_data + 1;
    let off_size: u8 = if max_off <= 0xFF {
        1
    } else if max_off <= 0xFFFF {
        2
    } else {
        4
    };
    out.push(off_size);

    let mut off = 1usize;
    let push_off = |buf: &mut Vec<u8>, v: usize, sz: u8| match sz {
        1 => buf.push(v as u8),
        2 => buf.extend_from_slice(&(v as u16).to_be_bytes()),
        4 => buf.extend_from_slice(&(v as u32).to_be_bytes()),
        _ => unreachable!(),
    };
    push_off(&mut out, off, off_size);
    for item in items {
        off += item.len();
        push_off(&mut out, off, off_size);
    }
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

fn push_dict_int(buf: &mut Vec<u8>, v: i32) {
    if (-107..=107).contains(&v) {
        buf.push((v + 139) as u8);
    } else if (108..=1131).contains(&v) {
        let d = v - 108;
        buf.push(((d / 256) + 247) as u8);
        buf.push((d % 256) as u8);
    } else if (-1131..=-108).contains(&v) {
        let d = -v - 108;
        buf.push(((d / 256) + 251) as u8);
        buf.push((d % 256) as u8);
    } else if (-32768..=32767).contains(&v) {
        buf.push(28);
        buf.extend_from_slice(&(v as i16).to_be_bytes());
    } else {
        buf.push(29);
        buf.extend_from_slice(&v.to_be_bytes());
    }
}

fn push_cs_int(buf: &mut Vec<u8>, v: i32) {
    if (-107..=107).contains(&v) {
        buf.push((v + 139) as u8);
    } else if (108..=1131).contains(&v) {
        let d = v - 108;
        buf.push(((d / 256) + 247) as u8);
        buf.push((d % 256) as u8);
    } else if (-1131..=-108).contains(&v) {
        let d = -v - 108;
        buf.push(((d / 256) + 251) as u8);
        buf.push((d % 256) as u8);
    } else {
        buf.push(28);
        buf.extend_from_slice(&(v as i16).to_be_bytes());
    }
}

/// Build a valid standalone CFF v1.0 binary with custom CharStrings, GlobalSubrs, and LocalSubrs.
fn build_synthetic_cff(
    charstrings: &[&[u8]],
    global_subrs: &[&[u8]],
    local_subrs: &[&[u8]],
    default_width_x: i32,
    nominal_width_x: i32,
) -> Vec<u8> {
    let header = [1u8, 0, 4, 2];
    let name_idx = encode_cff_index(&[b"TestSyntheticCFF"]);
    let string_idx = encode_cff_index(&[b"SyntheticWeight"]);
    let gsubr_idx = encode_cff_index(global_subrs);
    let cs_idx = encode_cff_index(charstrings);
    let lsubr_idx = encode_cff_index(local_subrs);

    // Build Private DICT (2-pass because Subrs offset is relative to Private DICT start)
    let build_private = |subrs_rel: Option<i32>| -> Vec<u8> {
        let mut p = Vec::new();
        push_dict_int(&mut p, default_width_x);
        p.push(20); // defaultWidthX
        push_dict_int(&mut p, nominal_width_x);
        p.push(21); // nominalWidthX
        if let Some(rel) = subrs_rel {
            push_dict_int(&mut p, rel);
            p.push(19); // Subrs
        }
        p
    };

    let private_dict = if local_subrs.is_empty() {
        build_private(None)
    } else {
        let mut est = build_private(Some(100));
        let mut p = build_private(Some(est.len() as i32));
        if p.len() != est.len() {
            est = p;
            p = build_private(Some(est.len() as i32));
        }
        p
    };

    // Build Top DICT iteratively until fixed-point byte offsets converge
    let build_top_dict = |cs_off: i32, priv_size: i32, priv_off: i32| -> Vec<u8> {
        let mut td = Vec::new();
        // FontMatrix [0.001 0 0 0.001 0 0] using BCD real 0.001 (0x0a 0x00 0x1f)
        td.extend_from_slice(&[30, 0x0A, 0x00, 0x1F]);
        push_dict_int(&mut td, 0);
        push_dict_int(&mut td, 0);
        td.extend_from_slice(&[30, 0x0A, 0x00, 0x1F]);
        push_dict_int(&mut td, 0);
        push_dict_int(&mut td, 0);
        td.extend_from_slice(&[12, 7]); // FontMatrix

        push_dict_int(&mut td, cs_off);
        td.push(17); // CharStrings
        push_dict_int(&mut td, priv_size);
        push_dict_int(&mut td, priv_off);
        td.push(18); // Private
        td
    };

    let mut cs_off = 200i32;
    let mut priv_off = 300i32;
    let top_dict_idx = loop {
        let td = build_top_dict(cs_off, private_dict.len() as i32, priv_off);
        let td_idx = encode_cff_index(&[&td]);
        let new_cs_off =
            (header.len() + name_idx.len() + td_idx.len() + string_idx.len() + gsubr_idx.len())
                as i32;
        let new_priv_off = new_cs_off + (cs_idx.len() as i32);
        if new_cs_off == cs_off && new_priv_off == priv_off {
            break td_idx;
        }
        cs_off = new_cs_off;
        priv_off = new_priv_off;
    };

    let mut cff = Vec::new();
    cff.extend_from_slice(&header);
    cff.extend_from_slice(&name_idx);
    cff.extend_from_slice(&top_dict_idx);
    cff.extend_from_slice(&string_idx);
    cff.extend_from_slice(&gsubr_idx);
    debug_assert_eq!(cff.len(), cs_off as usize);
    cff.extend_from_slice(&cs_idx);
    debug_assert_eq!(cff.len(), priv_off as usize);
    cff.extend_from_slice(&private_dict);
    if !local_subrs.is_empty() {
        cff.extend_from_slice(&lsubr_idx);
    }
    cff
}

// ---------------------------------------------------------------------------
// 1. CFF / Type 2 CharString Interpreter Tests
// ---------------------------------------------------------------------------

#[test]
fn cff_synthetic_lines_widths_and_moves() {
    // GID 0 (.notdef): empty endchar -> defaultWidthX = 500
    let g0 = vec![14u8];

    // GID 1: width delta +120 (nominal 400 -> 520), rectangle (100, 50) -> (400, 50) -> (400, 650) -> (100, 650)
    // Uses rmoveto (21), hlineto (6) with 3 args [300, 600, -300], endchar (14)
    let mut g1 = Vec::new();
    push_cs_int(&mut g1, 120); // width delta
    push_cs_int(&mut g1, 100); // dx
    push_cs_int(&mut g1, 50); // dy
    g1.push(21); // rmoveto
    push_cs_int(&mut g1, 300); // H
    push_cs_int(&mut g1, 600); // V
    push_cs_int(&mut g1, -300); // H
    g1.push(6); // hlineto
    g1.push(14); // endchar

    // GID 2: hmoveto (22), vlineto (7), rlineto (5), second subpath via vmoveto (4)
    let mut g2 = Vec::new();
    push_cs_int(&mut g2, 50);
    g2.push(22); // hmoveto -> (50, 0)
    push_cs_int(&mut g2, 200); // V -> (50, 200)
    push_cs_int(&mut g2, 100); // H -> (150, 200)
    g2.push(7); // vlineto
    push_cs_int(&mut g2, -100);
    push_cs_int(&mut g2, -200);
    g2.push(5); // rlineto -> (50, 0)
    push_cs_int(&mut g2, 100);
    g2.push(4); // vmoveto -> closes first contour, moves to (50, 100)
    push_cs_int(&mut g2, 20);
    push_cs_int(&mut g2, 20);
    g2.push(5); // rlineto -> (70, 120)
    g2.push(14); // endchar -> closes second contour

    let cff_bytes = build_synthetic_cff(&[&g0, &g1, &g2], &[], &[], 500, 400);
    let font = CffFont::parse_cff_table(&cff_bytes).expect("parse synthetic CFF");
    assert_eq!(font.font_name, "TestSyntheticCFF");
    assert_eq!(font.num_glyphs(), 3);
    assert!((font.units_per_em() - 1000.0).abs() < 1e-6);

    let o0 = font.outline_glyph(0).unwrap();
    assert!(o0.path.is_empty());
    assert_eq!(o0.width, Some(500.0));

    let o1 = font.outline_glyph(1).unwrap();
    assert_eq!(o1.width, Some(520.0));
    assert_eq!(
        o1.path.verbs,
        vec![
            PathVerb::MoveTo { x: 100.0, y: 50.0 },
            PathVerb::LineTo { x: 400.0, y: 50.0 },
            PathVerb::LineTo { x: 400.0, y: 650.0 },
            PathVerb::LineTo { x: 100.0, y: 650.0 },
            PathVerb::Close,
        ]
    );
    assert_eq!(o1.bbox, Some([100.0, 50.0, 400.0, 650.0]));

    let o2 = font.outline_glyph(2).unwrap();
    assert_eq!(o2.width, Some(500.0));
    let closes = o2
        .path
        .verbs
        .iter()
        .filter(|v| matches!(v, PathVerb::Close))
        .count();
    assert_eq!(closes, 2);
}

#[test]
fn cff_synthetic_all_cubic_and_flex_operators() {
    // GID 0: rrcurveto (8) + hhcurveto (27) + vvcurveto (26) + hvcurveto (31, 5 args) + vhcurveto (30, 5 args)
    let mut g0 = Vec::new();
    push_cs_int(&mut g0, 0);
    push_cs_int(&mut g0, 0);
    g0.push(21); // rmoveto (0, 0)
    // rrcurveto: (10,20), (30,40), (50,60) -> abs (10,20),(40,60),(90,120)
    for v in [10, 20, 30, 40, 50, 60] {
        push_cs_int(&mut g0, v);
    }
    g0.push(8);
    // hhcurveto with optional dy1=5: dy1=5, dx1=10, dx2=20, dy2=30, dx3=40
    for v in [5, 10, 20, 30, 40] {
        push_cs_int(&mut g0, v);
    }
    g0.push(27);
    // vvcurveto with optional dx1=-5: dx1=-5, dy1=10, dx2=20, dy2=30, dy3=40
    for v in [-5, 10, 20, 30, 40] {
        push_cs_int(&mut g0, v);
    }
    g0.push(26);
    // hvcurveto with 5 args (trailing dxf=7): dx1=10, dx2=20, dy2=30, dy3=40, dxf=7
    for v in [10, 20, 30, 40, 7] {
        push_cs_int(&mut g0, v);
    }
    g0.push(31);
    // vhcurveto with 5 args (trailing dyf=-3): dy1=10, dx2=20, dy2=30, dx3=40, dyf=-3
    for v in [10, 20, 30, 40, -3] {
        push_cs_int(&mut g0, v);
    }
    g0.push(30);
    // rcurveline (24)
    for v in [5, 5, 10, 10, 15, 15, 20, 0] {
        push_cs_int(&mut g0, v);
    }
    g0.push(24);
    // rlinecurve (25)
    for v in [0, -20, 5, -5, 10, -10, 15, -15] {
        push_cs_int(&mut g0, v);
    }
    g0.push(25);
    g0.push(14); // endchar

    // GID 1: hflex (12 34), flex (12 35), hflex1 (12 36), flex1 (12 37)
    let mut g1 = Vec::new();
    push_cs_int(&mut g1, 100);
    push_cs_int(&mut g1, 100);
    g1.push(21); // rmoveto (100, 100)
    // hflex: dx1 dx2 dy2 dx3 dx4 dx5 dx6
    for v in [20, 30, 10, 20, 20, 30, 20] {
        push_cs_int(&mut g1, v);
    }
    g1.extend_from_slice(&[12, 34]);
    // flex: 12 deltas + fd=50
    for v in [10, 5, 10, 5, 10, 0, 10, -5, 10, -5, 10, 0, 50] {
        push_cs_int(&mut g1, v);
    }
    g1.extend_from_slice(&[12, 35]);
    // hflex1: dx1 dy1 dx2 dy2 dx3 dx4 dx5 dy5 dx6
    for v in [10, 4, 10, 6, 10, 10, 10, -3, 10] {
        push_cs_int(&mut g1, v);
    }
    g1.extend_from_slice(&[12, 36]);
    // flex1 (horizontal-dominant: sum dx=50 > sum dy=4)
    for v in [10, 1, 10, 1, 10, 1, 10, 1, 10, 0, 15] {
        push_cs_int(&mut g1, v);
    }
    g1.extend_from_slice(&[12, 37]);
    g1.push(14);

    let cff = build_synthetic_cff(&[&g0, &g1], &[], &[], 600, 600);
    let font = CffFont::parse_cff_table(&cff).unwrap();

    let o0 = font.outline_glyph(0).unwrap();
    let cubic_count = o0
        .path
        .verbs
        .iter()
        .filter(|v| matches!(v, PathVerb::CubicTo { .. }))
        .count();
    let line_count = o0
        .path
        .verbs
        .iter()
        .filter(|v| matches!(v, PathVerb::LineTo { .. }))
        .count();
    assert_eq!(cubic_count, 7);
    assert_eq!(line_count, 2);
    assert!(o0.path.is_finite());

    let o1 = font.outline_glyph(1).unwrap();
    // Each flex operator emits 2 cubic Beziers -> 4 * 2 = 8 cubics
    let flex_cubics: Vec<_> = o1
        .path
        .verbs
        .iter()
        .filter(|v| matches!(v, PathVerb::CubicTo { .. }))
        .collect();
    assert_eq!(flex_cubics.len(), 8);
    // After hflex + flex + hflex1 + flex1, final Y returns cleanly to 100.0!
    if let PathVerb::CubicTo { y, .. } = flex_cubics[7] {
        assert!(
            (*y - 100.0).abs() < 1e-6,
            "flex1 should return y to 100.0, got {y}"
        );
    }
}

#[test]
fn cff_synthetic_subroutines_hintmask_and_arithmetic() {
    // Global Subr 0 (biased index = -107): draws a horizontal line of 200 then returns
    let mut gsubr0 = Vec::new();
    push_cs_int(&mut gsubr0, 200);
    gsubr0.push(6); // hlineto
    gsubr0.push(11); // return

    // Local Subr 0 (biased index = -107): calls Global Subr 0, then draws vertical line 300, then returns
    let mut lsubr0 = Vec::new();
    push_cs_int(&mut lsubr0, -107);
    lsubr0.push(29); // callgsubr(0)
    push_cs_int(&mut lsubr0, 300);
    lsubr0.push(7); // vlineto
    lsubr0.push(11); // return

    // GID 0:
    // - width delta +50 + 2 hstem pairs (4 args) -> 5 args before hstemhm (18)
    // - 2 implicit vstem pairs (4 args) before hintmask (19) -> total 4 stems -> 1 mask byte (0xF0)
    // - cntrmask (20) -> 1 mask byte (0xA0)
    // - arithmetic: (10 + 15) * 2 = 50 -> stored via put(0), read via get(0)
    // - rmoveto(50, 50), callsubr(0) -> (250, 50) -> (250, 350), hlineto(-200) -> (50, 350), endchar
    let mut g0 = Vec::new();
    push_cs_int(&mut g0, 50); // width delta (nominal 500 -> 550)
    for v in [0, 50, 250, 50] {
        push_cs_int(&mut g0, v);
    }
    g0.push(18); // hstemhm (2 stems)
    for v in [0, 40, 160, 40] {
        push_cs_int(&mut g0, v);
    }
    g0.push(19); // hintmask (adds 2 implicit vstem stems -> 4 stems -> 1 mask byte)
    g0.push(0xF0); // mask byte
    g0.push(20); // cntrmask (1 mask byte)
    g0.push(0xA0);

    // Arithmetic + transient storage: (10 + 15) * 2 = 50
    push_cs_int(&mut g0, 10);
    push_cs_int(&mut g0, 15);
    g0.extend_from_slice(&[12, 10]); // add -> 25
    push_cs_int(&mut g0, 2);
    g0.extend_from_slice(&[12, 24]); // mul -> 50
    push_cs_int(&mut g0, 0); // storage index 0
    g0.extend_from_slice(&[12, 20]); // put
    push_cs_int(&mut g0, 0);
    g0.extend_from_slice(&[12, 21]); // get -> 50
    g0.extend_from_slice(&[12, 27]); // dup -> 50, 50
    g0.push(21); // rmoveto(50, 50)
    push_cs_int(&mut g0, -107);
    g0.push(10); // callsubr(0) -> calls gsubr(0) (+200,0) then (0,+300)
    push_cs_int(&mut g0, -200);
    g0.push(6); // hlineto(-200)
    g0.push(14); // endchar

    let cff = build_synthetic_cff(&[&g0], &[&gsubr0], &[&lsubr0], 450, 500);
    let font = CffFont::parse_cff_table(&cff).unwrap();
    let o0 = font.outline_glyph(0).unwrap();

    assert_eq!(o0.width, Some(550.0));
    assert_eq!(o0.stem_count, 4);
    assert_eq!(
        o0.path.verbs,
        vec![
            PathVerb::MoveTo { x: 50.0, y: 50.0 },
            PathVerb::LineTo { x: 250.0, y: 50.0 },
            PathVerb::LineTo { x: 250.0, y: 350.0 },
            PathVerb::LineTo { x: 50.0, y: 350.0 },
            PathVerb::Close,
        ]
    );
}

/// Collector implementing `ttf_parser::OutlineBuilder` to cross-validate our CFF interpreter
/// verb-for-verb against `ttf_parser` on real system `.otf` and `.ttc` CFF fonts!
struct TtfPathCollector(crate::paint::VectorPath);

impl ttf_parser::OutlineBuilder for TtfPathCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(f64::from(x), f64::from(y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(f64::from(x), f64::from(y));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0
            .quad_to(f64::from(x1), f64::from(y1), f64::from(x), f64::from(y));
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(
            f64::from(x1),
            f64::from(y1),
            f64::from(x2),
            f64::from(y2),
            f64::from(x),
            f64::from(y),
        );
    }
    fn close(&mut self) {
        self.0.close();
    }
}

fn assert_paths_close(actual: &[PathVerb], expected: &[PathVerb], eps: f64, label: &str) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{label}: verb count mismatch (actual={} vs expected={})",
        actual.len(),
        expected.len()
    );
    for (i, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
        match (a, e) {
            (PathVerb::MoveTo { x: ax, y: ay }, PathVerb::MoveTo { x: ex, y: ey })
            | (PathVerb::LineTo { x: ax, y: ay }, PathVerb::LineTo { x: ex, y: ey }) => {
                assert!(
                    (ax - ex).abs() <= eps && (ay - ey).abs() <= eps,
                    "{label}[{i}]: point mismatch ({ax},{ay}) vs ({ex},{ey})"
                );
            }
            (
                PathVerb::CubicTo {
                    x1: ax1,
                    y1: ay1,
                    x2: ax2,
                    y2: ay2,
                    x: ax,
                    y: ay,
                },
                PathVerb::CubicTo {
                    x1: ex1,
                    y1: ey1,
                    x2: ex2,
                    y2: ey2,
                    x: ex,
                    y: ey,
                },
            ) => {
                assert!(
                    (ax1 - ex1).abs() <= eps
                        && (ay1 - ey1).abs() <= eps
                        && (ax2 - ex2).abs() <= eps
                        && (ay2 - ey2).abs() <= eps
                        && (ax - ex).abs() <= eps
                        && (ay - ey).abs() <= eps,
                    "{label}[{i}]: cubic mismatch"
                );
            }
            (PathVerb::Close, PathVerb::Close) => {}
            _ => panic!("{label}[{i}]: verb kind mismatch {a:?} vs {e:?}"),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cff_real_system_otf_and_noto_cjk_match_ttf_parser() {
    // 1. Name-keyed CFF .otf (Loma.otf)
    let loma_path = "/usr/share/fonts/opentype/tlwg/Loma.otf";
    if let Ok(bytes) = std::fs::read(loma_path) {
        let cff = CffFont::from_font_bytes(&bytes, 0).expect("parse Loma.otf CFF");
        let face = ttf_parser::Face::parse(&bytes, 0).expect("ttf_parser Loma.otf");
        assert!(!cff.is_cid_keyed());
        assert!(cff.num_glyphs() > 50);

        let mut verified = 0usize;
        for ch in "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789@&%#".chars() {
            if let Some(gid) = face.glyph_index(ch) {
                let ours = cff.outline_glyph(gid.0).expect("outline Loma glyph");
                let mut ref_builder = TtfPathCollector(crate::paint::VectorPath::new());
                let _ = face.outline_glyph(gid, &mut ref_builder);
                assert_paths_close(
                    &ours.path.verbs,
                    &ref_builder.0.verbs,
                    1e-2,
                    &format!("Loma '{ch}' (gid={})", gid.0),
                );
                verified += 1;
            }
        }
        assert!(verified >= 50, "expected >= 50 verified glyphs on Loma.otf");
    }

    // 2. CID-keyed CFF .ttc (NotoSansCJK-Regular.ttc, face index 2 = Korean)
    let noto_sans_path = "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc";
    if let Ok(bytes) = std::fs::read(noto_sans_path) {
        let cff = CffFont::from_font_bytes(&bytes, 2).expect("parse NotoSansCJK KR CFF");
        let face = ttf_parser::Face::parse(&bytes, 2).expect("ttf_parser NotoSansCJK KR");
        assert!(cff.is_cid_keyed(), "NotoSansCJK should be CID-keyed");
        assert!(!cff.fd_array.is_empty());

        let sample = "한글문서엔진가나다라마바사아자차카타파하힣Ag@8";
        let mut verified = 0usize;
        for ch in sample.chars() {
            if let Some(gid) = face.glyph_index(ch) {
                let ours = cff.outline_glyph(gid.0).expect("outline NotoSansCJK glyph");
                assert!(!ours.path.is_empty(), "expected non-empty path for '{ch}'");
                let mut ref_builder = TtfPathCollector(crate::paint::VectorPath::new());
                let _ = face.outline_glyph(gid, &mut ref_builder);
                assert_paths_close(
                    &ours.path.verbs,
                    &ref_builder.0.verbs,
                    1e-2,
                    &format!("NotoSansCJK '{ch}' (gid={})", gid.0),
                );
                verified += 1;
            }
        }
        assert_eq!(verified, sample.chars().count());
    }

    // 3. CID-keyed Serif CFF .ttc (NotoSerifCJK-Regular.ttc, face index 2 = Korean)
    let noto_serif_path = "/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc";
    if let Ok(bytes) = std::fs::read(noto_serif_path) {
        let cff = CffFont::from_font_bytes(&bytes, 2).expect("parse NotoSerifCJK KR CFF");
        let face = ttf_parser::Face::parse(&bytes, 2).expect("ttf_parser NotoSerifCJK KR");
        for ch in "함초롬바탕명조R&S".chars() {
            if let Some(gid) = face.glyph_index(ch) {
                let ours = cff
                    .outline_glyph(gid.0)
                    .expect("outline NotoSerifCJK glyph");
                let mut ref_builder = TtfPathCollector(crate::paint::VectorPath::new());
                let _ = face.outline_glyph(gid, &mut ref_builder);
                assert_paths_close(
                    &ours.path.verbs,
                    &ref_builder.0.verbs,
                    1e-2,
                    &format!("NotoSerifCJK '{ch}' (gid={})", gid.0),
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. WOFF 1.0 Encoder & Decoder Tests
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn woff_roundtrip_byte_exact_on_real_system_ttfs_and_otf() {
    let candidates = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationMono-Bold.ttf",
        "/usr/share/fonts/opentype/tlwg/Loma.otf",
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/System/Library/Fonts/Supplemental/Courier New.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
    ];
    let mut tested = 0usize;

    for path in candidates {
        let Ok(original) = std::fs::read(path) else {
            continue;
        };
        let woff = sfnt_to_woff(&original).expect("sfnt_to_woff");
        let stats = inspect_woff_stats(&woff).expect("inspect_woff_stats");

        assert!(
            stats.compressed_tables > 0,
            "{path}: expected compressed tables"
        );
        assert!(
            woff.len() < original.len(),
            "{path}: WOFF ({}) should be smaller than SFNT ({})",
            woff.len(),
            original.len()
        );

        let (hdr, entries) = parse_woff_header(&woff).expect("parse_woff_header");
        assert_eq!(hdr.signature, WOFF_SIGNATURE);
        assert_eq!(hdr.reserved, 0);
        assert_eq!(hdr.length as usize, woff.len());
        // Verify WOFF rule: compLength <= origLength and 4-byte aligned offsets
        for e in &entries {
            assert!(e.comp_length <= e.orig_length);
            assert_eq!(e.offset % 4, 0);
        }

        let reconstructed = woff_to_sfnt(&woff).expect("woff_to_sfnt");
        assert_eq!(
            reconstructed, original,
            "{path}: WOFF encode->decode must be byte-for-byte identical"
        );

        // Validate decoded SFNT with ttf_parser
        let orig_face = ttf_parser::Face::parse(&original, 0).expect("orig ttf_parser");
        let dec_face = ttf_parser::Face::parse(&reconstructed, 0).expect("decoded ttf_parser");
        assert_eq!(orig_face.number_of_glyphs(), dec_face.number_of_glyphs());
        assert_eq!(orig_face.units_per_em(), dec_face.units_per_em());
        assert_eq!(orig_face.glyph_index('A'), dec_face.glyph_index('A'));
        tested += 1;
    }

    assert!(
        tested >= 1,
        "expected at least one real system font for WOFF round-trip"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn woff_metadata_private_data_and_error_guards() {
    let path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    let Ok(original) = std::fs::read(path) else {
        return;
    };

    let meta_xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><metadata version=\"1.0\"><uniqueid id=\"hwp2x.test\"/></metadata>";
    let priv_blob = b"HWP2X_PRIVATE_DATA_PAYLOAD_2026";
    let opts = WoffEncodeOptions {
        compression_level: 9,
        metadata_xml: Some(meta_xml),
        private_data: Some(priv_blob),
        version_override: Some((2, 5)),
    };

    let woff = sfnt_to_woff_with_options(&original, &opts).expect("encode with aux blocks");
    let decoded = decode_woff(&woff).expect("decode with aux blocks");
    assert_eq!(decoded.header.major_version, 2);
    assert_eq!(decoded.header.minor_version, 5);
    assert_eq!(decoded.sfnt_bytes, original);
    assert_eq!(decoded.metadata_xml.as_deref(), Some(meta_xml.as_slice()));
    assert_eq!(decoded.private_data.as_deref(), Some(priv_blob.as_slice()));

    // Error checks: bad signature
    let mut bad_sig = woff.clone();
    bad_sig[0] = b'X';
    assert!(matches!(
        woff_to_sfnt(&bad_sig),
        Err(WoffError::InvalidWoffSignature(_))
    ));

    // Error checks: non-zero reserved field
    let mut bad_res = woff.clone();
    bad_res[15] = 1;
    assert!(matches!(
        woff_to_sfnt(&bad_res),
        Err(WoffError::NonZeroReserved(1))
    ));

    // Error checks: corrupted table checksum
    let mut bad_csum = woff.clone();
    // Flip a bit in first directory entry's origChecksum (bytes 44+16..44+20)
    bad_csum[44 + 19] ^= 0x01;
    assert!(matches!(
        woff_to_sfnt(&bad_csum),
        Err(WoffError::ChecksumMismatch { .. })
    ));
}

// ---------------------------------------------------------------------------
// 3. PANOSE-10 & Korean Commercial Font Substitution Engine Tests
// ---------------------------------------------------------------------------

#[test]
fn panose_distance_properties_and_nearest_matching() {
    let w = PanoseWeights::korean_document();
    let serif = PanoseInfo::from_bytes([2, 3, 5, 3, 5, 2, 2, 2, 2, 4]);
    let sans = PanoseInfo::from_bytes([2, 11, 5, 4, 2, 2, 2, 2, 2, 4]);
    let mono = PanoseInfo::from_bytes([2, 11, 5, 9, 2, 2, 3, 2, 2, 7]);
    let italic_serif = PanoseInfo::from_bytes([2, 6, 5, 3, 5, 6, 5, 11, 2, 4]);

    // Identity & symmetry
    assert_eq!(panose_distance(serif, serif, &w), 0.0);
    assert!((panose_distance(serif, sans, &w) - panose_distance(sans, serif, &w)).abs() < 1e-9);

    // Serif is much closer to another serif than to sans-serif
    let other_serif = PanoseInfo::from_bytes([2, 2, 5, 3, 4, 2, 2, 2, 2, 4]);
    assert!(panose_distance(serif, other_serif, &w) < panose_distance(serif, sans, &w));

    // Monospace penalty dominates
    assert!(panose_distance(sans, mono, &w) >= w.monospace_mismatch_penalty);

    // Matcher selects right open substitute for each PANOSE archetype
    let matcher = PanoseMatcher::with_open_catalog();
    let m_serif = matcher.find_nearest(serif, true).unwrap();
    assert_eq!(m_serif.category, FontCategory::CjkSerif);

    let m_sans = matcher.find_nearest(sans, true).unwrap();
    assert_eq!(m_sans.category, FontCategory::CjkSans);

    let m_mono = matcher.find_nearest(mono, true).unwrap();
    assert_eq!(m_mono.category, FontCategory::Monospace);
    assert_eq!(m_mono.family_name, "D2Coding");

    let m_italic = matcher.find_nearest(italic_serif, false).unwrap();
    assert_eq!(m_italic.family_name, "DejaVu Serif Italic");
}

#[test]
fn korean_commercial_font_table_60_plus_and_width_compensation() {
    assert!(
        KOREAN_FONT_TABLE.len() >= 60,
        "expected >= 60 Korean commercial fonts, got {}",
        KOREAN_FONT_TABLE.len()
    );

    // Every single registered canonical name and alias must resolve cleanly
    for entry in KOREAN_FONT_TABLE {
        let res = resolve_font_substitution(entry.canonical_name, None, None);
        assert_eq!(res.canonical_source, entry.canonical_name);
        assert_eq!(res.open_substitute, entry.open_substitute);
        assert_eq!(res.category, entry.category);
        assert!(
            (0.85..=1.15).contains(&res.width_compensation_ratio),
            "out-of-range compensation ratio for {}",
            entry.canonical_name
        );

        for &alias in entry.aliases {
            let alias_res = resolve_font_substitution(alias, None, None);
            assert!(
                matches!(
                    alias_res.strategy,
                    MatchStrategy::KoreanTableExact | MatchStrategy::KoreanTableNormalized
                ),
                "alias '{alias}' of '{}' failed to match Korean table",
                entry.canonical_name
            );
        }
    }

    // Explicitly verify all 27 prompt-named Korean fonts
    let required_fonts = [
        ("함초롬바탕", "Noto Serif KR", FontCategory::CjkSerif, false),
        ("함초롬돋움", "Noto Sans KR", FontCategory::CjkSans, false),
        ("맑은 고딕", "Noto Sans KR", FontCategory::CjkSans, false),
        ("바탕", "Noto Serif KR", FontCategory::CjkSerif, false),
        ("바탕체", "Noto Serif KR", FontCategory::CjkSerif, true),
        ("돋움", "Noto Sans KR", FontCategory::CjkSans, false),
        ("돋움체", "Noto Sans KR", FontCategory::CjkSans, true),
        ("굴림", "Noto Sans KR", FontCategory::CjkSans, false),
        ("굴림체", "Noto Sans KR", FontCategory::CjkSans, true),
        ("궁서", "Noto Serif KR", FontCategory::CjkSerif, false),
        ("궁서체", "Noto Serif KR", FontCategory::CjkSerif, true),
        ("신명조", "Noto Serif KR", FontCategory::CjkSerif, false),
        ("휴먼명조", "Noto Serif KR", FontCategory::CjkSerif, false),
        ("휴먼고딕", "Noto Sans KR", FontCategory::CjkSans, false),
        ("휴먼엑스포", "Noto Sans KR", FontCategory::CjkSans, false),
        ("HY견고딕", "Noto Sans KR", FontCategory::CjkSans, false),
        ("HY견명조", "Noto Serif KR", FontCategory::CjkSerif, false),
        ("HY헤드라인M", "Noto Sans KR", FontCategory::CjkSans, false),
        ("윤고딕", "Noto Sans KR", FontCategory::CjkSans, false),
        ("윤명조", "Noto Serif KR", FontCategory::CjkSerif, false),
        ("나눔고딕", "Noto Sans KR", FontCategory::CjkSans, false),
        ("나눔명조", "Noto Serif KR", FontCategory::CjkSerif, false),
        ("나눔바른고딕", "Noto Sans KR", FontCategory::CjkSans, false),
        ("본고딕", "Noto Sans KR", FontCategory::CjkSans, false),
        ("본명조", "Noto Serif KR", FontCategory::CjkSerif, false),
        ("프리텐다드", "Noto Sans KR", FontCategory::CjkSans, false),
        (
            "AppleSDGothicNeo",
            "Noto Sans KR",
            FontCategory::CjkSans,
            false,
        ),
    ];

    for (name, expected_sub, expected_cat, expected_mono) in required_fonts {
        let r = resolve_font_substitution(name, None, None);
        assert_eq!(r.open_substitute, expected_sub, "font '{name}'");
        assert_eq!(r.category, expected_cat, "font '{name}'");
        assert_eq!(r.is_monospace_latin, expected_mono, "font '{name}'");
    }

    // Weight suffix normalization & width compensation check
    let yoon340 = resolve_font_substitution("윤고딕 340 Bold", None, None);
    assert_eq!(yoon340.canonical_source, "윤고딕");
    assert_eq!(yoon340.weight_class, 700);
    let comp_han = compensate_advance_width(10.0, '한', &yoon340);
    let comp_lat = compensate_advance_width(6.0, 'A', &yoon340);
    assert!((comp_han - 9.55).abs() < 1e-6);
    assert!((comp_lat - 5.76).abs() < 1e-6);

    // Unknown font with PANOSE-10 falls back via PanoseNearest
    let custom_mono_panose = PanoseInfo::from_bytes([2, 11, 5, 9, 2, 2, 3, 2, 2, 7]);
    let unknown_res =
        resolve_font_substitution("MyCustomKoreanCodeFont", Some(custom_mono_panose), None);
    assert_eq!(unknown_res.strategy, MatchStrategy::PanoseNearest);
    assert_eq!(unknown_res.open_substitute, "D2Coding");
    assert!(unknown_res.is_monospace_latin);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn panose_extract_from_real_system_ttf() {
    let path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let panose = extract_panose_from_sfnt(&bytes, 0).expect("extract OS/2 PANOSE from DejaVuSans");
    // DejaVu Sans is Latin Text (2), Normal Sans (11)
    assert_eq!(panose.family_type, 2);
    assert_eq!(panose.serif_style, 11);
}

// ---------------------------------------------------------------------------
// 4. Lock-Free Cache-Line-Aligned SoA Metrics Arena Tests
// ---------------------------------------------------------------------------

#[test]
fn metrics_arena_key_packing_alignment_and_soa_queries() {
    assert_eq!(core::mem::align_of::<GlyphMetricsArena>(), 64);
    assert_eq!(core::mem::align_of::<GlyphMetrics>(), 64);

    // Bit-packed (font_slot:12 | gid:20) boundary tests
    let k_zero = GlyphKey::try_new(0, 0).unwrap();
    assert_eq!(k_zero.font_slot(), 0);
    assert_eq!(k_zero.gid(), 0);

    let k_max = GlyphKey::try_new(MAX_FONT_SLOTS - 1, MAX_GLYPH_ID).unwrap();
    assert_eq!(k_max.font_slot(), 4095);
    assert_eq!(k_max.gid(), 0xFFFFF);
    assert_eq!(k_max.as_raw(), 0xFFFF_FFFF);

    assert!(GlyphKey::try_new(MAX_FONT_SLOTS, 0).is_none());
    assert!(GlyphKey::try_new(0, MAX_GLYPH_ID + 1).is_none());

    let mut arena = GlyphMetricsArena::with_capacity(256);
    let m0 = GlyphMetrics::new(500.0, 1000.0, 25.0, Some([10.0, -50.0, 480.0, 720.0]), 1000);
    let m_space = GlyphMetrics::new(250.0, 1000.0, 0.0, None, 1000);

    assert!(arena.insert(k_zero, m0));
    assert!(arena.insert(k_max, m_space));
    assert_eq!(arena.get(k_zero), Some(m0));
    assert_eq!(arena.get_advance_x(k_zero), Some(500.0));
    assert_eq!(
        arena.get_bbox(k_zero),
        Some(Some([10.0, -50.0, 480.0, 720.0]))
    );
    assert_eq!(arena.get_bbox(k_max), Some(None));

    // Batch SoA advance lookup
    let k_miss = GlyphKey::try_new(7, 42).unwrap();
    let mut batch = [None; 3];
    arena.get_advances_batch(&[k_zero, k_miss, k_max], &mut batch);
    assert_eq!(batch, [Some(500.0), None, Some(250.0)]);

    let stats = arena.stats();
    assert_eq!(stats.occupied, 2);
    assert!(stats.hits >= 5);
    assert_eq!(stats.misses, 1);

    arena.clear();
    assert_eq!(arena.stats().occupied, 0);
    assert!(arena.get(k_zero).is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metrics_arena_concurrent_multithreaded_reads_and_inserts() {
    let arena = Arc::new(GlyphMetricsArena::with_capacity(16_384));
    let num_threads = 8usize;
    let keys_per_slot = 500u32;
    let num_slots = 8u16;
    let barrier = Arc::new(Barrier::new(num_threads));

    let expected_metrics = |slot: u16, gid: u32| -> GlyphMetrics {
        let base = f32::from(slot) * 1000.0 + (gid as f32);
        GlyphMetrics::new(
            base + 10.5,
            1000.0,
            (gid % 37) as f32,
            Some([base, -120.0, base + 450.0, 820.0]),
            1000 + slot,
        )
    };

    let mut handles = Vec::with_capacity(num_threads);
    for tid in 0..num_threads {
        let arena_cl = Arc::clone(&arena);
        let barrier_cl = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier_cl.wait();
            // Interleaved concurrent inserts & reads across overlapping (font_slot, gid) keys
            for round in 0..3 {
                for s in 0..num_slots {
                    let slot = ((s as usize + tid) % (num_slots as usize)) as u16;
                    for gid in 0..keys_per_slot {
                        let key = GlyphKey::try_new(slot, gid).unwrap();
                        let exp = expected_metrics(slot, gid);
                        let got = if round == 0 {
                            arena_cl.get_or_insert_with(key, || exp)
                        } else {
                            arena_cl.get(key).expect("populated key must be visible")
                        };
                        assert_eq!(got, exp, "torn or mismatched metrics for ({slot}, {gid})");
                        assert_eq!(arena_cl.get_advance_x(key), Some(exp.advance_x));
                    }
                }
            }
        }));
    }

    for h in handles {
        h.join().expect("worker thread panicked");
    }

    let stats = arena.stats();
    assert_eq!(
        stats.occupied,
        u64::from(num_slots) * u64::from(keys_per_slot)
    );
    assert_eq!(stats.table_full_drops, 0);
    assert!(
        stats.hit_rate() > 0.85,
        "expected high hit rate, got {}",
        stats.hit_rate()
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metrics_arena_populate_from_real_ttf_face() {
    let path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let face = ttf_parser::Face::parse(&bytes, 0).expect("parse DejaVuSans");
    let arena = GlyphMetricsArena::with_capacity(1024);

    let gid_a = face.glyph_index('A').unwrap().0;
    let m_a = arena
        .insert_from_ttf_face(3, &face, gid_a)
        .expect("insert 'A' metrics");
    assert!(m_a.advance_x > 0.0);
    assert!(m_a.bbox().is_some());
    assert_eq!(m_a.units_per_em, face.units_per_em());

    let key = GlyphKey::try_new(3, u32::from(gid_a)).unwrap();
    assert_eq!(arena.get(key), Some(m_a));
    assert!(m_a.advance_x_px(16.0) > 5.0);
}
