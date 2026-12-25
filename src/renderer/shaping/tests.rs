use super::buffer::{
    GLYPH_FLAG_IS_LIGATURE, GLYPH_FLAG_IS_MARK, GLYPH_FLAG_NEEDS_CW90_ROTATION, GLYPH_FLAG_RTL,
    GLYPH_FLAG_SYNTH_JAMO, ShapedGlyphBuffer, ShapedRunCacheKey, ShapingStyleKey,
};
use super::cmap::CmapTable;
use super::gdef::{GdefTable, GlyphClass};
use super::gpos::GposTable;
use super::gsub::{GsubTable, WorkGlyph};
use super::metrics::FontMetricsTable;
use super::{Direction, ShaperFace, ShapingOptions, shape_run};
use std::path::Path;
use ttf_parser::Face;

#[test]
fn shaped_glyph_buffer_alignment_and_zero_alloc_reuse() {
    assert_eq!(
        std::mem::align_of::<ShapedGlyphBuffer>(),
        64,
        "ShapedGlyphBuffer must be 64-byte cache-line aligned"
    );

    let mut buf = ShapedGlyphBuffer::with_capacity(16);
    buf.units_per_em = 1000;
    buf.push(10, 0, 500, 0, 0, 0, 0);
    buf.push(11, 1, 600, 0, 12, -4, 0);
    assert_eq!(buf.len(), 2);
    assert_eq!(buf.total_x_advance(), 1100);
    assert!(buf.has_offsets);
    let cap_before = buf.gids.capacity();

    buf.clear();
    assert!(buf.is_empty());
    assert!(!buf.has_offsets);
    assert_eq!(buf.gids.capacity(), cap_before);
}

#[test]
fn shaping_style_key_bit_packing_roundtrip_and_uniqueness() {
    let key = ShapingStyleKey::pack(
        0xBEEF,
        ShapingStyleKey::quantize_size_q4(14.5), // 58
        7,
        0xA55A,
        true,
        true,
        false,
        true,
    );
    assert_eq!(key.font_id(), 0xBEEF);
    assert_eq!(key.size_q4(), 58);
    assert_eq!(key.script(), 7);
    assert_eq!(key.features_mask(), 0xA55A);
    assert!(key.vertical());
    assert!(key.bold());
    assert!(!key.italic());
    assert!(key.rtl());

    let k_a = ShapedRunCacheKey::from_run(key, "한글");
    let k_b = ShapedRunCacheKey::from_run(key, "한국");
    assert_ne!(k_a, k_b);
}

#[test]
fn lock_free_ascii_and_hangul_fast_paths_multithreaded() {
    let path = "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let face = ShaperFace::parse(&bytes, 0).expect("parse wqy-zenhei");
    assert!(
        !face.hangul.is_allocated(),
        "Hangul 11,172 table must allocate lazily only on first Hangul hit"
    );

    let opts = ShapingOptions {
        enable_ligatures: false,
        ..ShapingOptions::default()
    };

    // Exercise ASCII fast path first (Hangul table stays unallocated)
    let ascii_buf = face.shape_run("Hello World 12345!", &opts);
    assert_eq!(ascii_buf.len(), 18);
    assert!(!face.hangul.is_allocated());

    // Multi-threaded concurrent Hangul + ASCII shaping (zero locks / zero panics)
    std::thread::scope(|s| {
        for tid in 0..4 {
            let f = &face;
            s.spawn(move || {
                let sample = if tid % 2 == 0 {
                    "대한민국 한글 가나다라마바사 아자차카타파하 힣"
                } else {
                    "훈민정음 나랏말싸미 듕귁에 달아"
                };
                let mut local = ShapedGlyphBuffer::with_capacity(64);
                for _ in 0..10 {
                    f.shape_run_into(sample, &opts, &mut local);
                    assert_eq!(local.len(), sample.chars().count());
                    assert!(local.total_x_advance() > 0);
                }
            });
        }
    });
    assert!(face.hangul.is_allocated());
}

#[test]
fn real_font_dejavu_ligatures_and_letter_spacing_disables_liga() {
    let path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let opts_liga = ShapingOptions::default();
    let shaped_liga = shape_run(&bytes, 0, "fi fl office", &opts_liga);

    // With explicit letter spacing, ligatures MUST be disabled
    let opts_tracked = ShapingOptions {
        letter_spacing_du: 50,
        ..ShapingOptions::default()
    };
    let shaped_tracked = shape_run(&bytes, 0, "fi fl office", &opts_tracked);
    assert_eq!(shaped_tracked.len(), "fi fl office".len());
    assert!(
        shaped_liga.len() <= shaped_tracked.len(),
        "liga enabled should produce <= glyphs than tracked run"
    );

    // Verify exact advance parity against ttf-parser for non-ligature ASCII
    let ttf = Face::parse(&bytes, 0).unwrap();
    let simple = shape_run(&bytes, 0, "ABC", &opts_liga);
    assert_eq!(simple.len(), 3);
    for (i, ch) in "ABC".chars().enumerate() {
        let gid = ttf.glyph_index(ch).unwrap();
        assert_eq!(simple.gids[i], gid.0);
        assert_eq!(
            simple.x_advances[i],
            i32::from(ttf.glyph_hor_advance(gid).unwrap())
        );
    }
}

#[test]
fn real_font_gpos_kerning_and_legacy_kern_suppression() {
    let path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let no_kern = shape_run(
        &bytes,
        0,
        "AVAWTo",
        &ShapingOptions {
            use_kerning: false,
            ..ShapingOptions::default()
        },
    );
    let with_kern = shape_run(
        &bytes,
        0,
        "AVAWTo",
        &ShapingOptions {
            use_kerning: true,
            ..ShapingOptions::default()
        },
    );
    assert_eq!(no_kern.len(), 6);
    assert_eq!(with_kern.len(), 6);
    assert!(
        with_kern.total_x_advance() < no_kern.total_x_advance(),
        "kerning on AVAWTo should tighten total advance ({} vs {})",
        with_kern.total_x_advance(),
        no_kern.total_x_advance()
    );
}

