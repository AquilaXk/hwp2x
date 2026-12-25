use super::*;
use crate::model::{
    FieldControl, FieldKind, FillBrush, HeadingKind, ImageFill, ImageFillMode, IndexMarkControl,
    LineSeg, LineSpacingKind, NumberFormat, NumberingAlign, NumberingLevel, NumberingRestart,
    PageNumPos, ParaShape, ParaVerticalAlign, ParameterItem, ParameterList, ParameterValue,
    RichBorderEdge, RichBorderFill, RichBulletDef, RichFieldControl, RichFieldKind,
    RichNumberingDef, SolidFill, SummaryInformation, TextOffsetType,
};
use crate::renderer::layout_v2::compat::{CompatFlags, GridContainerScope, LineMetricsInput};
use crate::units::{ColorRef, HwpUnit, Margins};
use std::collections::BTreeMap;

#[test]
fn numbering_all_19_hancom_scripts_and_extended_korean_scripts() {
    // 1. All 19 canonical Hancom NumberFormat variants
    assert_eq!(format_hancom_number(NumberFormat::Digit, 12, None), "12");
    assert_eq!(
        format_hancom_number(NumberFormat::CircledDigit, 1, None),
        "①"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::CircledDigit, 20, None),
        "⑳"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::CircledDigit, 21, None),
        "㉑"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::CircledDigit, 36, None),
        "㊱"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::CircledDigit, 50, None),
        "㊿"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::UpperRoman, 14, None),
        "XIV"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::LowerRoman, 19, None),
        "xix"
    );
    assert_eq!(format_hancom_number(NumberFormat::UpperAlpha, 1, None), "A");
    assert_eq!(
        format_hancom_number(NumberFormat::UpperAlpha, 27, None),
        "AA"
    );
    assert_eq!(format_hancom_number(NumberFormat::LowerAlpha, 3, None), "c");
    assert_eq!(
        format_hancom_number(NumberFormat::CircledUpperAlpha, 1, None),
        "Ⓐ"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::CircledLowerAlpha, 2, None),
        "ⓑ"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HangulSyllable, 1, None),
        "가"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HangulSyllable, 3, None),
        "다"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HangulSyllable, 14, None),
        "하"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::CircledHangulSyllable, 1, None),
        "㉮"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HangulJamo, 1, None),
        "ㄱ"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HangulJamo, 14, None),
        "ㅎ"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::CircledHangulJamo, 1, None),
        "㉠"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HangulDigit, 1, None),
        "일"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HangulDigit, 10, None),
        "십"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HangulDigit, 23, None),
        "이십삼"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HangulDigit, 1234, None),
        "천이백삼십사"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaDigit, 1, None),
        "一"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaDigit, 11, None),
        "十一"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaDigit, 23, None),
        "二十三"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaDigit, 1234, None),
        "千二百三十四"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::CircledHanjaDigit, 1, None),
        "㊀"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::CircledHanjaDigit, 10, None),
        "㊉"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaGapEul, 1, None),
        "갑"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaGapEul, 3, None),
        "병"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaGapEul, 10, None),
        "계"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaGapEulHanja, 1, None),
        "甲"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaGapEulHanja, 2, None),
        "乙"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::HanjaGapEulHanja, 3, None),
        "丙"
    );
    assert_eq!(format_hancom_number(NumberFormat::FourSymbol, 1, None), "※");
    assert_eq!(format_hancom_number(NumberFormat::FourSymbol, 4, None), "○");
    assert_eq!(
        format_hancom_number(NumberFormat::FourSymbol, 5, None),
        "※※"
    );
    assert_eq!(
        format_hancom_number(NumberFormat::UserChar, 3, Some('◆')),
        "◆◆◆"
    );

    // 2. Extended Korean native (`하나둘셋`) & parenthesized (`괄호문자`) scripts
    assert_eq!(
        format_script_number(HancomNumberScript::NativeKorean, 1, None),
        "하나"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::NativeKorean, 2, None),
        "둘"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::NativeKorean, 3, None),
        "셋"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::NativeKorean, 11, None),
        "열하나"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::NativeKorean, 22, None),
        "스물둘"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::NativeKorean, 99, None),
        "아흔아홉"
    );

    assert_eq!(
        format_script_number(HancomNumberScript::ParenDigit, 1, None),
        "⑴"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::ParenDigit, 20, None),
        "⒇"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::ParenDigit, 21, None),
        "(21)"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::ParenLowerAlpha, 1, None),
        "⒜"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::ParenHangulJamo, 1, None),
        "㈀"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::ParenHangulSyllable, 1, None),
        "㈎"
    );
    assert_eq!(
        format_script_number(HancomNumberScript::ParenHanjaDigit, 1, None),
        "㈠"
    );
}

