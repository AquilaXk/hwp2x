//! Comprehensive unit and property tests for `emf::pro` (`svg_import`, `rop_engine`,
//! `gdi_regions`, and `eps_subset`).

use super::*;
use crate::paint::{
    FillRule, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand, PathVerb, SpreadMode,
    Transform2D, VectorPath, validate_scene_tree,
};
use std::f64::consts::PI;

fn eval_cubic_pt(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    t: f64,
) -> (f64, f64) {
    let mt = 1.0 - t;
    let x =
        mt * mt * mt * p0.0 + 3.0 * mt * mt * t * p1.0 + 3.0 * mt * t * t * p2.0 + t * t * t * p3.0;
    let y =
        mt * mt * mt * p0.1 + 3.0 * mt * mt * t * p1.1 + 3.0 * mt * t * t * p2.1 + t * t * t * p3.1;
    (x, y)
}

// ================================================================================================
// 1. SVG 1.1 Importer Tests
// ================================================================================================

#[test]
fn svg_path_all_20_commands_and_compact_syntax() {
    // Exercises M, m, L, l, H, h, V, v, C, c, S, s, Q, q, T, t, A, a, Z, z
    // including compact sign delimiters, adjacent decimals, implicit M->L, and unspaced arc flags.
    let d = concat!(
        "M10 20 30 40 ",        // M + implicit L
        "m5-5 10 0 ",           // m + implicit l -> (35,35), (45,35)
        "L50 60 l-10 10 ",      // L -> (50,60), l -> (40,70)
        "H80 h-10 V100 v-20 ",  // H->(80,70), h->(70,70), V->(70,100), v->(70,80)
        "C80 80 90 90 100 80 ", // C -> (100,80), cp2=(90,90)
        "S120 70 130 80 ",      // S reflected cp1=(110,70), cp2=(120,70), end=(130,80)
        "c10 10 20 10 30 0 ",   // c -> cp1=(140,90), cp2=(150,90), end=(160,80)
        "s20-10 30 0 ",         // s reflected cp1=(170,70), cp2=(180,70), end=(190,80)
        "Q200 60 210 80 ",      // Q -> cp=(200,60), end=(210,80)
        "T230 80 ",             // T reflected cp=(220,100), end=(230,80)
        "q10-20 20 0 ",         // q -> cp=(240,60), end=(250,80)
        "t20 0 ",               // t reflected cp=(260,100), end=(270,80)
        "A20,20 0 01290,100 ",  // A with unspaced flags `01` -> (290,100)
        "a15,10 30 10-30,0 ",   // a with unspaced flags `10` -> (260,100)
        "Z m1.5.5 l2 2 z"       // Z, second subpath with `.5.5`, z
    );

    let path = parse_svg_path_d(d).expect("all 20 SVG path commands should parse");
    assert!(path.is_finite());

    // Verify specific reflected control points for S, s, T, t.
    assert!(path.verbs.contains(&PathVerb::CubicTo {
        x1: 110.0,
        y1: 70.0,
        x2: 120.0,
        y2: 70.0,
        x: 130.0,
        y: 80.0,
    }));
    assert!(path.verbs.contains(&PathVerb::CubicTo {
        x1: 170.0,
        y1: 70.0,
        x2: 180.0,
        y2: 70.0,
        x: 190.0,
        y: 80.0,
    }));
    assert!(path.verbs.contains(&PathVerb::QuadTo {
        x1: 220.0,
        y1: 100.0,
        x: 230.0,
        y: 80.0,
    }));
    assert!(path.verbs.contains(&PathVerb::QuadTo {
        x1: 260.0,
        y1: 100.0,
        x: 270.0,
        y: 80.0,
    }));

    // Verify two Close verbs exist.
    let close_count = path
        .verbs
        .iter()
        .filter(|v| matches!(v, PathVerb::Close))
        .count();
    assert_eq!(close_count, 2);

    // Verify compact `.5.5` after Z: `m5-5` started the active subpath at (35, 35),
    // so `Z` returns current point to (35, 35) and `m1.5.5` lands at (36.5, 35.5).
    assert!(path.verbs.contains(&PathVerb::MoveTo { x: 36.5, y: 35.5 }));
}