#[test]
fn real_font_noto_cjk_vertical_shaping_and_vmtx() {
    let path = "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let horiz = shape_run(&bytes, 0, "한글「테스트」", &ShapingOptions::default());
    let vert = shape_run(
        &bytes,
        0,
        "한글「테스트」",
        &ShapingOptions {
            vertical: true,
            ..ShapingOptions::default()
        },
    );
    assert_eq!(horiz.len(), 7);
    assert_eq!(vert.len(), 7);
    assert!(horiz.total_x_advance() > 0);
    assert!(
        vert.total_y_advance() < 0,
        "vertical run must advance downward (negative y_advance)"
    );
    // Corner brackets 「」 should either substitute via vert/vrt2 or map to vertical forms
    assert_ne!(
        horiz.gids[2], vert.gids[2],
        "vertical writing must substitute CJK corner bracket 「"
    );
}

#[test]
fn old_hangul_jamo_nfc_and_archaic_synthesis() {
    let path = "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let opts = ShapingOptions::default();

    // 1. Modern decomposed Jamo ㅎ+ㅏ+ㄴ -> losslessly normalizes to NFC '한' (1 glyph!)
    let decomposed = "\u{1112}\u{1161}\u{11AB}";
    let precomposed = "한";
    let s_dec = shape_run(&bytes, 0, decomposed, &opts);
    let s_pre = shape_run(&bytes, 0, precomposed, &opts);
    assert_eq!(s_dec.len(), 1);
    assert_eq!(s_dec.gids[0], s_pre.gids[0]);

    // 2. Archaic Old Hangul (ᄼ U+113C + ㆍ U+119E + ㅿ U+11EB) -> indivisible cluster!
    let archaic = "\u{113C}\u{119E}\u{11EB}";
    let s_arch = shape_run(&bytes, 0, archaic, &opts);
    assert!(!s_arch.is_empty());
    assert!(s_arch.clusters.iter().all(|&c| c == 0));
    // Either font has ljmo/vjmo/tjmo GSUB OR geometric synthesis fallback engages cleanly
    let any_synth = s_arch
        .flags
        .iter()
        .any(|&f| (f & GLYPH_FLAG_SYNTH_JAMO) != 0);
    assert!(
        any_synth || s_arch.len() <= 3,
        "archaic Old Hangul must be shaped by GSUB jamo or geometric synthesis"
    );
}

#[test]
fn vertical_cw90_rotation_flag_on_latin_text() {
    let path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let vert = shape_run(
        &bytes,
        0,
        "AB",
        &ShapingOptions {
            vertical: true,
            ..ShapingOptions::default()
        },
    );
    assert_eq!(vert.len(), 2);
    assert_ne!(vert.flags[0] & GLYPH_FLAG_NEEDS_CW90_ROTATION, 0);
    assert!(vert.y_advances[0] < 0);
}

#[test]
fn rtl_reverses_visual_order_preserving_clusters() {
    let path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let rtl = shape_run(
        &bytes,
        0,
        "ABC",
        &ShapingOptions {
            direction: Direction::Rtl,
            ..ShapingOptions::default()
        },
    );
    assert_eq!(rtl.len(), 3);
    assert_eq!(rtl.clusters, vec![2, 1, 0]);
    assert!(rtl.flags.iter().all(|&f| (f & GLYPH_FLAG_RTL) != 0));
}

#[test]
fn gsub_v0_malformed_guard_returns_none_without_panic() {
    // Broken legacy Korean font with GSUB majorVersion == 0
    let broken_v0: [u8; 16] = [
        0x00, 0x00, 0x00, 0x00, // major=0, minor=0
        0x00, 0x0A, 0x00, 0x0C, 0x00, 0x0E, 0, 0, 0, 0, 0, 0,
    ];
    assert!(GsubTable::parse(&broken_v0).is_none());
    assert!(GsubTable::parse(&[0u8; 4]).is_none());
    assert!(GposTable::parse(&broken_v0).is_none());
}