#[test]
fn numbering_10_level_cascading_templates_and_auto_restart() {
    let mut engine = NumberingEngine::new();
    engine.register_definition(preset_decimal_cascading_numbering(1));

    let r1 = engine.advance(true, 1, 0, NumberingRestart::ContinuePrevious);
    assert_eq!(r1.label, "1.");
    let r2 = engine.advance(true, 1, 1, NumberingRestart::ContinuePrevious);
    assert_eq!(r2.label, "1.1.");
    let r3 = engine.advance(true, 1, 2, NumberingRestart::ContinuePrevious);
    assert_eq!(r3.label, "1.1.1.");
    let r4 = engine.advance(true, 1, 2, NumberingRestart::ContinuePrevious);
    assert_eq!(r4.label, "1.1.2.");

    // Advancing level 0 must automatically restart levels 1..10!
    let r5 = engine.advance(true, 1, 0, NumberingRestart::ContinuePrevious);
    assert_eq!(r5.label, "2.");
    assert_eq!(r5.counters[1], 0);
    assert_eq!(r5.counters[2], 0);

    // Jumping directly from level 0 -> level 9 (10th level) initializes skipped ancestors to 1
    let r10 = engine.advance(true, 1, 9, NumberingRestart::ContinuePrevious);
    assert_eq!(r10.label, "2.1.1.1.1.1.1.1.1.1.");
    let r10_next = engine.advance(true, 1, 9, NumberingRestart::ContinuePrevious);
    assert_eq!(r10_next.label, "2.1.1.1.1.1.1.1.1.2.");

    // Explicit NewStart restarts level 9 back to 1
    let r10_reset = engine.advance(true, 1, 9, NumberingRestart::NewStart);
    assert_eq!(r10_reset.label, "2.1.1.1.1.1.1.1.1.1.");

    // Korean mixed-script template with `^^` literal escape
    let mut def = RichNumberingDef {
        id: 2,
        ..Default::default()
    };
    def.levels[0].format_string = "제^1장".to_string();
    def.levels[0].num_format = NumberFormat::HangulDigit;
    def.levels[1].format_string = "^^(^1-^2)".to_string();
    def.levels[1].num_format = NumberFormat::HangulSyllable;
    engine.register_definition(def);

    let k1 = engine.advance(false, 2, 0, NumberingRestart::ContinuePrevious);
    assert_eq!(k1.label, "제일장");
    let k2 = engine.advance(false, 2, 1, NumberingRestart::ContinuePrevious);
    assert_eq!(k2.label, "^(일-가)");
}

#[test]
fn numbering_hanging_indent_and_checkable_image_bullets() {
    let mut ps = ParaShape {
        margin_left: HwpUnit::from_px(30.0),
        indent: HwpUnit::from_px(-20.0),
        ..ParaShape::default()
    };
    let mut lvl = NumberingLevel::for_level(1, "^1.", NumberFormat::Digit);
    lvl.align = NumberingAlign::Right;
    lvl.text_offset_type = TextOffsetType::Percent;
    lvl.text_distance = HwpUnit::new(50); // 50% of 14px = 7px
    lvl.auto_indent = true;

    let pos = compute_marker_position(&lvl, &ps, 10.0, 14.0);
    assert!((pos.slot_x_px - 10.0).abs() < 1e-6);
    assert!((pos.text_distance_px - 7.0).abs() < 1e-6);
    assert!(pos.glyph_x_px >= pos.slot_x_px);
    assert!(
        pos.first_line_text_x_px
            >= pos.glyph_x_px + pos.glyph_width_px + pos.text_distance_px - 1e-6
    );

    // Wide marker triggers auto_indent expansion to avoid collision
    let wide = compute_marker_position(&lvl, &ps, 40.0, 14.0);
    assert!(wide.auto_indent_expanded);
    assert!((wide.first_line_text_x_px - wide.continuation_line_x_px).abs() < 1e-6);
    assert!(wide.first_line_text_x_px > 30.0);

    // Checkable bullet: unchecked vs checked
    let chk = preset_checkable_bullet(5, HwpUnit::from_px(6.0));
    let mut ctx = BulletLayoutContext::from_font_size(14.0);
    ctx.is_checked = false;
    let unchecked = resolve_bullet_layout(&chk, &ps, &ctx);
    assert_eq!(
        unchecked.visual,
        BulletVisual::Checkable {
            glyph: '☐',
            checked: false
        }
    );
    ctx.is_checked = true;
    let checked = resolve_bullet_layout(&chk, &ps, &ctx);
    assert_eq!(
        checked.visual,
        BulletVisual::Checkable {
            glyph: '☑',
            checked: true
        }
    );

    // Image bullet: aspect-ratio scaling and vertical centering above baseline
    ps.heading_kind = HeadingKind::Bullet;
    let img_bullet = RichBulletDef {
        id: 9,
        head: lvl,
        bullet_char: '•',
        check_bullet_char: None,
        use_image: true,
        image_fill: Some(ImageFill {
            mode: ImageFillMode::Total,
            bin_data_id: 42,
            ..ImageFill::default()
        }),
        raw_data: None,
    };
    ctx.image_intrinsic_px = Some((32.0, 16.0)); // 2:1 aspect ratio
    let img_res = resolve_bullet_layout(&img_bullet, &ps, &ctx);
    match img_res.visual {
        BulletVisual::Image {
            bin_data_id,
            image_rect,
            ..
        } => {
            assert_eq!(bin_data_id, 42);
            assert!((image_rect.width / image_rect.height - 2.0).abs() < 1e-6);
            assert!(image_rect.y + image_rect.height <= img_res.baseline_offset_px + 2.0);
        }
        other => panic!("expected image bullet, got {other:?}"),
    }
}