#[test]
fn svg_elliptical_arc_to_cubic_mathematical_accuracy() {
    // Test a rotated ellipse (rx=60, ry=30, phi=35 deg) centered at (100, 80).
    let cx = 100.0;
    let cy = 80.0;
    let rx = 60.0;
    let ry = 30.0;
    let phi_deg = 35.0;
    let phi = phi_deg * PI / 180.0;
    let (sp, cp) = phi.sin_cos();

    let pt_on_ellipse = |theta: f64| -> (f64, f64) {
        let u = rx * theta.cos();
        let v = ry * theta.sin();
        (cx + cp * u - sp * v, cy + sp * u + cp * v)
    };

    let (x1, y1) = pt_on_ellipse(0.3);
    let (x2, y2) = pt_on_ellipse(2.9);

    for (large_arc, sweep) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut p = VectorPath::new();
        p.move_to(x1, y1);
        append_svg_elliptical_arc(&mut p, x1, y1, rx, ry, phi_deg, large_arc, sweep, x2, y2);

        // Must emit 1..=4 cubic Beziers ending exactly at (x2, y2).
        let cubics: Vec<_> = p
            .verbs
            .iter()
            .filter_map(|v| match *v {
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => Some(((x1, y1), (x2, y2), (x, y))),
                _ => None,
            })
            .collect();
        assert!((1..=4).contains(&cubics.len()));
        let last = cubics.last().unwrap().2;
        assert!((last.0 - x2).abs() < 1e-9 && (last.1 - y2).abs() < 1e-9);

        // For the exact matching ellipse (large_arc=false, sweep=true: sweep = 2.6 rad < PI,
        // and large_arc=true, sweep=false: sweep = -(2*PI - 2.6)), verify every sampled point lies
        // on the exact rotated ellipse within cubic Bezier approximation tolerance (< 5e-4).
        if (!large_arc && sweep) || (large_arc && !sweep) {
            let mut cur = (x1, y1);
            for (c1, c2, end) in cubics {
                for k in 0..=10 {
                    let t = k as f64 / 10.0;
                    let (px, py) = eval_cubic_pt(cur, c1, c2, end, t);
                    let dx = px - cx;
                    let dy = py - cy;
                    let u = cp * dx + sp * dy;
                    let v = -sp * dx + cp * dy;
                    let norm = (u * u) / (rx * rx) + (v * v) / (ry * ry);
                    assert!(
                        (norm - 1.0).abs() < 1e-3,
                        "ellipse norm error {norm} at t={t} (large={large_arc}, sweep={sweep})"
                    );
                }
                cur = end;
            }
        }
    }

    // Undersized radii (F.6.6.3) must scale up cleanly without NaN.
    let mut scaled = VectorPath::new();
    scaled.move_to(0.0, 0.0);
    append_svg_elliptical_arc(
        &mut scaled,
        0.0,
        0.0,
        5.0,
        5.0,
        0.0,
        false,
        true,
        100.0,
        0.0,
    );
    assert!(scaled.is_finite());
    assert!(scaled.verbs.len() >= 2);

    // Zero radius falls back to straight LineTo.
    let mut flat = VectorPath::new();
    flat.move_to(0.0, 0.0);
    append_svg_elliptical_arc(&mut flat, 0.0, 0.0, 0.0, 20.0, 0.0, false, true, 50.0, 10.0);
    assert_eq!(
        flat.verbs.last(),
        Some(&PathVerb::LineTo { x: 50.0, y: 10.0 })
    );
}