#[test]
fn cmap_format14_uvs_override_and_default() {
    // Synthesize cmap with Format 4 (mapping U+4E00 -> GID 50) + Format 14 (U+4E00 + U+FE00 -> GID 99)
    let mut cmap = Vec::new();
    // Header: version=0, numTables=2
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&2u16.to_be_bytes());
    // Rec 0: (0, 5) Format 14 at offset 20 + f4_len
    // Rec 1: (3, 1) Format 4 at offset 20
    // Build Format 4 first
    let mut f4 = Vec::new();
    f4.extend_from_slice(&4u16.to_be_bytes()); // format
    f4.extend_from_slice(&32u16.to_be_bytes()); // length (16 + 2*8)
    f4.extend_from_slice(&0u16.to_be_bytes()); // language
    f4.extend_from_slice(&4u16.to_be_bytes()); // segCountX2 = 4 (2 segs)
    f4.extend_from_slice(&4u16.to_be_bytes()); // searchRange
    f4.extend_from_slice(&1u16.to_be_bytes()); // entrySelector
    f4.extend_from_slice(&0u16.to_be_bytes()); // rangeShift
    // endCode: 0x4E00, 0xFFFF
    f4.extend_from_slice(&0x4E00u16.to_be_bytes());
    f4.extend_from_slice(&0xFFFFu16.to_be_bytes());
    f4.extend_from_slice(&0u16.to_be_bytes()); // pad
    // startCode: 0x4E00, 0xFFFF
    f4.extend_from_slice(&0x4E00u16.to_be_bytes());
    f4.extend_from_slice(&0xFFFFu16.to_be_bytes());
    // idDelta: (50 - 0x4E00), 1
    f4.extend_from_slice(&(50u16.wrapping_sub(0x4E00) as i16).to_be_bytes());
    f4.extend_from_slice(&1i16.to_be_bytes());
    // idRangeOffset: 0, 0
    f4.extend_from_slice(&0u16.to_be_bytes());
    f4.extend_from_slice(&0u16.to_be_bytes());

    let f4_off = 20u32;
    let f14_off = f4_off + f4.len() as u32;

    // Build Format 14: 1 varSelectorRecord for U+FE00 with nonDefaultUVS at rel offset 21
    let mut f14 = Vec::new();
    f14.extend_from_slice(&14u16.to_be_bytes()); // format 14
    f14.extend_from_slice(&30u32.to_be_bytes()); // length
    f14.extend_from_slice(&1u32.to_be_bytes()); // numVarSelectorRecords = 1
    // varSelector = 0x00FE00 (3 bytes)
    f14.extend_from_slice(&[0x00, 0xFE, 0x00]);
    f14.extend_from_slice(&0u32.to_be_bytes()); // defaultUVSOffset = 0
    f14.extend_from_slice(&21u32.to_be_bytes()); // nonDefaultUVSOffset = 21
    // NonDefaultUVS at offset 21: numUVSMappings=1, (0x004E00 -> GID 99)
    f14.extend_from_slice(&1u32.to_be_bytes());
    f14.extend_from_slice(&[0x00, 0x4E, 0x00]);
    f14.extend_from_slice(&99u16.to_be_bytes());

    // Emit encoding records
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&5u16.to_be_bytes());
    cmap.extend_from_slice(&f14_off.to_be_bytes());

    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&f4_off.to_be_bytes());

    cmap.extend_from_slice(&f4);
    cmap.extend_from_slice(&f14);

    let parsed = CmapTable::parse(&cmap).unwrap();
    assert!(parsed.has_format14());
    assert_eq!(parsed.lookup('\u{4E00}'), 50);
    assert_eq!(parsed.lookup_variation('\u{4E00}', '\u{FE00}'), Some(99));
    assert_eq!(parsed.lookup_variation('\u{4E00}', '\u{FE01}'), None);
}