#[test]
fn fields_eval_korean_iso_dates_summary_pagenum_clickhere() {
    // Monday, 2026-12-21 09:54:07
    let dt = CalendarDateTime::new(2026, 12, 21, 9, 54, 7);
    assert_eq!(dt.weekday_sun0(), 1);
    assert_eq!(
        dt.format("yyyy년 M월 d일 (ddd) HH:mm", FieldLocale::Korean),
        "2026년 12월 21일 (월) 09:54"
    );
    assert_eq!(
        dt.format("yyyy년 MM월 dd일 dddd tt hh:mm:ss", FieldLocale::Korean),
        "2026년 12월 21일 월요일 오전 09:54:07"
    );
    assert_eq!(
        dt.format("yyyy-MM-dd (ddd) HH:mm", FieldLocale::English),
        "2026-12-21 (Mon) 09:54"
    );
    assert_eq!(
        dt.format("%Y년 %m월 %d일 (%a) %p %I:%M", FieldLocale::Korean),
        "2026년 12월 21일 (월) 오전 09:54"
    );

    // Leap year date check: 2024-02-29 is Thursday (`목`)
    let leap = CalendarDateTime::new(2024, 2, 29, 15, 5, 0);
    assert!(CalendarDateTime::is_leap_year(2024));
    assert!(!CalendarDateTime::is_leap_year(2026));
    assert_eq!(
        leap.format("yyyy년 M월 d일 (ddd) tt h:mm", FieldLocale::Korean),
        "2024년 2월 29일 (목) 오후 3:05"
    );

    let mut ctx = FieldEvalContext::new(dt);
    ctx.total_pages = 12;
    ctx.summary = SummaryInformation {
        title: "공공 표준 보고서".to_string(),
        author: "홍길동".to_string(),
        subject: "HWP 조판".to_string(),
        created: "2026-01-15".to_string(),
        ..SummaryInformation::default()
    };

    let site = FieldEvalSite {
        page_index: 2,
        page_number: 3,
        section_index: 0,
        para_index: 5,
        y_px: 200.0,
        number_format: NumberFormat::Digit,
    };

    assert_eq!(ctx.eval_summary("제목"), "공공 표준 보고서");
    assert_eq!(ctx.eval_summary("author"), "홍길동");
    assert_eq!(ctx.eval_date("yyyy-MM-dd", true), "2026-01-15");

    // PageNum / TotalPage with decorator & CircledDigit
    let pnum_field = FieldControl {
        kind: FieldKind::PageNum,
        name: "PageNum".to_string(),
        command: String::new(),
        instruction: String::new(),
        text: String::new(),
    };
    let total_field = FieldControl {
        kind: FieldKind::PageNum,
        name: "총쪽수".to_string(),
        command: "TotalPage".to_string(),
        instruction: String::new(),
        text: String::new(),
    };
    assert_eq!(ctx.evaluate_legacy_field(&pnum_field, &site), "3");
    assert_eq!(ctx.evaluate_legacy_field(&total_field, &site), "12");
    ctx.page_num_pos = Some(PageNumPos {
        dash: true,
        format: NumberFormat::UpperRoman,
        ..PageNumPos::default()
    });
    assert_eq!(ctx.evaluate_legacy_field(&pnum_field, &site), "- III -");

    // ClickHere: Screen shows instruction when clean; Print suppresses clean placeholder; dirty shows text
    let mut clk = RichFieldControl {
        kind: RichFieldKind::ClickHere,
        instruction: "성명을 입력하세요".to_string(),
        text: String::new(),
        dirty: false,
        ..RichFieldControl::default()
    };
    ctx.profile = FieldRenderProfile::Screen;
    assert_eq!(ctx.evaluate_rich_field(&clk, &site), "성명을 입력하세요");
    ctx.profile = FieldRenderProfile::Print;
    assert_eq!(ctx.evaluate_rich_field(&clk, &site), "");
    clk.dirty = true;
    clk.text = "이순신".to_string();
    assert_eq!(ctx.evaluate_rich_field(&clk, &site), "이순신");
}

#[test]
fn fields_eval_cross_ref_page_above_below_text_and_paranum() {
    let mut ctx = FieldEvalContext::new(CalendarDateTime::default());
    ctx.register_target(CrossRefTarget {
        name: "sec_intro".to_string(),
        page_index: 0,
        page_number: 1,
        section_index: 0,
        para_index: 2,
        y_px: 100.0,
        text: "서론".to_string(),
        para_num: "1.1.".to_string(),
    });
    ctx.register_target(CrossRefTarget {
        name: "sec_conclusion".to_string(),
        page_index: 4,
        page_number: 5,
        section_index: 0,
        para_index: 40,
        y_px: 300.0,
        text: "결론 및 제언".to_string(),
        para_num: "4.2.".to_string(),
    });

    let site = FieldEvalSite {
        page_index: 2,
        page_number: 3,
        section_index: 0,
        para_index: 15,
        y_px: 150.0,
        number_format: NumberFormat::Digit,
    };

    // Korean `위` / `아래`
    assert_eq!(
        ctx.eval_cross_ref("sec_intro", CrossRefDisplayKind::AboveBelow, &site),
        "위"
    );
    assert_eq!(
        ctx.eval_cross_ref("sec_conclusion", CrossRefDisplayKind::AboveBelow, &site),
        "아래"
    );
    assert_eq!(
        ctx.eval_cross_ref("sec_conclusion", CrossRefDisplayKind::Page, &site),
        "5"
    );
    assert_eq!(
        ctx.eval_cross_ref("sec_conclusion", CrossRefDisplayKind::BookmarkText, &site),
        "결론 및 제언"
    );
    assert_eq!(
        ctx.eval_cross_ref("sec_intro", CrossRefDisplayKind::ParaNum, &site),
        "1.1."
    );

    // RichFieldControl with ParameterList
    let rf = RichFieldControl {
        kind: RichFieldKind::CrossRef,
        parameters: ParameterList {
            set_id: 0,
            items: vec![
                ParameterItem {
                    item_id: 1,
                    name: Some("Target".to_string()),
                    value: ParameterValue::BStr("sec_intro".to_string()),
                },
                ParameterItem {
                    item_id: 2,
                    name: Some("Kind".to_string()),
                    value: ParameterValue::BStr("above_below".to_string()),
                },
            ],
        },
        ..RichFieldControl::default()
    };
    assert_eq!(ctx.evaluate_rich_field(&rf, &site), "위");

    ctx.locale = FieldLocale::English;
    assert_eq!(ctx.evaluate_rich_field(&rf, &site), "above");
    assert_eq!(
        ctx.eval_cross_ref("sec_conclusion", CrossRefDisplayKind::AboveBelow, &site),
        "below"
    );
}