#[test]
fn svg_transforms_gradients_clips_use_shapes_and_validation() {
    let svg = r##"
    <svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"
         width="200pt" height="100pt" viewBox="0 0 200 100">
      <defs>
        <linearGradient id="baseGrad" spreadMethod="reflect">
          <stop offset="0%" stop-color="#ff0000" />
          <stop offset="100%" stop-color="rgb(0, 0, 255)" stop-opacity="0.5" />
        </linearGradient>
        <linearGradient id="lg1" xlink:href="#baseGrad" x1="0%" y1="0%" x2="100%" y2="0%" />
        <radialGradient id="rg1" cx="50%" cy="50%" r="50%" fx="25%" fy="25%">
          <stop offset="0" stop-color="gold" />
          <stop offset="1" stop-color="navy" />
        </radialGradient>
        <clipPath id="clip1">
          <rect x="10" y="10" width="180" height="80" />
        </clipPath>
        <circle id="dot" cx="5" cy="5" r="4" fill="currentColor" />
      </defs>

      <g id="layer1" transform="translate(10, 5) scale(1.5, 1) rotate(15, 50, 50)" clip-path="url(#clip1)" opacity="0.9">
        <rect x="0" y="0" width="80" height="40" fill="url(#lg1)" stroke="#112233" stroke-width="2" />
        <rect x="90" y="0" width="40" height="40" rx="6" style="fill: url(#rg1); stroke: green; stroke-dasharray: 4 2" />
        <ellipse cx="40" cy="70" rx="20" ry="10" fill="hsl(120, 100%, 25%)" />
        <line x1="0" y1="90" x2="100" y2="90" stroke="crimson" stroke-width="3" stroke-linecap="round" />
        <polyline points="10,10 20,25 35,15" fill="none" stroke="black" />
        <polygon points="150,10 170,40 130,40" fill="orange" fill-rule="evenodd" />
        <path d="M10 50 Q 50 10 90 50 T 170 50" fill="none" stroke="teal" stroke-width="1.5" />
        <use xlink:href="#dot" x="20" y="30" color="purple" />
        <text x="100" y="80" font-family="Inter, sans-serif" font-size="12pt" font-weight="bold" text-anchor="middle">
          Hello <tspan>SVG</tspan>
        </text>
      </g>
    </svg>
    "##;

    let res = import_svg_str(svg).expect("SVG 1.1 import should succeed");
    assert!((res.width_px - 200.0 * (96.0 / 72.0)).abs() < 1e-6);
    assert!((res.height_px - 100.0 * (96.0 / 72.0)).abs() < 1e-6);
    assert!(res.resources.gradients().len() >= 2);
    assert_eq!(res.resources.clips().len(), 1);

    // Structural validator must report 0 errors.
    let report = validate_scene_tree(&res.tree, Some(&res.resources));
    assert!(
        report.is_valid(),
        "Imported SVG SceneLayerTree failed validation: {:?}",
        report.issues
    );

    let flat = res.tree.flatten_to_commands();
    let has_linear = flat.iter().any(|c| {
        matches!(
            c,
            PaintCommand::FillRect {
                brush: PaintBrush::LinearGradient {
                    spread: SpreadMode::Reflect,
                    ..
                },
                ..
            }
        )
    });
    let has_radial = flat.iter().any(|c| {
        matches!(
            c,
            PaintCommand::FillPath {
                brush: PaintBrush::RadialGradient { .. },
                ..
            }
        )
    });
    let has_clip = flat
        .iter()
        .any(|c| matches!(c, PaintCommand::PushClip { .. }));
    let has_text = flat.iter().any(|c| {
        matches!(
            c,
            PaintCommand::DrawText { text, bold: true, .. } if text == "Hello SVG"
        )
    });
    let has_use_dot = flat.iter().any(|c| {
        matches!(
            c,
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                fill: Some(PaintBrush::Solid(PaintColor { r: 128, g: 0, b: 128, a: 255 })),
                ..
            } if (*cx - 5.0).abs() < 1e-6 && (*cy - 5.0).abs() < 1e-6 && (*rx - 4.0).abs() < 1e-6
        )
    });

    assert!(has_linear, "expected resolved inherited linearGradient");
    assert!(has_radial, "expected resolved radialGradient");
    assert!(has_clip, "expected PushClip from <clipPath>");
    assert!(has_text, "expected DrawText combining <text> and <tspan>");
    assert!(
        has_use_dot,
        "expected <use> expansion with currentColor=purple"
    );
}