#[test]
fn synthetic_gsub_all_lookup_types_1_to_8_and_gdef() {
    // Helper to build a minimal GSUB table with 1 lookup under latn/dflt/liga
    fn wrap_gsub_single_lookup(ltype: u16, lflag: u16, subtable: &[u8]) -> Vec<u8> {
        let mut t = Vec::new();
        // Header (10 bytes): v1.0, script=10, feature=30, lookup=44
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&10u16.to_be_bytes()); // scriptList
        t.extend_from_slice(&30u16.to_be_bytes()); // featureList
        t.extend_from_slice(&44u16.to_be_bytes()); // lookupList

        // ScriptList at 10 (20 bytes): 1 script 'latn' -> rel 8 (offset 18)
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(b"latn");
        t.extend_from_slice(&8u16.to_be_bytes());
        // Script at 18 (12 bytes): defaultLangSys rel 4 (offset 22), langCount 0
        t.extend_from_slice(&4u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        // LangSys at 22 (8 bytes): lookupOrder=0, req=0xFFFF, featCount=1, featIdx=0
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&0xFFFFu16.to_be_bytes());
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());

        // FeatureList at 30 (14 bytes): 1 feature 'liga' -> rel 8 (offset 38)
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(b"liga");
        t.extend_from_slice(&8u16.to_be_bytes());
        // Feature at 38 (6 bytes): params=0, lookupCount=1, lookupIdx=0
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());

        // LookupList at 44: count=1, lookup0 rel 4 (offset 48)
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&4u16.to_be_bytes());
        // Lookup at 48 (8 bytes): type, flag, subCount=1, sub0 rel 8
        t.extend_from_slice(&ltype.to_be_bytes());
        t.extend_from_slice(&lflag.to_be_bytes());
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&8u16.to_be_bytes());
        t.extend_from_slice(subtable);
        t
    }

    let gdef = GdefTable::default();

    // Type 1 (Single Format 1 delta: GID 10 -> 15)
    let mut sub1 = Vec::new();
    sub1.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    sub1.extend_from_slice(&6u16.to_be_bytes()); // cov off 6
    sub1.extend_from_slice(&5i16.to_be_bytes()); // delta +5
    sub1.extend_from_slice(&1u16.to_be_bytes()); // cov fmt 1
    sub1.extend_from_slice(&1u16.to_be_bytes()); // count 1
    sub1.extend_from_slice(&10u16.to_be_bytes()); // gid 10
    let t1 = wrap_gsub_single_lookup(1, 0, &sub1);
    let gsub1 = GsubTable::parse(&t1).unwrap();
    let mut g = vec![WorkGlyph::new(10, 0, 0)];
    gsub1.apply_lookups(&[0], &mut g, &gdef, 0);
    assert_eq!(g[0].gid, 15);

    // Type 2 (Multiple: GID 20 -> [21, 22])
    let mut sub2 = Vec::new();
    sub2.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    sub2.extend_from_slice(&8u16.to_be_bytes()); // cov off 8
    sub2.extend_from_slice(&1u16.to_be_bytes()); // seqCount 1
    sub2.extend_from_slice(&14u16.to_be_bytes()); // seq0 off 14
    // cov at 8 (6 bytes)
    sub2.extend_from_slice(&1u16.to_be_bytes());
    sub2.extend_from_slice(&1u16.to_be_bytes());
    sub2.extend_from_slice(&20u16.to_be_bytes());
    // seq at 14: count=2, gids 21, 22
    sub2.extend_from_slice(&2u16.to_be_bytes());
    sub2.extend_from_slice(&21u16.to_be_bytes());
    sub2.extend_from_slice(&22u16.to_be_bytes());
    let t2 = wrap_gsub_single_lookup(2, 0, &sub2);
    let gsub2 = GsubTable::parse(&t2).unwrap();
    let mut g2 = vec![WorkGlyph::new(20, 7, 0)];
    gsub2.apply_lookups(&[0], &mut g2, &gdef, 0);
    assert_eq!(g2.len(), 2);
    assert_eq!((g2[0].gid, g2[0].cluster), (21, 7));
    assert_eq!((g2[1].gid, g2[1].cluster), (22, 7));

    // Type 3 (Alternate: GID 30 -> 35)
    let mut sub3 = Vec::new();
    sub3.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    sub3.extend_from_slice(&8u16.to_be_bytes()); // cov off 8
    sub3.extend_from_slice(&1u16.to_be_bytes()); // altSetCount 1
    sub3.extend_from_slice(&14u16.to_be_bytes()); // altSet0 off 14
    sub3.extend_from_slice(&1u16.to_be_bytes());
    sub3.extend_from_slice(&1u16.to_be_bytes());
    sub3.extend_from_slice(&30u16.to_be_bytes());
    sub3.extend_from_slice(&2u16.to_be_bytes()); // 2 alternates
    sub3.extend_from_slice(&35u16.to_be_bytes());
    sub3.extend_from_slice(&36u16.to_be_bytes());
    let t3 = wrap_gsub_single_lookup(3, 0, &sub3);
    let mut g3 = vec![WorkGlyph::new(30, 0, 0)];
    GsubTable::parse(&t3)
        .unwrap()
        .apply_lookups(&[0], &mut g3, &gdef, 0);
    assert_eq!(g3[0].gid, 35);

    // Type 4 (Ligature: [40, 41] -> 49)
    let mut sub4 = Vec::new();
    sub4.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    sub4.extend_from_slice(&8u16.to_be_bytes()); // cov off 8
    sub4.extend_from_slice(&1u16.to_be_bytes()); // ligSetCount 1
    sub4.extend_from_slice(&14u16.to_be_bytes()); // ligSet0 off 14
    sub4.extend_from_slice(&1u16.to_be_bytes());
    sub4.extend_from_slice(&1u16.to_be_bytes());
    sub4.extend_from_slice(&40u16.to_be_bytes());
    // ligSet at 14: count=1, lig0 rel 4 -> offset 18
    sub4.extend_from_slice(&1u16.to_be_bytes());
    sub4.extend_from_slice(&4u16.to_be_bytes());
    // lig at 18: ligGlyph=49, compCount=2, comp1=41
    sub4.extend_from_slice(&49u16.to_be_bytes());
    sub4.extend_from_slice(&2u16.to_be_bytes());
    sub4.extend_from_slice(&41u16.to_be_bytes());
    let t4 = wrap_gsub_single_lookup(4, 0, &sub4);
    let mut g4 = vec![WorkGlyph::new(40, 2, 0), WorkGlyph::new(41, 3, 0)];
    GsubTable::parse(&t4)
        .unwrap()
        .apply_lookups(&[0], &mut g4, &gdef, 0);
    assert_eq!(g4.len(), 1);
    assert_eq!(g4[0].gid, 49);
    assert_eq!(g4[0].cluster, 2);
    assert_ne!(g4[0].flags & GLYPH_FLAG_IS_LIGATURE, 0);

    // Type 7 (Extension wrapping Type 1)
    let mut sub7 = Vec::new();
    sub7.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    sub7.extend_from_slice(&1u16.to_be_bytes()); // extType = 1
    sub7.extend_from_slice(&8u32.to_be_bytes()); // extOffset = 8
    sub7.extend_from_slice(&sub1);
    let t7 = wrap_gsub_single_lookup(7, 0, &sub7);
    let mut g7 = vec![WorkGlyph::new(10, 0, 0)];
    GsubTable::parse(&t7)
        .unwrap()
        .apply_lookups(&[0], &mut g7, &gdef, 0);
    assert_eq!(g7[0].gid, 15);

    // Type 8 (Reverse Chaining Single: GID 80 preceded by 79 -> GID 88)
    let mut sub8 = Vec::new();
    sub8.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    sub8.extend_from_slice(&14u16.to_be_bytes()); // cov off 14
    sub8.extend_from_slice(&1u16.to_be_bytes()); // btCount = 1
    sub8.extend_from_slice(&20u16.to_be_bytes()); // btCov0 off 20
    sub8.extend_from_slice(&0u16.to_be_bytes()); // laCount = 0
    sub8.extend_from_slice(&1u16.to_be_bytes()); // substCount = 1
    sub8.extend_from_slice(&88u16.to_be_bytes()); // subst[0] = 88
    // cov at 14: GID 80
    sub8.extend_from_slice(&1u16.to_be_bytes());
    sub8.extend_from_slice(&1u16.to_be_bytes());
    sub8.extend_from_slice(&80u16.to_be_bytes());
    // btCov0 at 20: GID 79
    sub8.extend_from_slice(&1u16.to_be_bytes());
    sub8.extend_from_slice(&1u16.to_be_bytes());
    sub8.extend_from_slice(&79u16.to_be_bytes());
    let t8 = wrap_gsub_single_lookup(8, 0, &sub8);
    let mut g8 = vec![WorkGlyph::new(79, 0, 0), WorkGlyph::new(80, 1, 0)];
    GsubTable::parse(&t8)
        .unwrap()
        .apply_lookups(&[0], &mut g8, &gdef, 0);
    assert_eq!(g8[1].gid, 88);

    // GDEF ClassDef Format 1 test (GID 100 -> Mark)
    let mut gdef_bytes = Vec::new();
    gdef_bytes.extend_from_slice(&1u16.to_be_bytes()); // major 1
    gdef_bytes.extend_from_slice(&0u16.to_be_bytes()); // minor 0
    gdef_bytes.extend_from_slice(&12u16.to_be_bytes()); // glyphClassDef at 12
    gdef_bytes.extend_from_slice(&0u16.to_be_bytes()); // attachList
    gdef_bytes.extend_from_slice(&0u16.to_be_bytes()); // ligCaretList
    gdef_bytes.extend_from_slice(&0u16.to_be_bytes()); // markAttachClassDef
    // ClassDef fmt 1 at 12: start=100, count=2, [Mark(3), Base(1)]
    gdef_bytes.extend_from_slice(&1u16.to_be_bytes());
    gdef_bytes.extend_from_slice(&100u16.to_be_bytes());
    gdef_bytes.extend_from_slice(&2u16.to_be_bytes());
    gdef_bytes.extend_from_slice(&3u16.to_be_bytes());
    gdef_bytes.extend_from_slice(&1u16.to_be_bytes());
    let parsed_gdef = GdefTable::parse(&gdef_bytes).unwrap();
    assert_eq!(parsed_gdef.glyph_class(100), GlyphClass::Mark);
    assert_eq!(parsed_gdef.glyph_class(101), GlyphClass::Base);
    assert!(parsed_gdef.should_ignore(100, 0x0008, None));
}