#[test]
fn fields_eval_toc_lot_lof_and_choseong_index_compilers() {
    // 1. TOC compiler with max_level=2 and ignored TitleMark
    let headings = vec![
        TocHeadingSource {
            level: 1,
            number_prefix: "1.".to_string(),
            title: "개요".to_string(),
            page_number: 1,
            bookmark_name: Some("h1".to_string()),
            ignored_title_mark: false,
        },
        TocHeadingSource {
            level: 2,
            number_prefix: "1.1.".to_string(),
            title: "배경".to_string(),
            page_number: 2,
            bookmark_name: None,
            ignored_title_mark: false,
        },
        TocHeadingSource {
            level: 3,
            number_prefix: "1.1.1.".to_string(),
            title: "세부 제외".to_string(),
            page_number: 3,
            bookmark_name: None,
            ignored_title_mark: false,
        },
        TocHeadingSource {
            level: 1,
            number_prefix: "2.".to_string(),
            title: "숨김 제목".to_string(),
            page_number: 4,
            bookmark_name: None,
            ignored_title_mark: true,
        },
    ];
    let toc_lines = TocCompiler::compile(
        &headings,
        &TocConfig {
            max_level: 2,
            leader: TabLeaderKind::Dot,
            ..TocConfig::default()
        },
    );
    assert_eq!(toc_lines.len(), 2);
    assert_eq!(toc_lines[0].rendered_line, "1. 개요 ...... 1");
    assert_eq!(toc_lines[1].rendered_line, "  1.1. 배경 ...... 2");

    // 2. LOT (표 차례) & LOF (그림 차례)
    let captions = vec![
        CaptionEntrySource {
            kind: CaptionListKind::Table,
            label: "표 1".to_string(),
            caption_text: "연도별 예산 현황".to_string(),
            page_number: 3,
        },
        CaptionEntrySource {
            kind: CaptionListKind::Figure,
            label: "그림 1".to_string(),
            caption_text: "시스템 아키텍처".to_string(),
            page_number: 5,
        },
    ];
    let lot = CaptionListCompiler::compile(
        &captions,
        CaptionListKind::Table,
        TabLeaderKind::Dot,
        NumberFormat::Digit,
    );
    let lof = CaptionListCompiler::compile(
        &captions,
        CaptionListKind::Figure,
        TabLeaderKind::Dash,
        NumberFormat::Digit,
    );
    assert_eq!(lot.len(), 1);
    assert_eq!(lot[0].rendered_line, "표 1. 연도별 예산 현황 ...... 3");
    assert_eq!(lof.len(), 1);
    assert_eq!(lof[0].rendered_line, "그림 1. 시스템 아키텍처 ------ 5");

    // 3. Korean Choseong-grouped alphabetical Index (`ㄱ..ㅎ` / `A..Z` / `0–9` / `#`)
    let marks = vec![
        IndexOccurrence {
            mark: IndexMarkControl {
                first_key: "한글".to_string(),
                second_key: "조판".to_string(),
            },
            page_number: 3,
        },
        IndexOccurrence {
            mark: IndexMarkControl {
                first_key: "한글".to_string(),
                second_key: "조판".to_string(),
            },
            page_number: 4,
        },
        IndexOccurrence {
            mark: IndexMarkControl {
                first_key: "한글".to_string(),
                second_key: "조판".to_string(),
            },
            page_number: 5,
        },
        IndexOccurrence {
            mark: IndexMarkControl {
                first_key: "까치".to_string(), // ㄲ folds to ㄱ in 14-group mode
                second_key: String::new(),
            },
            page_number: 7,
        },
        IndexOccurrence {
            mark: IndexMarkControl {
                first_key: "가나다".to_string(),
                second_key: String::new(),
            },
            page_number: 2,
        },
        IndexOccurrence {
            mark: IndexMarkControl {
                first_key: "Rust".to_string(),
                second_key: String::new(),
            },
            page_number: 10,
        },
        IndexOccurrence {
            mark: IndexMarkControl {
                first_key: "2026 표준".to_string(),
                second_key: String::new(),
            },
            page_number: 12,
        },
    ];

    let idx = IndexCompiler::compile(&marks, &IndexConfig::default());
    let headers: Vec<&str> = idx.iter().map(|s| s.header.as_str()).collect();
    assert_eq!(headers, vec!["ㄱ", "ㅎ", "R", "0–9"]);
    // Both `가나다` and `까치` live in `ㄱ`
    assert_eq!(idx[0].entries.len(), 2);
    assert_eq!(idx[0].entries[0].first_key, "가나다");
    assert_eq!(idx[0].entries[1].first_key, "까치");
    // Consecutive pages 3, 4, 5 collapse to "3–5"
    assert_eq!(idx[1].entries[0].sub_entries[0].formatted_pages, "3–5");

    // Verify 19-choseong non-folding mode separates ㄲ from ㄱ
    assert_eq!(
        classify_index_group("까치", false),
        IndexGroup::KoreanChoseong('ㄲ')
    );
    assert_eq!(
        classify_index_group("까치", true),
        IndexGroup::KoreanChoseong('ㄱ')
    );
}