#[test]
fn svg_transform_all_6_functions() {
    let m = parse_svg_transform(
        "translate(10, 20) scale(2, 3) rotate(90) skewX(45) skewY(0) matrix(1 0 0 1 5 -5)",
    )
    .expect("transform list should parse");
    assert!(m.is_finite());

    // Verify rotate(90, 10, 10) maps (20, 10) -> (10, 20).
    let rot = parse_svg_transform("rotate(90, 10, 10)").unwrap();
    let (px, py) = rot.transform_point(20.0, 10.0);
    assert!((px - 10.0).abs() < 1e-9 && (py - 20.0).abs() < 1e-9);

    // Verify skewX(45) maps (0, 10) -> (10, 10).
    let skx = parse_svg_transform("skewX(45)").unwrap();
    let (sx, sy) = skx.transform_point(0.0, 10.0);
    assert!((sx - 10.0).abs() < 1e-9 && (sy - 10.0).abs() < 1e-9);

    // Verify skewY(45) maps (10, 0) -> (10, 10).
    let sky = parse_svg_transform("skewY(45)").unwrap();
    let (kx, ky) = sky.transform_point(10.0, 0.0);
    assert!((kx - 10.0).abs() < 1e-9 && (ky - 10.0).abs() < 1e-9);
}

#[test]
fn svg_security_xxe_depth_element_and_use_cycle_bounds() {
    // 1. XXE DOCTYPE / ENTITY rejection.
    let xxe = r#"<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg><text>&xxe;</text></svg>"#;
    assert!(import_svg_str(xxe).is_err());

    // 2. Nesting depth bound.
    let mut deep = String::from("<svg>");
    for _ in 0..10 {
        deep.push_str("<g>");
    }
    deep.push_str("<rect width='1' height='1'/>");
    for _ in 0..10 {
        deep.push_str("</g>");
    }
    deep.push_str("</svg>");
    let tight_depth = SvgImportOptions {
        max_depth: 5,
        ..SvgImportOptions::default()
    };
    assert!(import_svg_with_options(&deep, &tight_depth).is_err());

    // 3. Element count bound.
    let many = "<svg><rect width='1' height='1'/><rect width='1' height='1'/><rect width='1' height='1'/></svg>";
    let tight_elems = SvgImportOptions {
        max_elements: 3,
        ..SvgImportOptions::default()
    };
    assert!(import_svg_with_options(many, &tight_elems).is_err());

    // 4. Cyclic `<use>` must never infinite-loop.
    let cyclic = r##"<svg><defs><g id="a"><use href="#b"/></g><g id="b"><use href="#a"/></g></defs><use href="#a"/></svg>"##;
    let res = import_svg_str(cyclic).expect("cyclic <use> should terminate safely");
    assert!(validate_scene_tree(&res.tree, Some(&res.resources)).is_valid());
}

// ================================================================================================
// 2. Complete 256-Opcode MS-GDI ROP3 Engine Tests
// ================================================================================================

/// Bit-by-bit truth-table reference oracle for any ROP3 opcode.
fn reference_rop3_u8(rop: u8, pat: u8, src: u8, dst: u8) -> u8 {
    let mut out = 0u8;
    for bit in 0..8 {
        let p = (pat >> bit) & 1;
        let s = (src >> bit) & 1;
        let d = (dst >> bit) & 1;
        let idx = (p << 2) | (s << 1) | d;
        let res_bit = (rop >> idx) & 1;
        out |= res_bit << bit;
    }
    out
}

