use super::sfnt::{
    SFNT_CHECKSUM_MAGIC, SfntFace, SubsetError, compute_sfnt_checksum, read_u16_be, read_u32_be,
};
use super::{SubsetOptions, subset_ttf, subset_ttf_with_options};
use std::path::Path;
use ttf_parser::{Face, GlyphId, OutlineBuilder};

#[derive(Default)]
struct CountingOutline {
    moves: usize,
    lines: usize,
    quads: usize,
    cubics: usize,
    closes: usize,
}

impl OutlineBuilder for CountingOutline {
    fn move_to(&mut self, _x: f32, _y: f32) {
        self.moves += 1;
    }
    fn line_to(&mut self, _x: f32, _y: f32) {
        self.lines += 1;
    }
    fn quad_to(&mut self, _x1: f32, _y1: f32, _x: f32, _y: f32) {
        self.quads += 1;
    }
    fn curve_to(&mut self, _x1: f32, _y1: f32, _x2: f32, _y2: f32, _x: f32, _y: f32) {
        self.cubics += 1;
    }
    fn close(&mut self) {
        self.closes += 1;
    }
}

fn verify_sfnt_directory_and_checksums(ttf: &[u8]) {
    assert!(ttf.len() >= 12);
    assert_eq!(read_u32_be(ttf, 0), Some(0x0001_0000));
    let num_tables = read_u16_be(ttf, 4).unwrap();
    assert_eq!(num_tables, 10, "subset must emit exact 10-table SFNT");

    // Verify whole-font checksum == 0xB1B0AFBA
    assert_eq!(
        compute_sfnt_checksum(ttf),
        SFNT_CHECKSUM_MAGIC,
        "head.checkSumAdjustment must make whole-font checksum equal 0xB1B0AFBA"
    );

    // Verify sorted tag directory & 4-byte alignment & per-table checksums
    let mut prev_tag = [0u8; 4];
    for i in 0..usize::from(num_tables) {
        let rec = 12 + i * 16;
        let tag = [ttf[rec], ttf[rec + 1], ttf[rec + 2], ttf[rec + 3]];
        if i > 0 {
            assert!(tag > prev_tag, "SFNT tags must be strictly sorted");
        }
        prev_tag = tag;

        let expected_sum = read_u32_be(ttf, rec + 4).unwrap();
        let offset = read_u32_be(ttf, rec + 8).unwrap() as usize;
        let length = read_u32_be(ttf, rec + 12).unwrap() as usize;
        assert_eq!(offset % 4, 0, "table offset must be 4-byte aligned");
        assert!(offset + length <= ttf.len());

        let mut slice = ttf[offset..offset + length].to_vec();
        if &tag == b"head" {
            slice[8..12].copy_from_slice(&0u32.to_be_bytes());
        }
        assert_eq!(
            compute_sfnt_checksum(&slice),
            expected_sum,
            "table {:?} checksum mismatch",
            std::str::from_utf8(&tag)
        );
    }
}

fn verify_subset_parity(font_bytes: &[u8], face_index: u32, sample: &str) {
    let chars: Vec<char> = sample.chars().collect();
    let subset = subset_ttf(font_bytes, face_index, &chars).expect("subset_ttf should succeed");
    verify_sfnt_directory_and_checksums(&subset.ttf_bytes);

    let orig_face = Face::parse(font_bytes, face_index).expect("parse original face");
    let sub_face = Face::parse(&subset.ttf_bytes, 0).expect("ttf_parser must parse subset TTF");

    assert_eq!(sub_face.units_per_em(), orig_face.units_per_em());
    assert_eq!(sub_face.number_of_glyphs(), subset.glyph_count);
    assert_eq!(
        subset.gid_map.get(&0),
        Some(&0),
        ".notdef must remain GID 0"
    );
    assert!(
        subset.ttf_bytes.len() < font_bytes.len(),
        "subset ({} bytes) should be smaller than full font ({} bytes)",
        subset.ttf_bytes.len(),
        font_bytes.len()
    );

    // Determinism check: identical inputs produce bit-identical bytes
    let subset2 = subset_ttf(font_bytes, face_index, &chars).expect("second subset");
    assert_eq!(subset.ttf_bytes, subset2.ttf_bytes);
    assert_eq!(subset.subset_tag, subset2.subset_tag);
    assert_eq!(subset.subset_tag.len(), 6);
    assert!(subset.subset_tag.bytes().all(|b| b.is_ascii_uppercase()));

    for ch in chars {
        let Some(orig_gid) = orig_face.glyph_index(ch) else {
            continue;
        };
        if orig_gid.0 == 0 {
            continue;
        }
        let sub_gid = sub_face
            .glyph_index(ch)
            .unwrap_or_else(|| panic!("subset cmap missing U+{:04X}", ch as u32));
        assert_eq!(
            subset.unicode_to_new_gid.get(&(ch as u32)),
            Some(&sub_gid.0)
        );
        assert_eq!(subset.gid_map.get(&orig_gid.0), Some(&sub_gid.0));

        // Exact advance width parity
        assert_eq!(
            sub_face.glyph_hor_advance(sub_gid),
            orig_face.glyph_hor_advance(orig_gid),
            "advance width mismatch for U+{:04X}",
            ch as u32
        );

        // Exact outline extraction parity (works for both simple AND composite glyphs!)
        let mut orig_out = CountingOutline::default();
        let mut sub_out = CountingOutline::default();
        let orig_bbox = orig_face.outline_glyph(orig_gid, &mut orig_out);
        let sub_bbox = sub_face.outline_glyph(sub_gid, &mut sub_out);
        assert_eq!(
            orig_bbox, sub_bbox,
            "outline bbox mismatch for U+{:04X}",
            ch as u32
        );
        assert_eq!(orig_out.moves, sub_out.moves);
        assert_eq!(orig_out.lines, sub_out.lines);
        assert_eq!(orig_out.quads, sub_out.quads);
        assert_eq!(orig_out.closes, sub_out.closes);
    }

    // Verify .notdef glyph parses cleanly too
    let mut notdef_out = CountingOutline::default();
    let _ = sub_face.outline_glyph(GlyphId(0), &mut notdef_out);
}