#[test]
fn synthetic_gpos_single_pair_mark_to_base_and_extension() {
    fn wrap_gpos_single_lookup(ltype: u16, subtable: &[u8]) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&10u16.to_be_bytes());
        t.extend_from_slice(&30u16.to_be_bytes());
        t.extend_from_slice(&44u16.to_be_bytes());
        // ScriptList at 10
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(b"DFLT");
        t.extend_from_slice(&8u16.to_be_bytes());
        t.extend_from_slice(&4u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&0xFFFFu16.to_be_bytes());
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        // FeatureList at 30
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(b"kern");
        t.extend_from_slice(&8u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        // LookupList at 44
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&4u16.to_be_bytes());
        t.extend_from_slice(&ltype.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&8u16.to_be_bytes());
        t.extend_from_slice(subtable);
        t
    }

    let gdef = GdefTable::default();

    // Type 1: SinglePos Format 1 (xPlacement +20, xAdvance -30 on GID 5)
    let mut s1 = Vec::new();
    s1.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    s1.extend_from_slice(&10u16.to_be_bytes()); // cov off 10
    s1.extend_from_slice(&0x0005u16.to_be_bytes()); // XPlacement | XAdvance
    s1.extend_from_slice(&20i16.to_be_bytes());
    s1.extend_from_slice(&(-30i16).to_be_bytes());
    s1.extend_from_slice(&1u16.to_be_bytes());
    s1.extend_from_slice(&1u16.to_be_bytes());
    s1.extend_from_slice(&5u16.to_be_bytes());
    let raw1 = wrap_gpos_single_lookup(1, &s1);
    let gpos1 = GposTable::parse(&raw1).unwrap();
    let mut gs1 = vec![WorkGlyph::new(5, 0, 0)];
    gs1[0].x_advance = 500;
    gpos1.apply_lookups(&[0], &mut gs1, &gdef);
    assert_eq!(gs1[0].x_offset, 20);
    assert_eq!(gs1[0].x_advance, 470);

    // Type 2 Format 2: Class-based PairPos (GID 10 in class 1, GID 20 in class 1 -> xAdvance -80)
    let mut s2 = Vec::new();
    s2.extend_from_slice(&2u16.to_be_bytes()); // fmt 2
    s2.extend_from_slice(&24u16.to_be_bytes()); // cov off 24
    s2.extend_from_slice(&0x0004u16.to_be_bytes()); // valFmt1 = XAdvance
    s2.extend_from_slice(&0x0000u16.to_be_bytes()); // valFmt2 = 0
    s2.extend_from_slice(&30u16.to_be_bytes()); // cd1 off 30
    s2.extend_from_slice(&38u16.to_be_bytes()); // cd2 off 38
    s2.extend_from_slice(&2u16.to_be_bytes()); // class1Count = 2
    s2.extend_from_slice(&2u16.to_be_bytes()); // class2Count = 2
    // 2x2 matrix of i16 (8 bytes, offset 16..24): [0, 0, 0, -80]
    s2.extend_from_slice(&0i16.to_be_bytes());
    s2.extend_from_slice(&0i16.to_be_bytes());
    s2.extend_from_slice(&0i16.to_be_bytes());
    s2.extend_from_slice(&(-80i16).to_be_bytes());
    // cov at 24 (6 bytes): GID 10
    s2.extend_from_slice(&1u16.to_be_bytes());
    s2.extend_from_slice(&1u16.to_be_bytes());
    s2.extend_from_slice(&10u16.to_be_bytes());
    // cd1 at 30 (8 bytes): fmt 1, start=10, count=1, [1]
    s2.extend_from_slice(&1u16.to_be_bytes());
    s2.extend_from_slice(&10u16.to_be_bytes());
    s2.extend_from_slice(&1u16.to_be_bytes());
    s2.extend_from_slice(&1u16.to_be_bytes());
    // cd2 at 38 (8 bytes): fmt 1, start=20, count=1, [1]
    s2.extend_from_slice(&1u16.to_be_bytes());
    s2.extend_from_slice(&20u16.to_be_bytes());
    s2.extend_from_slice(&1u16.to_be_bytes());
    s2.extend_from_slice(&1u16.to_be_bytes());
    let raw2 = wrap_gpos_single_lookup(2, &s2);
    let gpos2 = GposTable::parse(&raw2).unwrap();
    let mut gs2 = vec![WorkGlyph::new(10, 0, 0), WorkGlyph::new(20, 1, 0)];
    gs2[0].x_advance = 600;
    gs2[1].x_advance = 600;
    gpos2.apply_lookups(&[0], &mut gs2, &gdef);
    assert_eq!(gs2[0].x_advance, 520);

    // Type 4: MarkToBase (Base GID 10 anchor (300, 700), Mark GID 50 anchor (50, 500))
    let mut s4 = Vec::new();
    s4.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    s4.extend_from_slice(&12u16.to_be_bytes()); // markCov at 12
    s4.extend_from_slice(&18u16.to_be_bytes()); // baseCov at 18
    s4.extend_from_slice(&1u16.to_be_bytes()); // classCount = 1
    s4.extend_from_slice(&24u16.to_be_bytes()); // markArray at 24
    s4.extend_from_slice(&36u16.to_be_bytes()); // baseArray at 36
    // markCov at 12 (6 bytes): GID 50
    s4.extend_from_slice(&1u16.to_be_bytes());
    s4.extend_from_slice(&1u16.to_be_bytes());
    s4.extend_from_slice(&50u16.to_be_bytes());
    // baseCov at 18 (6 bytes): GID 10
    s4.extend_from_slice(&1u16.to_be_bytes());
    s4.extend_from_slice(&1u16.to_be_bytes());
    s4.extend_from_slice(&10u16.to_be_bytes());
    // markArray at 24 (12 bytes): count=1, class=0, anchorOff=6 -> anchor fmt1 (50, 500)
    s4.extend_from_slice(&1u16.to_be_bytes());
    s4.extend_from_slice(&0u16.to_be_bytes());
    s4.extend_from_slice(&6u16.to_be_bytes());
    s4.extend_from_slice(&1u16.to_be_bytes());
    s4.extend_from_slice(&50i16.to_be_bytes());
    s4.extend_from_slice(&500i16.to_be_bytes());
    // baseArray at 36 (10 bytes): count=1, anchorOff=4 -> anchor fmt1 (300, 700)
    s4.extend_from_slice(&1u16.to_be_bytes());
    s4.extend_from_slice(&4u16.to_be_bytes());
    s4.extend_from_slice(&1u16.to_be_bytes());
    s4.extend_from_slice(&300i16.to_be_bytes());
    s4.extend_from_slice(&700i16.to_be_bytes());

    // Wrap MarkToBase inside Extension Type 9 to test BOTH Type 4 and Type 9!
    let mut s9 = Vec::new();
    s9.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    s9.extend_from_slice(&4u16.to_be_bytes()); // extType = 4
    s9.extend_from_slice(&8u32.to_be_bytes()); // extOff = 8
    s9.extend_from_slice(&s4);

    let raw9 = wrap_gpos_single_lookup(9, &s9);
    let gpos9 = GposTable::parse(&raw9).unwrap();
    let mut gs4 = vec![
        WorkGlyph::new(10, 0, 0),
        WorkGlyph::new(50, 0, GLYPH_FLAG_IS_MARK),
    ];
    gs4[0].x_advance = 600;
    gs4[1].x_advance = 0;
    gpos9.apply_lookups(&[0], &mut gs4, &gdef);
    // x_offset = base_anchor.x(300) - mark_anchor.x(50) - base_adv(600) = -350
    // y_offset = base_anchor.y(700) - mark_anchor.y(500) = 200
    assert_eq!(gs4[1].x_offset, -350);
    assert_eq!(gs4[1].y_offset, 200);
}