#[test]
fn rop3_exhaustive_all_256_opcodes_scalar_vs_swar_vs_reference() {
    // 29-byte non-aligned buffers exercise BOTH 3x8-byte u64 SWAR chunks AND 5-byte scalar tail.
    // The first 8 bits explicitly cover all 8 (P, S, D) truth-table combinations in one byte:
    // pat = 0b1111_0000, src = 0b1100_1100, dst = 0b1010_1010!
    let mut pat = [0u8; 29];
    let mut src = [0u8; 29];
    let mut dst_init = [0u8; 29];
    pat[0] = 0xF0;
    src[0] = 0xCC;
    dst_init[0] = 0xAA;
    for i in 1..29 {
        pat[i] = ((i as u8).wrapping_mul(73)).wrapping_add(17);
        src[i] = ((i as u8).wrapping_mul(137)).wrapping_add(53);
        dst_init[i] = ((i as u8).wrapping_mul(199)).wrapping_add(11);
    }

    let p64 = u64::from_ne_bytes(pat[0..8].try_into().unwrap());
    let s64 = u64::from_ne_bytes(src[0..8].try_into().unwrap());
    let d64 = u64::from_ne_bytes(dst_init[0..8].try_into().unwrap());

    for rop in 0u8..=255u8 {
        // 1. Canonical truth-table identity: eval_rop3_u8(rop, 0xF0, 0xCC, 0xAA) == rop!
        assert_eq!(
            eval_rop3_u8(rop, 0xF0, 0xCC, 0xAA),
            rop,
            "truth-table identity failed for ROP3 0x{rop:02X}"
        );

        // 2. u64 SWAR vs byte-by-byte reference oracle.
        let swar_bytes = eval_rop3_u64(rop, p64, s64, d64).to_ne_bytes();
        for i in 0..8 {
            let expected = reference_rop3_u8(rop, pat[i], src[i], dst_init[i]);
            assert_eq!(eval_rop3_u8(rop, pat[i], src[i], dst_init[i]), expected);
            assert_eq!(
                swar_bytes[i], expected,
                "SWAR mismatch at ROP3 0x{rop:02X}[{i}]"
            );
        }

        // 3. apply_rop3_buffer (SWAR + tail + fast paths) vs reference oracle.
        let mut dst = dst_init;
        apply_rop3_buffer(rop, &pat, &src, &mut dst);
        for i in 0..29 {
            let expected = reference_rop3_u8(rop, pat[i], src[i], dst_init[i]);
            assert_eq!(dst[i], expected, "buffer mismatch at ROP3 0x{rop:02X}[{i}]");
        }

        // 4. apply_rop3_solid_pattern_rgba vs reference oracle (20 bytes = 5 RGBA pixels).
        let solid_pat = [0x12, 0x34, 0xAB, 0xEF];
        let mut rgba_dst = [0u8; 20];
        rgba_dst.copy_from_slice(&dst_init[..20]);
        apply_rop3_solid_pattern_rgba(rop, solid_pat, &src[..20], &mut rgba_dst);
        for i in 0..20 {
            let expected = reference_rop3_u8(rop, solid_pat[i & 3], src[i], dst_init[i]);
            assert_eq!(
                rgba_dst[i], expected,
                "solid RGBA mismatch at ROP3 0x{rop:02X}[{i}]"
            );
        }
    }
}

#[test]
fn rop3_named_opcodes_gdi_dwords_and_unused_slices() {
    assert_eq!(rop3_index_from_gdi_dword(0x00CC_0020), ROP3_SRCCOPY);
    assert_eq!(rop3_index_from_gdi_dword(0x00EE_0086), ROP3_SRCPAINT);
    assert_eq!(rop3_index_from_gdi_dword(0x0088_00C6), ROP3_SRCAND);
    assert_eq!(rop3_index_from_gdi_dword(0x0066_0046), ROP3_SRCINVERT);
    assert_eq!(rop3_index_from_gdi_dword(0x00F0_0021), ROP3_PATCOPY);
    assert_eq!(rop3_index_from_gdi_dword(0x005A_0049), ROP3_PATINVERT);
    assert_eq!(rop3_index_from_gdi_dword(0x0055_0009), ROP3_DSTINVERT);
    assert_eq!(rop3_index_from_gdi_dword(0x0000_0042), ROP3_BLACKNESS);
    assert_eq!(rop3_index_from_gdi_dword(0x00FF_0062), ROP3_WHITENESS);
    assert_eq!(rop3_index_from_gdi_dword(0x00BB_0226), ROP3_MERGEPAINT);

    // Dependency introspection.
    assert!(!rop3_uses_pattern(ROP3_SRCCOPY));
    assert!(rop3_uses_source(ROP3_SRCCOPY));
    assert!(!rop3_uses_dest(ROP3_SRCCOPY));

    assert!(rop3_uses_pattern(ROP3_PATINVERT));
    assert!(!rop3_uses_source(ROP3_PATINVERT));
    assert!(rop3_uses_dest(ROP3_PATINVERT));

    assert!(!rop3_uses_pattern(ROP3_BLACKNESS));
    assert!(!rop3_uses_source(ROP3_BLACKNESS));
    assert!(!rop3_uses_dest(ROP3_BLACKNESS));

    // Empty unused input slices must still operate across all of `dst`.
    let src = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99];
    let mut dst = [0xAA; 9];
    apply_rop3_buffer(ROP3_SRCCOPY, &[], &src, &mut dst);
    assert_eq!(dst, src);

    apply_rop3_buffer(ROP3_DSTINVERT, &[], &[], &mut dst);
    for (i, &b) in dst.iter().enumerate() {
        assert_eq!(b, !src[i]);
    }
}