#[test]
fn bibliography_apa_ieee_and_kci_formatting() {
    let e_ko1 = BibEntry {
        key: "hong2026a".to_string(),
        kind: BibEntryKind::JournalArticle,
        authors: vec![
            BibAuthor::korean_full("홍길동"),
            BibAuthor::korean_full("이순신"),
            BibAuthor::korean_full("김철수"),
        ],
        title: "한컴 문서 레이아웃 엔진 설계".to_string(),
        container_title: Some("정보과학회논문지".to_string()),
        year: 2026,
        volume: Some("53".to_string()),
        issue: Some("2".to_string()),
        pages: Some("101-125".to_string()),
        doi: Some("10.5626/JOK.2026.53.2.101".to_string()),
        ..BibEntry::default()
    };
    let e_en1 = BibEntry {
        key: "knuth1984".to_string(),
        kind: BibEntryKind::Book,
        authors: vec![BibAuthor::western("Knuth", "Donald Ervin")],
        title: "The TeXbook".to_string(),
        year: 1984,
        publisher: Some("Addison-Wesley".to_string()),
        location: Some("Reading, MA".to_string()),
        ..BibEntry::default()
    };
    let e_en2 = BibEntry {
        key: "knuth1984b".to_string(),
        kind: BibEntryKind::JournalArticle,
        authors: vec![BibAuthor::western("Knuth", "Donald Ervin")],
        title: "Literate Programming".to_string(),
        container_title: Some("The Computer Journal".to_string()),
        year: 1984,
        volume: Some("27".to_string()),
        issue: Some("2".to_string()),
        pages: Some("97-111".to_string()),
        ..BibEntry::default()
    };

    // 1. APA 7th: alphabetical sort + 1984a/1984b disambiguation
    let mut apa = BibliographyCompiler::new(CitationStyle::Apa);
    apa.add_entry(e_ko1.clone());
    apa.add_entry(e_en1.clone());
    apa.add_entry(e_en2.clone());
    let apa_out = apa.compile(false);
    assert_eq!(apa_out.year_suffix_of("knuth1984b"), Some("a"));
    assert_eq!(apa_out.year_suffix_of("knuth1984"), Some("b"));
    assert_eq!(
        apa.format_in_text(&["knuth1984b", "knuth1984"], &apa_out),
        "(Knuth, 1984a; Knuth, 1984b)"
    );
    assert_eq!(
        apa.format_in_text(&["hong2026a"], &apa_out),
        "(홍길동 et al., 2026)"
    );
    assert!(apa_out.items[0].formatted.contains("Knuth, D. E. (1984a)."));

    // 2. IEEE: citation order & range collapsing [1]–[3]
    let mut ieee = BibliographyCompiler::new(CitationStyle::Ieee);
    ieee.add_entry(e_ko1.clone());
    ieee.add_entry(e_en1.clone());
    ieee.add_entry(e_en2.clone());
    ieee.cite("hong2026a");
    ieee.cite("knuth1984");
    ieee.cite("knuth1984b");
    let ieee_out = ieee.compile(true);
    assert_eq!(ieee_out.index_of("hong2026a"), Some(1));
    assert_eq!(ieee_out.index_of("knuth1984"), Some(2));
    assert_eq!(ieee_out.index_of("knuth1984b"), Some(3));
    assert_eq!(
        ieee.format_in_text(&["hong2026a", "knuth1984", "knuth1984b"], &ieee_out),
        "[1]–[3]"
    );
    assert!(ieee_out.items[0].formatted.starts_with("[1] "));
    assert!(
        ieee_out.items[0]
            .formatted
            .contains("vol. 53, no. 2, pp. 101–125")
    );

    // 3. KCI Korean Citation Index: Korean entries sorted BEFORE Western entries, `외` in-text
    let mut kci = BibliographyCompiler::new(CitationStyle::Kci);
    kci.add_entry(e_en1);
    kci.add_entry(e_ko1);
    let kci_out = kci.compile(false);
    assert_eq!(kci_out.items[0].key, "hong2026a");
    assert_eq!(kci_out.items[1].key, "knuth1984");
    assert!(
        kci_out.items[0]
            .formatted
            .starts_with("홍길동, 이순신, 김철수 (2026). 한컴 문서 레이아웃 엔진 설계. 정보과학회논문지, 53(2), 101-125.")
    );
    assert_eq!(
        kci.format_in_text(&["hong2026a"], &kci_out),
        "(홍길동 외, 2026)"
    );
}