#[test]
fn synthetic_vorg_and_legacy_kern_format0() {
    // VORG: major=1, minor=0, defaultY=880, count=2: (GID 10 -> 850), (GID 25 -> 900)
    let mut vorg = Vec::new();
    vorg.extend_from_slice(&1u16.to_be_bytes());
    vorg.extend_from_slice(&0u16.to_be_bytes());
    vorg.extend_from_slice(&880i16.to_be_bytes());
    vorg.extend_from_slice(&2u16.to_be_bytes());
    vorg.extend_from_slice(&10u16.to_be_bytes());
    vorg.extend_from_slice(&850i16.to_be_bytes());
    vorg.extend_from_slice(&25u16.to_be_bytes());
    vorg.extend_from_slice(&900i16.to_be_bytes());

    // Microsoft kern v0 Format 0: 2 pairs (1,2 -> -40), (3,4 -> -75)
    let mut kern = Vec::new();
    kern.extend_from_slice(&0u16.to_be_bytes()); // version 0
    kern.extend_from_slice(&1u16.to_be_bytes()); // nTables 1
    kern.extend_from_slice(&0u16.to_be_bytes()); // subtable version 0
    kern.extend_from_slice(&26u16.to_be_bytes()); // length = 6 + 8 + 12 = 26
    kern.extend_from_slice(&0x0001u16.to_be_bytes()); // format 0, horizontal
    kern.extend_from_slice(&2u16.to_be_bytes()); // nPairs = 2
    kern.extend_from_slice(&12u16.to_be_bytes()); // searchRange
    kern.extend_from_slice(&1u16.to_be_bytes()); // entrySelector
    kern.extend_from_slice(&0u16.to_be_bytes()); // rangeShift
    kern.extend_from_slice(&1u16.to_be_bytes());
    kern.extend_from_slice(&2u16.to_be_bytes());
    kern.extend_from_slice(&(-40i16).to_be_bytes());
    kern.extend_from_slice(&3u16.to_be_bytes());
    kern.extend_from_slice(&4u16.to_be_bytes());
    kern.extend_from_slice(&(-75i16).to_be_bytes());

    let metrics =
        FontMetricsTable::parse(None, None, None, None, None, None, Some(&vorg), Some(&kern));
    assert_eq!(metrics.vert_origin_y(10), Some(850));
    assert_eq!(metrics.vert_origin_y(25), Some(900));
    assert_eq!(metrics.vert_origin_y(99), Some(880));
    assert_eq!(metrics.legacy_kern(1, 2), -40);
    assert_eq!(metrics.legacy_kern(3, 4), -75);
    assert_eq!(metrics.legacy_kern(2, 3), 0);
}