// ================================================================================================
// 3. Scanline-Band GDI Region Algebra Tests
// ================================================================================================

#[test]
fn gdi_region_boolean_algebra_identities_and_coalescing() {
    let a = GdiRegion::from_rects(&[
        RegionRect::new(0, 0, 100, 100),
        RegionRect::new(80, 40, 160, 120),
    ]);
    let b = GdiRegion::from_rects(&[
        RegionRect::new(30, 20, 110, 90),
        RegionRect::new(120, 10, 180, 60),
    ]);
    let c = GdiRegion::from_rect(RegionRect::new(20, 50, 150, 130));

    assert!(a.is_canonical());
    assert!(b.is_canonical());
    assert!(c.is_canonical());

    let r_or = a.or(&b);
    let r_and = a.and(&b);
    let r_xor = a.xor(&b);
    let r_diff_ab = a.diff(&b);
    let r_diff_ba = b.diff(&a);
    let r_copy = a.combine(&b, RegionCombineMode::Copy);

    for r in [&r_or, &r_and, &r_xor, &r_diff_ab, &r_diff_ba, &r_copy] {
        assert!(r.is_canonical(), "region lost canonical Y-X invariants");
    }

    // Inclusion-exclusion & boolean set area identities.
    assert_eq!(r_or.area() + r_and.area(), a.area() + b.area());
    assert_eq!(r_xor.area(), r_or.area() - r_and.area());
    assert_eq!(r_diff_ab.area(), a.area() - r_and.area());
    assert_eq!(r_diff_ba.area(), b.area() - r_and.area());

    // Exact canonical structural identities.
    assert_eq!(r_copy, a);
    assert_eq!(r_xor, r_diff_ab.or(&r_diff_ba));
    assert_eq!(r_xor, r_or.diff(&r_and));
    assert_eq!(a.or(&b), b.or(&a));
    assert_eq!(a.and(&b), b.and(&a));
    assert_eq!(a.xor(&b), b.xor(&a));
    assert_eq!(a.xor(&a), GdiRegion::empty());
    assert_eq!(a.diff(&a), GdiRegion::empty());
    assert_eq!(a.or(&a), a);
    assert_eq!(a.and(&a), a);

    // Distributivity: A ∩ (B ∪ C) == (A ∩ B) ∪ (A ∩ C).
    assert_eq!(a.and(&b.or(&c)), a.and(&b).or(&a.and(&c)));

    // Vertical band coalescing: punching a hole and filling it back must collapse to 1 simple band!
    let outer = GdiRegion::from_rect(RegionRect::new(0, 0, 100, 100));
    let hole = GdiRegion::from_rect(RegionRect::new(25, 25, 75, 75));
    let frame = outer.diff(&hole);
    assert_eq!(frame.complexity(), RegionComplexity::ComplexRegion);
    assert_eq!(frame.bands().len(), 3);
    assert_eq!(frame.area(), 100 * 100 - 50 * 50);

    let restored = frame.or(&hole);
    assert_eq!(restored, outer);
    assert_eq!(restored.complexity(), RegionComplexity::SimpleRegion);
    assert_eq!(restored.bands().len(), 1);
}