#[test]
fn drop_cap_2_3_4_lines_boxed_and_margin_hang() {
    let metrics = DropCapParagraphMetrics::from_body_font(60.0, 100.0, 420.0, 14.0, 160.0);

    let dc2 = compute_drop_cap_layout(
        &DropCapSpec::preset(DropCapMode::TwoLines),
        "한글 문단 첫 글자 장식",
        &metrics,
    )
    .expect("2-line drop cap");
    let dc3 = compute_drop_cap_layout(
        &DropCapSpec::preset(DropCapMode::ThreeLines),
        "한글 문단 첫 글자 장식",
        &metrics,
    )
    .expect("3-line drop cap");
    let dc4 = compute_drop_cap_layout(
        &DropCapSpec::preset(DropCapMode::FourLines),
        "한글 문단 첫 글자 장식",
        &metrics,
    )
    .expect("4-line drop cap");

    assert_eq!(dc2.drop_cap_text, "한");
    assert_eq!(dc2.remaining_text, "글 문단 첫 글자 장식");
    assert_eq!(dc2.spanned_lines, 2);
    assert_eq!(dc3.spanned_lines, 3);
    assert_eq!(dc4.spanned_lines, 4);

    // Strictly monotonic scaling from 2-line -> 3-line -> 4-line
    assert!(dc2.scaled_font_size_px < dc3.scaled_font_size_px);
    assert!(dc3.scaled_font_size_px < dc4.scaled_font_size_px);
    assert!(dc2.exclusion_width_px < dc3.exclusion_width_px);
    assert!(dc3.exclusion_width_px < dc4.exclusion_width_px);

    // First 3 lines indented, line 3 (4th line) recovers full column width!
    let (l0_x, l0_w) = dc3.line_bounds_for(0, 60.0, 420.0);
    let (l2_x, l2_w) = dc3.line_bounds_for(2, 60.0, 420.0);
    let (l3_x, l3_w) = dc3.line_bounds_for(3, 60.0, 420.0);
    assert!((l0_x - (60.0 + dc3.exclusion_width_px)).abs() < 1e-6);
    assert!((l0_x - l2_x).abs() < 1e-6);
    assert!((l0_w - l2_w).abs() < 1e-6);
    assert!((l3_x - 60.0).abs() < 1e-6);
    assert!((l3_w - 420.0).abs() < 1e-6);

    // Boxed drop-cap includes border & padding inside box_rect
    let boxed_spec = DropCapSpec::boxed(
        DropCapMode::ThreeLines,
        ColorRef::rgb(20, 60, 120),
        FillBrush::Solid(SolidFill {
            background_color: Some(ColorRef::rgb(235, 242, 255)),
            ..SolidFill::default()
        }),
        Margins::uniform(HwpUnit::from_px(4.0)),
    );
    let dc_box =
        compute_drop_cap_layout(&boxed_spec, "대한민국", &metrics).expect("boxed drop cap");
    assert!(dc_box.border_width_px > 0.0);
    assert!(dc_box.box_rect.width > dc_box.inner_rect.width);
    assert!(dc_box.box_rect.height > dc_box.inner_rect.height);

    // MarginHang places box in left margin with zero body exclusion!
    let hang_spec = DropCapSpec::preset(DropCapMode::MarginHang { lines: 2 });
    let dc_hang = compute_drop_cap_layout(&hang_spec, "여백 장식", &metrics).expect("margin hang");
    assert_eq!(dc_hang.exclusion_width_px, 0.0);
    assert!(dc_hang.box_rect.x < metrics.content_x_px);
    let (hx, hw) = dc_hang.line_bounds_for(0, 60.0, 420.0);
    assert!((hx - 60.0).abs() < 1e-6);
    assert!((hw - 420.0).abs() < 1e-6);
}