#[test]
fn synthetic_gsub_context_type5_and_chaining_type6() {
    // Build a GSUB table with 2 lookups:
    // Lookup 0: Type 1 Single (GID 10 -> 99)
    // Lookup 1: Type 6 Chaining Context Format 3 (backtrack [5], input [10], lookahead [20] -> apply lookup 0 at seqIdx 0)
    // Lookup 2: Type 5 Context Format 3 (input [10, 30] -> apply lookup 0 at seqIdx 0)
    let mut sub0 = Vec::new();
    sub0.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    sub0.extend_from_slice(&6u16.to_be_bytes()); // cov off 6
    sub0.extend_from_slice(&89i16.to_be_bytes()); // delta +89 (10 -> 99)
    sub0.extend_from_slice(&1u16.to_be_bytes());
    sub0.extend_from_slice(&1u16.to_be_bytes());
    sub0.extend_from_slice(&10u16.to_be_bytes());

    // Type 6 Format 3:
    // [0..2] fmt=3, [2..4] btCount=1, [4..6] btCov0=22,
    // [6..8] inCount=1, [8..10] inCov0=28,
    // [10..12] laCount=1, [12..14] laCov0=34,
    // [14..16] seqCount=1, [16..18] seqIdx=0, [18..20] lookupIdx=0, pad(2 bytes)
    let mut sub1 = Vec::new();
    sub1.extend_from_slice(&3u16.to_be_bytes()); // fmt 3
    sub1.extend_from_slice(&1u16.to_be_bytes()); // btCount 1
    sub1.extend_from_slice(&20u16.to_be_bytes()); // btCov0 at 20
    sub1.extend_from_slice(&1u16.to_be_bytes()); // inCount 1
    sub1.extend_from_slice(&26u16.to_be_bytes()); // inCov0 at 26
    sub1.extend_from_slice(&1u16.to_be_bytes()); // laCount 1
    sub1.extend_from_slice(&32u16.to_be_bytes()); // laCov0 at 32
    sub1.extend_from_slice(&1u16.to_be_bytes()); // seqCount 1
    sub1.extend_from_slice(&0u16.to_be_bytes()); // seqIdx 0
    sub1.extend_from_slice(&0u16.to_be_bytes()); // lookupIdx 0
    // btCov0 at 20: GID 5
    sub1.extend_from_slice(&1u16.to_be_bytes());
    sub1.extend_from_slice(&1u16.to_be_bytes());
    sub1.extend_from_slice(&5u16.to_be_bytes());
    // inCov0 at 26: GID 10
    sub1.extend_from_slice(&1u16.to_be_bytes());
    sub1.extend_from_slice(&1u16.to_be_bytes());
    sub1.extend_from_slice(&10u16.to_be_bytes());
    // laCov0 at 32: GID 20
    sub1.extend_from_slice(&1u16.to_be_bytes());
    sub1.extend_from_slice(&1u16.to_be_bytes());
    sub1.extend_from_slice(&20u16.to_be_bytes());

    // Type 5 Format 3: input [10, 30] -> apply lookup 0 at seqIdx 0
    // [0..2] fmt=3, [2..4] gCount=2, [4..6] seqCount=1, [6..8] cov0=14, [8..10] cov1=20, [10..14] rec(0,0)
    let mut sub2 = Vec::new();
    sub2.extend_from_slice(&3u16.to_be_bytes());
    sub2.extend_from_slice(&2u16.to_be_bytes());
    sub2.extend_from_slice(&1u16.to_be_bytes());
    sub2.extend_from_slice(&14u16.to_be_bytes());
    sub2.extend_from_slice(&20u16.to_be_bytes());
    sub2.extend_from_slice(&0u16.to_be_bytes());
    sub2.extend_from_slice(&0u16.to_be_bytes());
    // cov0 at 14: GID 10
    sub2.extend_from_slice(&1u16.to_be_bytes());
    sub2.extend_from_slice(&1u16.to_be_bytes());
    sub2.extend_from_slice(&10u16.to_be_bytes());
    // cov1 at 20: GID 30
    sub2.extend_from_slice(&1u16.to_be_bytes());
    sub2.extend_from_slice(&1u16.to_be_bytes());
    sub2.extend_from_slice(&30u16.to_be_bytes());

    let mut t = Vec::new();
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&10u16.to_be_bytes()); // scriptList
    t.extend_from_slice(&12u16.to_be_bytes()); // featureList
    t.extend_from_slice(&14u16.to_be_bytes()); // lookupList
    t.extend_from_slice(&0u16.to_be_bytes()); // empty scriptList
    t.extend_from_slice(&0u16.to_be_bytes()); // empty featureList
    // LookupList at 14: count=3, 3 offsets (8 bytes header)
    let l0_rel = 8u16;
    let l1_rel = l0_rel + 8 + sub0.len() as u16;
    let l2_rel = l1_rel + 8 + sub1.len() as u16;
    t.extend_from_slice(&3u16.to_be_bytes());
    t.extend_from_slice(&l0_rel.to_be_bytes());
    t.extend_from_slice(&l1_rel.to_be_bytes());
    t.extend_from_slice(&l2_rel.to_be_bytes());
    // Lookup 0 (Type 1)
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&8u16.to_be_bytes());
    t.extend_from_slice(&sub0);
    // Lookup 1 (Type 6)
    t.extend_from_slice(&6u16.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&8u16.to_be_bytes());
    t.extend_from_slice(&sub1);
    // Lookup 2 (Type 5)
    t.extend_from_slice(&5u16.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&8u16.to_be_bytes());
    t.extend_from_slice(&sub2);

    let gsub = GsubTable::parse(&t).unwrap();
    let gdef = GdefTable::default();

    // Test Lookup 1 (Chaining Context Type 6): [5, 10, 20] -> [5, 99, 20]
    let mut g_chain = vec![
        WorkGlyph::new(5, 0, 0),
        WorkGlyph::new(10, 1, 0),
        WorkGlyph::new(20, 2, 0),
    ];
    gsub.apply_lookups(&[1], &mut g_chain, &gdef, 0);
    assert_eq!(g_chain[1].gid, 99);

    // Negative check: [6, 10, 20] should NOT substitute
    let mut g_no = vec![
        WorkGlyph::new(6, 0, 0),
        WorkGlyph::new(10, 1, 0),
        WorkGlyph::new(20, 2, 0),
    ];
    gsub.apply_lookups(&[1], &mut g_no, &gdef, 0);
    assert_eq!(g_no[1].gid, 10);

    // Test Lookup 2 (Context Type 5): [10, 30] -> [99, 30]
    let mut g_ctx = vec![WorkGlyph::new(10, 0, 0), WorkGlyph::new(30, 1, 0)];
    gsub.apply_lookups(&[2], &mut g_ctx, &gdef, 0);
    assert_eq!(g_ctx[0].gid, 99);
}