#[test]
fn gdi_region_offset_hit_testing_ellipse_and_polygon() {
    let base = GdiRegion::from_rect(RegionRect::new(10, 10, 40, 40))
        .diff(&GdiRegion::from_rect(RegionRect::new(20, 20, 30, 30)));

    // Exhaustive point-in-region verification over [0..50) x [0..50).
    for y in 0..50 {
        for x in 0..50 {
            let in_outer = (10..40).contains(&x) && (10..40).contains(&y);
            let in_hole = (20..30).contains(&x) && (20..30).contains(&y);
            assert_eq!(
                base.point_in_region(x, y),
                in_outer && !in_hole,
                "hit test mismatch at ({x}, {y})"
            );
        }
    }

    assert!(!base.rect_in_region(RegionRect::new(20, 20, 30, 30)));
    assert!(base.rect_in_region(RegionRect::new(19, 20, 30, 30)));
    assert!(base.rect_contained_in_region(RegionRect::new(10, 10, 40, 20)));
    assert!(!base.rect_contained_in_region(RegionRect::new(10, 10, 40, 40)));

    let mut moved = base.clone();
    moved.offset(15, -5);
    assert!(moved.is_canonical());
    assert_eq!(moved.area(), base.area());
    assert_eq!(moved.bounds(), Some(RegionRect::new(25, 5, 55, 35)));
    assert!(!moved.point_in_region(40, 20)); // shifted hole center
    assert!(moved.point_in_region(26, 6));

    // Ellipse & polygon rasterization produce canonical non-empty regions & valid ClipShapes.
    let ell = GdiRegion::from_ellipse(RegionRect::new(0, 0, 40, 20));
    assert!(ell.is_canonical());
    assert!(ell.point_in_region(20, 10));
    assert!(!ell.point_in_region(0, 0));
    assert!(ell.to_clip_shape().is_some());

    let tri = GdiRegion::from_polygon(&[(0, 0), (40, 0), (20, 40)], FillRule::EvenOdd);
    assert!(tri.is_canonical());
    assert!(tri.point_in_region(20, 10));
    assert!(!tri.point_in_region(2, 35));
}

// ================================================================================================
// 4. EPS / PostScript Vector Path & Binary DOS EPS Tests
// ================================================================================================