#[test]
fn para_border_merging_connect_ignore_margin_and_page_splits() {
    let mut bfs = BTreeMap::new();
    let solid = RichBorderEdge::solid(HwpUnit::from_mm(0.25), ColorRef::rgb(30, 80, 160));
    bfs.insert(
        1,
        RichBorderFill {
            id: 1,
            left: solid,
            right: solid,
            top: solid,
            bottom: solid,
            fill: FillBrush::Solid(SolidFill {
                background_color: Some(ColorRef::rgb(240, 246, 255)),
                ..SolidFill::default()
            }),
            ..RichBorderFill::default()
        },
    );

    // 3 consecutive paragraphs with connect=true & ignore_margin=true (despite different margins!)
    let mut ps1 = ParaShape {
        border_fill_id: 1,
        border_connect: true,
        border_ignore_margin: true,
        margin_left: HwpUnit::from_px(0.0),
        ..ParaShape::default()
    };
    let ps2 = ParaShape {
        margin_left: HwpUnit::from_px(24.0), // indented child inside callout!
        ..ps1.clone()
    };
    let ps3 = ps1.clone();

    let inputs = vec![
        ParaBorderInput::from_para_shape(0, 0, 0, 50.0, 400.0, 100.0, 120.0, &ps1),
        ParaBorderInput::from_para_shape(1, 0, 0, 50.0, 400.0, 128.0, 150.0, &ps2),
        ParaBorderInput::from_para_shape(2, 0, 0, 50.0, 400.0, 158.0, 180.0, &ps3),
    ];

    let res = merge_paragraph_borders(&inputs, &bfs, PageSplitBorderPolicy::OpenSeam);
    assert_eq!(
        res.boxes.len(),
        1,
        "3 connected paragraphs must collapse into 1 unified callout box"
    );
    let b = &res.boxes[0];
    assert_eq!(b.para_indices, vec![0, 1, 2]);
    assert_eq!(b.outer_rect.x, 50.0);
    assert_eq!(b.outer_rect.width, 400.0);
    assert_eq!(b.outer_rect.y, 100.0);
    assert_eq!(b.outer_rect.height, 80.0); // seamlessly bridges 120..128 and 150..158 gaps!
    assert!(b.ignored_margin);

    // Verify per-paragraph internal seam collapse
    assert_eq!(res.per_paragraph_masks.len(), 3);
    assert!(res.per_paragraph_masks[0].draw_top && !res.per_paragraph_masks[0].draw_bottom);
    assert!(!res.per_paragraph_masks[1].draw_top && !res.per_paragraph_masks[1].draw_bottom);
    assert!(!res.per_paragraph_masks[2].draw_top && res.per_paragraph_masks[2].draw_bottom);

    // When ignore_margin=false and margins differ, Hancom splits into separate boxes
    ps1.border_ignore_margin = false;
    let ps2_diff = ParaShape {
        border_ignore_margin: false,
        margin_left: HwpUnit::from_px(24.0),
        ..ps1.clone()
    };
    let split_inputs = vec![
        ParaBorderInput::from_para_shape(0, 0, 0, 50.0, 400.0, 100.0, 120.0, &ps1),
        ParaBorderInput::from_para_shape(1, 0, 0, 50.0, 400.0, 128.0, 150.0, &ps2_diff),
    ];
    let split_res = merge_paragraph_borders(&split_inputs, &bfs, PageSplitBorderPolicy::OpenSeam);
    assert_eq!(split_res.boxes.len(), 2);

    // Cross-page continuation under OpenSeam vs ClosedBox
    ps1.border_ignore_margin = true;
    let page_split_inputs = vec![
        ParaBorderInput::from_para_shape(0, 0, 0, 50.0, 400.0, 700.0, 760.0, &ps1),
        ParaBorderInput::from_para_shape(1, 1, 0, 50.0, 400.0, 60.0, 110.0, &ps1),
    ];
    let open = merge_paragraph_borders(&page_split_inputs, &bfs, PageSplitBorderPolicy::OpenSeam);
    assert_eq!(open.boxes.len(), 2);
    assert!(open.boxes[0].continues_to_next_container && open.boxes[0].edges.bottom.is_none());
    assert!(open.boxes[1].continued_from_prev_container && open.boxes[1].edges.top.is_none());

    let closed =
        merge_paragraph_borders(&page_split_inputs, &bfs, PageSplitBorderPolicy::ClosedBox);
    assert!(closed.boxes[0].edges.bottom.is_some());
    assert!(closed.boxes[1].edges.top.is_some());
}