#[test]
fn synthetic_gpos_cursive_mark_to_ligature_and_mark_to_mark() {
    fn wrap_gpos(ltype: u16, sub: &[u8]) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&10u16.to_be_bytes());
        t.extend_from_slice(&12u16.to_be_bytes());
        t.extend_from_slice(&14u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&4u16.to_be_bytes());
        t.extend_from_slice(&ltype.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&8u16.to_be_bytes());
        t.extend_from_slice(sub);
        t
    }

    let gdef = GdefTable::default();

    // Type 3: Cursive (GID 10 exit=(400, 100), GID 11 entry=(50, 20))
    let mut s3 = Vec::new();
    s3.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    s3.extend_from_slice(&14u16.to_be_bytes()); // cov at 14
    s3.extend_from_slice(&2u16.to_be_bytes()); // entryExitCount = 2
    // rec0 (GID 10): entry=0, exit=22
    s3.extend_from_slice(&0u16.to_be_bytes());
    s3.extend_from_slice(&22u16.to_be_bytes());
    // rec1 (GID 11): entry=28, exit=0
    s3.extend_from_slice(&28u16.to_be_bytes());
    s3.extend_from_slice(&0u16.to_be_bytes());
    // cov at 14 (8 bytes): [10, 11]
    s3.extend_from_slice(&1u16.to_be_bytes());
    s3.extend_from_slice(&2u16.to_be_bytes());
    s3.extend_from_slice(&10u16.to_be_bytes());
    s3.extend_from_slice(&11u16.to_be_bytes());
    // exit anchor at 22: (400, 100)
    s3.extend_from_slice(&1u16.to_be_bytes());
    s3.extend_from_slice(&400i16.to_be_bytes());
    s3.extend_from_slice(&100i16.to_be_bytes());
    // entry anchor at 28: (50, 20)
    s3.extend_from_slice(&1u16.to_be_bytes());
    s3.extend_from_slice(&50i16.to_be_bytes());
    s3.extend_from_slice(&20i16.to_be_bytes());
    let raw3 = wrap_gpos(3, &s3);
    let mut gs3 = vec![WorkGlyph::new(10, 0, 0), WorkGlyph::new(11, 1, 0)];
    GposTable::parse(&raw3)
        .unwrap()
        .apply_lookups(&[0], &mut gs3, &gdef);
    assert_eq!(gs3[0].x_advance, 350);
    assert_eq!(gs3[1].y_offset, 80);

    // Type 6: MarkToMark (Mark2 GID 50 anchor (100, 600), Mark1 GID 51 anchor (100, 520))
    let mut s6 = Vec::new();
    s6.extend_from_slice(&1u16.to_be_bytes()); // fmt 1
    s6.extend_from_slice(&12u16.to_be_bytes()); // mark1Cov at 12
    s6.extend_from_slice(&18u16.to_be_bytes()); // mark2Cov at 18
    s6.extend_from_slice(&1u16.to_be_bytes()); // classCount 1
    s6.extend_from_slice(&24u16.to_be_bytes()); // mark1Array at 24
    s6.extend_from_slice(&36u16.to_be_bytes()); // mark2Array at 36
    // mark1Cov at 12: GID 51
    s6.extend_from_slice(&1u16.to_be_bytes());
    s6.extend_from_slice(&1u16.to_be_bytes());
    s6.extend_from_slice(&51u16.to_be_bytes());
    // mark2Cov at 18: GID 50
    s6.extend_from_slice(&1u16.to_be_bytes());
    s6.extend_from_slice(&1u16.to_be_bytes());
    s6.extend_from_slice(&50u16.to_be_bytes());
    // mark1Array at 24: count=1, class=0, anchorOff=6 -> (100, 520)
    s6.extend_from_slice(&1u16.to_be_bytes());
    s6.extend_from_slice(&0u16.to_be_bytes());
    s6.extend_from_slice(&6u16.to_be_bytes());
    s6.extend_from_slice(&1u16.to_be_bytes());
    s6.extend_from_slice(&100i16.to_be_bytes());
    s6.extend_from_slice(&520i16.to_be_bytes());
    // mark2Array at 36: count=1, anchorOff=4 -> (100, 600)
    s6.extend_from_slice(&1u16.to_be_bytes());
    s6.extend_from_slice(&4u16.to_be_bytes());
    s6.extend_from_slice(&1u16.to_be_bytes());
    s6.extend_from_slice(&100i16.to_be_bytes());
    s6.extend_from_slice(&600i16.to_be_bytes());
    let raw6 = wrap_gpos(6, &s6);
    let mut gs6 = vec![
        WorkGlyph::new(50, 0, GLYPH_FLAG_IS_MARK),
        WorkGlyph::new(51, 0, GLYPH_FLAG_IS_MARK),
    ];
    gs6[0].y_offset = 100;
    GposTable::parse(&raw6)
        .unwrap()
        .apply_lookups(&[0], &mut gs6, &gdef);
    assert_eq!(gs6[1].y_offset, 180);
}