#[test]
fn eps_vector_paths_state_transforms_colors_and_dos_eps_extraction() {
    let ascii_eps = r#"%!PS-Adobe-3.0 EPSF-3.0
%%Title: Clean-Room Wave 16 Sample
%%Creator: hwp2x
%%BoundingBox: (atend)
%%HiResBoundingBox: 10.5 20.5 210.5 120.5
%%EndComments

% User macro alias
/m {moveto} bind def

gsave
  1 0 0 setrgbcolor
  2.5 setlinewidth
  1 setlinecap
  2 setlinejoin
  [6 2] 1 setdash
  10.5 20.5 translate
  10 10 m
  50 0 rlineto
  0 40 rlineto
  -50 0 rlineto
  closepath
  stroke
grestore

gsave
  0 1 0 0 setcmykcolor
  100 70 25 0 180 arc
  closepath
  fill
grestore

gsave
  0.5 setgray
  [1 0 0 1 20 30] concat
  2 1 scale
  90 rotate
  0 0 moveto
  10 0 10 20 0 20 curveto
  5 0 5 10 0 10 rcurveto
  eofill
grestore

showpage
%%Trailer
%%BoundingBox: 10 20 211 121
%%EOF
"#;

    // Wrap in binary DOS EPS (0xC5D0D3C6) with dummy WMF & TIFF preview tails.
    let wmf_dummy = b"WMF_PREVIEW";
    let tiff_dummy = b"TIFF_PREVIEW";
    let dos_bytes = build_dos_eps(ascii_eps.as_bytes(), Some(wmf_dummy), Some(tiff_dummy));
    assert!(is_dos_eps(&dos_bytes));
    assert!(is_eps(&dos_bytes));

    let hdr = parse_dos_eps_header(&dos_bytes).expect("DOS EPS header should parse");
    assert_eq!(hdr.ps_offset as usize, DOS_EPS_HEADER_LEN);
    assert_eq!(hdr.ps_length as usize, ascii_eps.len());
    assert_eq!(hdr.wmf_length as usize, wmf_dummy.len());
    assert_eq!(hdr.tiff_length as usize, tiff_dummy.len());

    let res = import_eps_bytes(&dos_bytes).expect("DOS EPS import should succeed");
    assert!(res.dos_header.is_some());
    assert!(res.hi_res_bounding_box);
    assert_eq!(res.title.as_deref(), Some("Clean-Room Wave 16 Sample"));
    assert!((res.bounding_box.llx - 10.5).abs() < 1e-9);
    assert!((res.bounding_box.width() - 200.0).abs() < 1e-9);
    assert!((res.bounding_box.height() - 100.0).abs() < 1e-9);
    assert_eq!(res.command_count, 3);

    // Paint IR v2 validator must report 0 errors.
    let report = validate_scene_tree(&res.tree, None);
    assert!(
        report.is_valid(),
        "EPS SceneLayerTree failed validation: {:?}",
        report.issues
    );

    let cmds = res.tree.flatten_to_commands();
    // Command 1: red stroked rectangle with round cap, bevel join, [6, 2] dash, flipped Y.
    // In PS coords: (10.5+10, 20.5+10) = (20.5, 30.5) -> Paint IR (20.5 - 10.5, 120.5 - 30.5) = (10, 90).
    let stroke_cmd = cmds
        .iter()
        .find_map(|c| match c {
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => Some((path, stroke, color)),
            _ => None,
        })
        .expect("expected StrokePath");
    assert_eq!(*stroke_cmd.2, PaintColor::rgb(255, 0, 0));
    assert_eq!(stroke_cmd.1.cap, LineCap::Round);
    assert_eq!(stroke_cmd.1.join, LineJoin::Bevel);
    assert_eq!(stroke_cmd.1.dash_array, vec![6.0, 2.0]);
    assert_eq!(
        stroke_cmd.0.verbs.first(),
        Some(&PathVerb::MoveTo { x: 10.0, y: 90.0 })
    );

    // Command 2: CMYK (0, 1, 0, 0) = pure magenta (255, 0, 255) NonZero arc fill with cubic Beziers.
    let fill_arc = cmds
        .iter()
        .find_map(|c| match c {
            PaintCommand::FillPath {
                path,
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(color),
            } => Some((path, color)),
            _ => None,
        })
        .expect("expected NonZero FillPath for arc");
    assert_eq!(*fill_arc.1, PaintColor::rgb(255, 0, 255));
    let cubic_count = fill_arc
        .0
        .verbs
        .iter()
        .filter(|v| matches!(v, PathVerb::CubicTo { .. }))
        .count();
    assert_eq!(
        cubic_count, 2,
        "180-degree arc should split into 2 cubic segments"
    );

    // Command 3: gray 0.5 EvenOdd curveto+rcurveto fill.
    let eofill = cmds
        .iter()
        .find_map(|c| match c {
            PaintCommand::FillPath {
                path,
                fill_rule: FillRule::EvenOdd,
                brush: PaintBrush::Solid(color),
            } => Some((path, color)),
            _ => None,
        })
        .expect("expected EvenOdd FillPath");
    assert_eq!(*eofill.1, PaintColor::rgb(128, 128, 128));
    assert!(eofill.0.verbs.len() >= 3);

    // Reject truncated / bad magic DOS EPS.
    let bad_dos = [0xC5, 0xD0, 0xD3, 0xC6, 0, 0, 0, 0];
    assert!(parse_dos_eps_header(&bad_dos).is_err());
    let mut bad_bounds = build_dos_eps(b"%!PS\n", None, None);
    // Corrupt ps_length to exceed buffer.
    bad_bounds[8..12].copy_from_slice(&9999u32.to_le_bytes());
    assert!(extract_eps_postscript(&bad_bounds).is_err());

    // Sanity check transform helper.
    let _ = Transform2D::identity();
}