#[test]
fn subset_dejavu_sans_latin_and_composite_diacritics() {
    let path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    // Includes precomposed composite diacritics (é, ü, ñ, Á, Ç, ệ, ǟ) that require BFS composite closure!
    let sample = "Hello, World! 0123456789 éüñÁÇệǟ — «HWP2X»";
    verify_subset_parity(&bytes, 0, sample);

    // Ensure composite component GIDs were transitively included beyond just requested chars + .notdef
    let chars: Vec<char> = "é".chars().collect();
    let sub = subset_ttf(&bytes, 0, &chars).unwrap();
    // 'é' in DejaVuSans is a composite of 'e' + acute accent -> glyph_count > 3 (.notdef + space + é)
    assert!(
        sub.glyph_count >= 4,
        "composite glyph 'é' must pull in its component glyphs via BFS closure (got {})",
        sub.glyph_count
    );
}

#[test]
fn subset_liberation_sans_and_preserve_hints_option() {
    let path = "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    verify_subset_parity(
        &bytes,
        0,
        "The quick brown fox jumps over 123 lazy dogs! Café naïve",
    );

    // Also test strip_hints = false
    let chars: Vec<char> = "ABCé".chars().collect();
    let opts = SubsetOptions {
        strip_hints: false,
        ..SubsetOptions::default()
    };
    let sub = subset_ttf_with_options(&bytes, 0, &chars, &opts).unwrap();
    verify_sfnt_directory_and_checksums(&sub.ttf_bytes);
    let parsed = Face::parse(&sub.ttf_bytes, 0).unwrap();
    assert_eq!(parsed.number_of_glyphs(), sub.glyph_count);
}

#[test]
fn subset_ttf_cjk_ipagothic() {
    let path = "/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let sample = "漢字テスト 12345 ABC 괄호「테스트」";
    verify_subset_parity(&bytes, 0, sample);
}

#[test]
fn subset_ttc_collection_wqy_zenhei_korean_and_cjk() {
    let path = "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let sample = "한글 문서 테스트 2026년 漢字 ABC 123";
    // Test extracting face 0 from a real .ttc TrueType Collection!
    verify_subset_parity(&bytes, 0, sample);

    // Out-of-bounds face index must fail cleanly
    let err = subset_ttf(&bytes, 99, &['A']).unwrap_err();
    assert!(matches!(err, SubsetError::FaceIndexOutOfBounds { .. }));
}

#[test]
fn subset_cff_otto_returns_clean_unsupported_flavor_error() {
    let path = "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let err = subset_ttf(&bytes, 0, &['한', '글']).unwrap_err();
    assert!(matches!(err, SubsetError::UnsupportedFlavor(0x4F54_544F)));
}

#[test]
fn subset_handles_astral_plane_codepoints_via_cmap_format12() {
    let path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    if !Path::new(path).exists() {
        return;
    }
    let bytes = std::fs::read(path).unwrap();
    let orig = Face::parse(&bytes, 0).unwrap();
    // Pick any non-BMP glyph actually present in DejaVuSans (e.g., Mathematical Bold A U+1D400 or Domino U+1F030)
    let astral_candidates = [
        '\u{1D400}',
        '\u{1D401}',
        '\u{1D538}',
        '\u{1F030}',
        '\u{10300}',
    ];
    let present: Vec<char> = astral_candidates
        .into_iter()
        .filter(|&c| orig.glyph_index(c).is_some_and(|g| g.0 != 0))
        .collect();
    if present.is_empty() {
        return;
    }
    let mut sample: String = "AB".to_string();
    for ch in &present {
        sample.push(*ch);
    }
    verify_subset_parity(&bytes, 0, &sample);
}

#[test]
fn subset_rejects_malformed_and_truncated_inputs_without_panic() {
    assert!(matches!(
        subset_ttf(&[], 0, &['A']),
        Err(SubsetError::TruncatedHeader)
    ));
    assert!(matches!(
        subset_ttf(b"ttcf\x00\x01\x00\x00", 0, &['A']),
        Err(SubsetError::TruncatedHeader)
    ));
    assert!(matches!(
        SfntFace::parse(&[0u8; 16], 0),
        Err(SubsetError::InvalidTableCount(0))
    ));
}