#[test]
fn grid_snap_char_grid_line_grid_and_4mode_baseline_reconciliation() {
    let compat = CompatFlags::for_target_program(crate::model::CompatibleTargetProgram::HwpCurrent);
    let grid = DocumentGridSpec {
        line_pitch_px: 24.0,
        char_pitch_px: 16.0,
        grid_origin_x_px: 0.0,
        grid_origin_y_px: 50.0,
        char_grid_mode: CharGridMode::HalfWidthLatin,
    };

    // 1. Horizontal char_grid: Hangul snaps to 16px, Latin run packs then realigns before next Hangul
    let clusters = vec![
        CharGridClusterInput::from_char('한', 13.0), // -> cell [0..16], centered at 1.5
        CharGridClusterInput::from_char('A', 8.0),   // -> packed at 16..24
        CharGridClusterInput::from_char('B', 8.0),   // -> packed at 24..32
        CharGridClusterInput::from_char('1', 7.0),   // -> packed at 32..39
        CharGridClusterInput::from_char('글', 13.0), // -> realigns to next 16px boundary = 48..64!
    ];
    let sol = solve_char_grid_line(&clusters, &grid, true, compat, GridContainerScope::Body);
    assert!(sol.snapped);
    assert!((sol.placements[0].draw_x_px - 1.5).abs() < 1e-6);
    assert!((sol.placements[0].slot_width_px - 16.0).abs() < 1e-6);
    assert!((sol.placements[1].slot_start_x_px - 16.0).abs() < 1e-6);
    assert!((sol.placements[4].slot_start_x_px - 48.0).abs() < 1e-6);
    assert_eq!(sol.grid_cells_used, 4);

    // TableCell scope is exempted by HwpCurrent CompatFlags!
    let exempt = solve_char_grid_line(
        &clusters,
        &grid,
        true,
        compat,
        GridContainerScope::TableCell,
    );
    assert!(!exempt.snapped);
    assert!((exempt.total_advance_px - (13.0 + 8.0 + 8.0 + 7.0 + 13.0)).abs() < 1e-6);

    // MonospaceManuscript (`원고지`) snaps every character to 16px
    let mut manuscript = grid;
    manuscript.char_grid_mode = CharGridMode::MonospaceManuscript;
    let ms_sol = solve_char_grid_line(
        &clusters,
        &manuscript,
        true,
        compat,
        GridContainerScope::Body,
    );
    assert_eq!(ms_sol.grid_cells_used, 5);
    assert!((ms_sol.total_advance_px - 80.0).abs() < 1e-6);

    // 2. Vertical line_grid solver with post-table off-grid cursor re-alignment
    let mut lm_small = LineMetricsInput::from_font_size(14.0, LineSpacingKind::Percent, 160);
    lm_small.snap_to_grid = true;
    let mut lm_tall = LineMetricsInput::from_font_size(26.0, LineSpacingKind::Percent, 120);
    lm_tall.snap_to_grid = true;

    let v_sol = solve_line_grid_vertical(
        &[
            VerticalLineRequest {
                metrics: lm_small,
                forced_min_y_px: None,
            },
            VerticalLineRequest {
                metrics: lm_tall, // ~31.2px -> snaps to 2 slots = 48px
                forced_min_y_px: None,
            },
            VerticalLineRequest {
                metrics: lm_small,
                // Table pushes cursor off-grid to 130px (origin 50 + 80px -> next 24px multiple = 96 -> y=146!)
                forced_min_y_px: Some(130.0),
            },
        ],
        &grid,
        compat,
    );
    assert_eq!(v_sol[0].grid_row_start, 0);
    assert_eq!(v_sol[0].grid_rows_spanned, 1);
    assert!((v_sol[0].top_y_px - 50.0).abs() < 1e-6);
    assert_eq!(v_sol[1].grid_row_start, 1);
    assert_eq!(v_sol[1].grid_rows_spanned, 2);
    assert!((v_sol[1].line_height_px - 48.0).abs() < 1e-6);
    assert_eq!(v_sol[2].grid_row_start, 4);
    assert!((v_sol[2].top_y_px - 146.0).abs() < 1e-6);
    assert!((v_sol[2].realignment_gap_px - 16.0).abs() < 1e-6);

    // 3. Exact 4-mode LineSpacingKind x 4-mode ParaVerticalAlign reconciliation
    let mixed_runs = vec![
        RunVerticalMetrics::text(0, 24.0),
        RunVerticalMetrics::text(1, 12.0),
    ];
    let rec_base = reconcile_line_runs(
        &mixed_runs,
        LineSpacingKind::BetweenLines,
        HwpUnit::from_px(6.0).raw(),
        ParaVerticalAlign::Baseline,
        false,
        0.0,
        GridContainerScope::Body,
        compat,
    );
    assert!((rec_base.line_box.line_height_px - 30.0).abs() < 1e-5);
    // In Baseline align, both 24px and 12px runs share the exact same baseline!
    assert!(
        (rec_base.run_baselines[0].baseline_offset_px
            - rec_base.run_baselines[1].baseline_offset_px)
            .abs()
            < 1e-6
    );

    let rec_top = reconcile_line_runs(
        &mixed_runs,
        LineSpacingKind::AtLeast,
        HwpUnit::from_px(32.0).raw(),
        ParaVerticalAlign::Top,
        false,
        0.0,
        GridContainerScope::Body,
        compat,
    );
    assert!((rec_top.line_box.line_height_px - 32.0).abs() < 1e-5);
    // In Top align, both runs share identical ink_top_px!
    assert!(
        (rec_top.run_baselines[0].ink_top_px - rec_top.run_baselines[1].ink_top_px).abs() < 1e-6
    );

    let rec_center = reconcile_line_runs(
        &mixed_runs,
        LineSpacingKind::Fixed,
        HwpUnit::from_px(28.0).raw(),
        ParaVerticalAlign::Center,
        false,
        0.0,
        GridContainerScope::Body,
        compat,
    );
    assert!((rec_center.line_box.line_height_px - 28.0).abs() < 1e-5);
    let mid0 =
        (rec_center.run_baselines[0].ink_top_px + rec_center.run_baselines[0].ink_bottom_px) * 0.5;
    let mid1 =
        (rec_center.run_baselines[1].ink_top_px + rec_center.run_baselines[1].ink_bottom_px) * 0.5;
    assert!((mid0 - mid1).abs() < 1e-6);

    let rec_bot = reconcile_line_runs(
        &mixed_runs,
        LineSpacingKind::Percent,
        160,
        ParaVerticalAlign::Bottom,
        false,
        0.0,
        GridContainerScope::Body,
        compat,
    );
    assert!(
        (rec_bot.run_baselines[0].ink_bottom_px - rec_bot.run_baselines[1].ink_bottom_px).abs()
            < 1e-6
    );

    // 4. HWP 5.0 LineSeg reconciliation
    let seg = LineSeg {
        line_height: HwpUnit::from_px(24.0),
        line_spacing: HwpUnit::from_px(8.0),
        baseline_distance: HwpUnit::from_px(20.0),
        ..LineSeg::default()
    };
    let seg_rec = reconcile_with_lineseg(&rec_base.line_box, &seg, true);
    assert!(seg_rec.used_lineseg_override);
    assert!((seg_rec.line_height_px - 32.0).abs() < 1e-5);
    assert!((seg_rec.baseline_offset_px - 20.0).abs() < 1e-5);
    assert!((seg_rec.height_delta_px - 2.0).abs() < 1e-5);
}
