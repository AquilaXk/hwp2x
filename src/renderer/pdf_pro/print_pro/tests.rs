use super::*;
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::parser::PdfDocument;
use crate::renderer::pdf_pro::PdfObjectWriter;
use crate::renderer::pdf_pro::cmyk::CmykColor;
use crate::renderer::pdf_pro::pdfa_ua::TableHeaderScope;
use crate::renderer::raster_2d::color_mgmt::icc_parser::{IccColorSpace, IccProfile};
use std::collections::BTreeMap;

/// Build a simple valid multi-page uncompressed PDF for linearization tests.
fn make_sample_multipage_pdf(page_count: usize) -> Vec<u8> {
    let mut writer = PdfObjectWriter::with_capacity(16 + page_count * 3);
    let catalog_id = writer.reserve();
    let pages_id = writer.reserve();
    let shared_font_id = writer.alloc(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    let shared_res_id =
        writer.alloc(format!("<< /Font << /F1 {shared_font_id} 0 R >> >>").into_bytes());

    let mut page_ids = Vec::with_capacity(page_count);
    for idx in 0..page_count {
        let stream_txt = format!(
            "BT /F1 12 Tf 72 720 Td (Linearize Test Page {} of {page_count}) Tj ET\n",
            idx + 1
        );
        let stream_dict = format!("<< /Length {} >>", stream_txt.len());
        let content_id = writer.alloc(crate::renderer::pdf_pro::build_stream_object(
            &stream_dict,
            stream_txt.as_bytes(),
        ));
        let pid = writer.alloc(
            format!(
                "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 595.28 841.89] /Resources {shared_res_id} 0 R /Contents {content_id} 0 R >>"
            )
            .into_bytes(),
        );
        page_ids.push(pid);
    }

    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    writer.set(
        pages_id,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_ids.len()
        )
        .into_bytes(),
    );
    writer.set(
        catalog_id,
        format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes(),
    );
    writer.finish("1.7", catalog_id, None, &BTreeMap::new(), true)
}

#[test]
fn test_01_separation_type2_and_type4_tint_transforms() {
    let mut writer = PdfObjectWriter::with_capacity(16);
    let p485 = SpotColorSpec::pantone_485_c();
    let compiled_t2 = compile_separation_color_space(
        &mut writer,
        "CS_P485",
        &p485,
        AlternateColorSpace::DeviceCmyk,
        false,
    );
    assert!(compiled_t2.type4_postscript_source.is_none());
    assert_eq!(compiled_t2.colorant_names, vec!["PANTONE 485 C"]);

    // Type 4 dot-gain Separation spot ink
    let ks_red_dg = SpotColorSpec::ks_taegeuk_red().with_dot_gain(0.14);
    assert_eq!(ks_red_dg.transform_kind, TintTransformKind::PostScriptType4);
    let compiled_t4 = compile_separation_color_space(
        &mut writer,
        "CS_KSRed",
        &ks_red_dg,
        AlternateColorSpace::DeviceCmyk,
        false,
    );
    let ps = compiled_t4
        .type4_postscript_source
        .as_deref()
        .expect("Type 4 PS source must be recorded");
    let vm = PsType4Vm::new();
    let cmyk_range = [(0.0, 1.0); 4];

    for &t in &[0.0_f64, 0.25, 0.5, 0.75, 1.0] {
        let out = vm
            .evaluate(ps, &[t], Some(&cmyk_range))
            .expect("Type 4 Separation PS must evaluate cleanly");
        assert_eq!(out.len(), 4);
        let expected = ks_red_dg.evaluate_cmyk(t);
        assert!((out[0] - expected.c).abs() < 1e-3);
        assert!((out[1] - expected.m).abs() < 1e-3);
        assert!((out[2] - expected.y).abs() < 1e-3);
        assert!((out[3] - expected.k).abs() < 1e-3);
    }

    // Verify PDF syntax emitted for /Separation with hex-escaped spaces
    let catalog_id = writer.alloc(b"<< /Type /Catalog >>".to_vec());
    let pdf = writer.finish("1.6", catalog_id, None, &BTreeMap::new(), false);
    let pdf_str = String::from_utf8_lossy(&pdf);
    assert!(pdf_str.contains("/Separation /PANTONE#20485#20C /DeviceCMYK"));
    assert!(pdf_str.contains("/FunctionType 2 /Domain [0 1]"));
    assert!(pdf_str.contains("/FunctionType 4 /Domain [0 1]"));
}

#[test]
fn test_02_devicen_multi_ink_nchannel_and_ps_vm_evaluation() {
    let mut writer = PdfObjectWriter::with_capacity(32);
    let gold = SpotColorSpec::metallic_gold_871_c();
    let dn_spec = DeviceNSpec::cmyk_plus_spot("CS_DN_CMYK_Gold", gold);
    let compiled = compile_devicen_color_space(&mut writer, &dn_spec, false)
        .expect("DeviceN compilation should succeed");

    assert!(compiled.attributes_obj_id.is_some());
    assert!(
        compiled
            .component_separation_ids
            .contains_key("PANTONE 871 C")
    );
    assert_eq!(compiled.colorant_names.len(), 5);

    let ps = compiled
        .type4_postscript_source
        .as_deref()
        .expect("DeviceN requires Type 4 PS calculator");
    let vm = PsType4Vm::new();
    let range = [(0.0, 1.0); 4];

    // Check paper white, pure spot, and combined CMYK + Metallic Gold tints
    let cases: [&[f64]; 4] = [
        &[0.0, 0.0, 0.0, 0.0, 0.0],
        &[0.0, 0.0, 0.0, 0.0, 1.0],
        &[0.5, 0.2, 0.0, 0.1, 0.8],
        &[1.0, 0.5, 0.5, 0.25, 0.5],
    ];
    for tints in cases {
        let actual = vm
            .evaluate(ps, tints, Some(&range))
            .expect("DeviceN Type 4 PS evaluation must succeed");
        let expected = dn_spec.evaluate_subtractive_cmyk(tints);
        assert_eq!(actual.len(), 4);
        assert!((actual[0] - expected.c).abs() < 1e-3);
        assert!((actual[1] - expected.m).abs() < 1e-3);
        assert!((actual[2] - expected.y).abs() < 1e-3);
        assert!((actual[3] - expected.k).abs() < 1e-3);
    }

    // Packaging 6-ink order: White Underprint -> CMYK -> Spot Gloss Varnish
    let pkg = DeviceNSpec::packaging_white_cmyk_varnish("CS_DN_Pkg");
    let order = pkg.resolved_printing_order();
    assert_eq!(order.first().map(String::as_str), Some("White Underprint"));
    assert_eq!(order.last().map(String::as_str), Some("Spot Gloss Varnish"));

    let catalog_id = writer.alloc(b"<< /Type /Catalog >>".to_vec());
    let pdf = writer.finish("1.6", catalog_id, None, &BTreeMap::new(), false);
    let pdf_str = String::from_utf8_lossy(&pdf);
    assert!(pdf_str.contains("/Subtype /NChannel"));
    assert!(pdf_str.contains("/MixingHints"));
    assert!(pdf_str.contains("/PrintingOrder"));
    assert!(pdf_str.contains("/Solidities"));
}

#[test]
fn test_03_output_intent_gts_pdfx_fogra39_icc_embedding() {
    let mut writer = PdfObjectWriter::with_capacity(8);
    let spec = OutputIntentSpec::pdfx4_fogra39();
    let emission = emit_output_intent(&mut writer, &spec).expect("FOGRA39 OutputIntent must emit");

    assert_eq!(emission.channel_count, 4);
    assert_eq!(emission.data_color_space, IccColorSpace::Cmyk);
    assert!(emission.raw_icc_len >= 128);
    assert!(emission.stored_icc_len > 0);
    assert!(
        emission.warnings.is_empty(),
        "Unexpected FOGRA39 warnings: {:?}",
        emission.warnings
    );

    let catalog_id = writer.alloc(
        format!(
            "<< /Type /Catalog /OutputIntents [{} 0 R] >>",
            emission.output_intent_obj_id
        )
        .into_bytes(),
    );
    let pdf = writer.finish("1.6", catalog_id, None, &BTreeMap::new(), false);
    let pdf_str = String::from_utf8_lossy(&pdf);
    assert!(pdf_str.contains("/Type /OutputIntent /S /GTS_PDFX"));
    assert!(pdf_str.contains("/OutputConditionIdentifier (FOGRA39)"));
    assert!(pdf_str.contains("/N 4 /Alternate /DeviceCMYK"));
    assert!(pdf_str.contains("/DestOutputProfile"));
}

#[test]
fn test_04_output_intent_gts_pdfa1_srgb_and_mismatch_warning() {
    let mut writer = PdfObjectWriter::with_capacity(8);
    let srgb_spec = OutputIntentSpec::pdfa_srgb();
    let srgb_em = emit_output_intent(&mut writer, &srgb_spec).expect("sRGB OutputIntent must emit");
    assert_eq!(srgb_em.channel_count, 3);
    assert_eq!(srgb_em.data_color_space, IccColorSpace::Rgb);
    assert!(srgb_em.warnings.is_empty());

    // Feeding an sRGB ICC profile into a FOGRA39 CMYK GTS_PDFX preset must warn clearly
    let mismatched =
        OutputIntentSpec::pdfx4_fogra39().with_icc_bytes(IccProfile::srgb().to_bytes());
    let mis_em = emit_output_intent(&mut writer, &mismatched)
        .expect("Valid ICC bytes emit with mismatch warnings");
    assert!(!mis_em.warnings.is_empty());

    // Corrupt/truncated ICC bytes must be rejected with an error
    let corrupt = OutputIntentSpec::pdfx4_fogra39().with_icc_bytes(vec![0u8; 32]);
    assert!(emit_output_intent(&mut writer, &corrupt).is_err());
}

#[test]
fn test_05_overprint_opm1_and_trapnet_hazard_detection() {
    let validator_x4 = OverprintValidator::pdfx4();
    let bad_trap = TrapNetConfig {
        trapped: TrapNetStatus::Unknown,
        ..Default::default()
    };

    let usages = vec![
        // White CMYK with overprint ON -> vanishes on press (PDFX-OP-003)
        PaintedColorUsage {
            label: "white-text".to_string(),
            is_stroke: false,
            overprint: OverprintState::OVERPRINT_OPM1,
            color_space_kind: "DeviceCMYK".to_string(),
            cmyk: Some(CmykColor::WHITE),
            spot_kind: None,
            alpha: 1.0,
        },
        // Spot Varnish with knockout -> destroys underlying CMYK (PDFX-OP-004)
        PaintedColorUsage {
            label: "varnish-knockout".to_string(),
            is_stroke: false,
            overprint: OverprintState::KNOCKOUT,
            color_space_kind: "Separation".to_string(),
            cmyk: None,
            spot_kind: Some(SpotInkKind::Varnish),
            alpha: 1.0,
        },
    ];

    let rep = validator_x4.validate(&usages, &bad_trap);
    assert!(!rep.passed);
    let codes: Vec<&str> = rep.violations.iter().map(|v| v.code.as_str()).collect();
    assert!(codes.contains(&"PDFX-TRAP-001"));
    assert!(codes.contains(&"PDFX-OP-003"));
    assert!(codes.contains(&"PDFX-OP-004"));

    // PDF/X-1a must also reject live transparency
    let validator_x1a = OverprintValidator::pdfx1a();
    let trans_usage = vec![PaintedColorUsage {
        label: "semi-transparent-box".to_string(),
        is_stroke: false,
        overprint: OverprintState::KNOCKOUT,
        color_space_kind: "DeviceCMYK".to_string(),
        cmyk: Some(CmykColor::CYAN),
        spot_kind: None,
        alpha: 0.5,
    }];
    let rep_x1a = validator_x1a.validate(&trans_usage, &TrapNetConfig::default());
    assert!(!rep_x1a.passed);
    assert!(rep_x1a.violations.iter().any(|v| v.code == "PDFX-TR-001"));

    // Raw content stream scan catches `0 0 0 0 k` under `/GS_OP gs`
    let mut gs_map = BTreeMap::new();
    gs_map.insert("GS_OP".to_string(), OverprintState::OVERPRINT_OPM1);
    let stream = b"q /GS_OP gs 0 0 0 0 k 10 10 50 50 re f Q\n";
    let scan_rep = validator_x4.scan_content_stream(stream, &gs_map, &TrapNetConfig::default());
    assert!(!scan_rep.passed);
    assert!(scan_rep.violations.iter().any(|v| v.code == "PDFX-OP-003"));
}

#[test]
fn test_06_page_boxes_hierarchy_valid_and_auto_repair() {
    let boxes = PrepressPageBoxes::from_trim(
        595.28,
        841.89,
        DEFAULT_BLEED_PT,
        DEFAULT_SLUG_PT,
        Some(18.0),
    );
    let full_rep =
        validate_page_box_hierarchy(&boxes, &BoxValidationOptions::full_five_box_chain());
    assert!(
        full_rep.valid,
        "Valid 5-box hierarchy failed: {:?}",
        full_rep.violations
    );
    assert!((full_rep.min_bleed_pt - DEFAULT_BLEED_PT).abs() < 1e-3);
    assert!((full_rep.min_slug_clearance_pt - DEFAULT_SLUG_PT).abs() < 1e-3);

    // Intentionally break nesting so ArtBox & BleedBox exceed outer boxes, then auto-repair
    let broken = PrepressPageBoxes {
        media_box: PdfBoxRect::new(0.0, 0.0, 600.0, 800.0),
        crop_box: Some(PdfBoxRect::new(-10.0, 0.0, 620.0, 800.0)),
        bleed_box: Some(PdfBoxRect::new(5.0, 5.0, 610.0, 810.0)),
        trim_box: Some(PdfBoxRect::new(20.0, 20.0, 580.0, 780.0)),
        art_box: Some(PdfBoxRect::new(10.0, 10.0, 590.0, 790.0)),
    };
    let bad_rep =
        validate_page_box_hierarchy(&broken, &BoxValidationOptions::full_five_box_chain());
    assert!(!bad_rep.valid);

    let repaired = broken.clamp_to_valid_hierarchy();
    let ok_rep =
        validate_page_box_hierarchy(&repaired, &BoxValidationOptions::full_five_box_chain());
    assert!(
        ok_rep.valid,
        "Auto-repaired hierarchy must be valid: {:?}",
        ok_rep.violations
    );

    // Interop round-trip with imposition::PageBoxes
    let imp = repaired.to_imposition_boxes();
    let back = PrepressPageBoxes::from_imposition_boxes(imp);
    assert_eq!(back.media_box, repaired.media_box);
}

#[test]
fn test_07_page_boxes_hierarchy_violations_and_pdfx_trim_art_conflict() {
    // Violate every nesting boundary + PDF/X TrimBox/ArtBox mutual exclusion
    let conflict = PrepressPageBoxes {
        media_box: PdfBoxRect::new(0.0, 0.0, 500.0, 700.0),
        crop_box: Some(PdfBoxRect::new(0.0, 0.0, 520.0, 700.0)),
        bleed_box: Some(PdfBoxRect::new(10.0, 10.0, 530.0, 710.0)),
        trim_box: Some(PdfBoxRect::new(5.0, 5.0, 535.0, 715.0)),
        art_box: Some(PdfBoxRect::new(2.0, 2.0, 540.0, 720.0)),
    };
    let opts = BoxValidationOptions {
        min_bleed_pt: Some(8.5),
        min_slug_clearance_pt: Some(20.0),
        ..BoxValidationOptions::pdfx4()
    };
    let rep = validate_page_box_hierarchy(&conflict, &opts);
    assert!(!rep.valid);
    let kinds: Vec<BoxViolationKind> = rep.violations.iter().map(|v| v.kind).collect();
    assert!(kinds.contains(&BoxViolationKind::CropExceedsMedia));
    assert!(kinds.contains(&BoxViolationKind::BleedExceedsCrop));
    assert!(kinds.contains(&BoxViolationKind::TrimExceedsBleed));
    assert!(kinds.contains(&BoxViolationKind::ArtExceedsTrim));
    assert!(kinds.contains(&BoxViolationKind::PdfXBothTrimAndArtPresent));

    // Missing both TrimBox and ArtBox under PDF/X-4
    let no_trim_or_art = PrepressPageBoxes {
        media_box: PdfBoxRect::new(0.0, 0.0, 595.0, 842.0),
        crop_box: None,
        bleed_box: None,
        trim_box: None,
        art_box: None,
    };
    let rep2 = validate_page_box_hierarchy(&no_trim_or_art, &BoxValidationOptions::pdfx4());
    assert!(!rep2.valid);
    assert!(
        rep2.violations
            .iter()
            .any(|v| v.kind == BoxViolationKind::PdfXMissingTrimAndArt)
    );
}

#[test]
fn test_08_printer_marks_separation_all_crop_bleed_and_bullseye() {
    let boxes = PrepressPageBoxes::from_preset(PressSheetPreset::A4, DEFAULT_BLEED_PT, 32.0);
    let cfg = PrinterMarksConfig {
        crop_style: CropMarkStyle::JapaneseTombo,
        ..PrinterMarksConfig::default()
    };

    let out = generate_printer_marks_stream(&boxes, &cfg);
    assert!(out.uses_separation_all);
    assert!(out.uses_slug_font);
    assert_eq!(out.geometry.registration_bullseyes, 4);
    assert!(out.geometry.crop_mark_segments >= 16);
    assert_eq!(out.geometry.bleed_mark_segments, 8);

    let text = String::from_utf8_lossy(&out.content_stream);
    assert!(text.contains("/CS_All CS 1 SCN"));
    assert!(text.contains("/CS_All cs 1 scn"));
    assert!(
        text.contains(" c\n"),
        "Bullseye rings must emit cubic Bezier circles"
    );

    // Emit the /Separation /All indirect object and check its PDF syntax
    let mut writer = PdfObjectWriter::with_capacity(4);
    let all_cs = emit_registration_all_color_space(&mut writer, "CS_All");
    let cat_id = writer.alloc(b"<< /Type /Catalog >>".to_vec());
    let pdf = writer.finish("1.6", cat_id, None, &BTreeMap::new(), false);
    let pdf_str = String::from_utf8_lossy(&pdf);
    assert!(pdf_str.contains("/Separation /All /DeviceCMYK"));
    assert_eq!(all_cs.colorant_names, vec!["All"]);
}

#[test]
fn test_09_printer_marks_11_step_cmyk_rgb_color_bar_and_slug() {
    let boxes = PrepressPageBoxes::from_preset(PressSheetPreset::A4, DEFAULT_BLEED_PT, 32.0);
    let cfg = PrinterMarksConfig {
        slug_metadata: SlugMetadata {
            job_name: "BROCHURE-2026".to_string(),
            date_iso: "2026-06-15T09:30:00Z".to_string(),
            page_number: 2,
            total_pages: 8,
            plate_names: vec![
                "Cyan".to_string(),
                "Magenta".to_string(),
                "Yellow".to_string(),
                "Black".to_string(),
                "PANTONE 485 C".to_string(),
            ],
            output_condition: "FOGRA39".to_string(),
            scale_label: "100%".to_string(),
        },
        ..PrinterMarksConfig::default()
    };

    let out1 = generate_printer_marks_stream(&boxes, &cfg);
    let out2 = generate_printer_marks_stream(&boxes, &cfg);
    // 100% byte-deterministic (zero std::time)
    assert_eq!(out1.content_stream, out2.content_stream);
    // 11-step C/M/Y/K (44) + 11-step RGB gray (11) + 5 overprint/gray-balance = 60 patches
    assert_eq!(out1.geometry.color_bar_patches, 60);
    assert_eq!(out1.geometry.slug_text_runs, 2);

    let text = String::from_utf8_lossy(&out1.content_stream);
    assert!(text.contains("JOB: BROCHURE-2026 | PAGE 2/8 | 2026-06-15T09:30:00Z | FOGRA39"));
    assert!(text.contains("PLATES: Cyan, Magenta, Yellow, Black, PANTONE 485 C"));
    assert!(
        text.contains(" rg "),
        "Color bar must include RGB grayscale ramp patches"
    );
    assert!(
        text.contains(" k "),
        "Color bar must include CMYK density patches"
    );
}

#[test]
fn test_10_printer_marks_non_intrusion_and_pdfua_artifact_wrapping() {
    let boxes = PrepressPageBoxes::from_preset(PressSheetPreset::A4, DEFAULT_BLEED_PT, 32.0);
    let cfg = PrinterMarksConfig {
        wrap_as_pdfua_artifact: true,
        ..Default::default()
    };
    let out = generate_printer_marks_stream(&boxes, &cfg);
    assert!(out.wrapped_in_artifact);
    assert!(
        !out.geometry.intrudes_trim_box,
        "Printer marks must NEVER intrude inside /TrimBox"
    );
    assert!(
        !out.geometry.exceeds_media_box,
        "Printer marks must stay strictly inside /MediaBox"
    );

    // Scan with PDF/UA-1 content stream scanner -> 100% of marks are inside /Artifact, 0 untagged!
    let scan = scan_page_content_stream_tagging(0, &out.content_stream);
    assert!(scan.total_paint_ops > 20);
    assert_eq!(scan.artifact_ops, scan.total_paint_ops);
    assert!(scan.untagged_ops.is_empty());
    assert_eq!(scan.unbalanced_marked_content, 0);
}

#[test]
fn test_11_pdfua_struct_tree_build_emit_and_parent_tree() {
    let mut tree = UaStructTreeBuilder::new();
    let root = tree.root();
    let h1 = tree.add_elem(
        root,
        UaStructRole::H1,
        UaNodeAttributes {
            title: Some("Annual Print Report".to_string()),
            ..Default::default()
        },
    );
    let m0 = tree.alloc_mcid(h1, 0);
    assert_eq!(m0, 0);

    let tbl = tree.add_elem(
        root,
        UaStructRole::Table,
        UaNodeAttributes {
            table_summary: Some("Ink usage summary".to_string()),
            ..Default::default()
        },
    );
    let tr = tree.add_elem(tbl, UaStructRole::TR, UaNodeAttributes::default());
    let th = tree.add_elem(
        tr,
        UaStructRole::TH,
        UaNodeAttributes {
            id: Some("hdr_plate".to_string()),
            table_scope: Some(TableHeaderScope::Column),
            ..Default::default()
        },
    );
    let m1 = tree.alloc_mcid(th, 0);
    let td = tree.add_elem(
        tr,
        UaStructRole::TD,
        UaNodeAttributes {
            table_headers: vec!["hdr_plate".to_string()],
            ..Default::default()
        },
    );
    let m2 = tree.alloc_mcid(td, 0);
    assert_eq!((m1, m2), (1, 2));

    let fig = tree.add_elem(
        root,
        UaStructRole::Figure,
        UaNodeAttributes {
            alt: Some("CMYK gamut chart".to_string()),
            bbox: Some([72.0, 300.0, 400.0, 520.0]),
            ..Default::default()
        },
    );
    let m3 = tree.alloc_mcid(fig, 1);
    assert_eq!(m3, 0);

    assert_eq!(tree.parent_tree_owner(0, 1), Some(th));
    assert_eq!(tree.parent_tree_owner(1, 0), Some(fig));

    let mut writer = PdfObjectWriter::with_capacity(32);
    let p0 = writer.alloc(b"<< /Type /Page >>".to_vec());
    let p1 = writer.alloc(b"<< /Type /Page >>".to_vec());
    let em = tree.emit(&mut writer, &[p0, p1]);
    assert!(em.id_tree_id.is_some());
    assert_eq!(em.page_struct_parents, vec![0, 1]);
    assert_eq!(em.total_mcid_count, 4);

    let cat_id = writer.alloc(
        format!(
            "<< /Type /Catalog /StructTreeRoot {} 0 R >>",
            em.struct_tree_root_id
        )
        .into_bytes(),
    );
    let pdf = writer.finish("1.7", cat_id, None, &BTreeMap::new(), false);
    let pdf_str = String::from_utf8_lossy(&pdf);
    assert!(pdf_str.contains("/Type /StructTreeRoot"));
    assert!(pdf_str.contains("/ParentTree"));
    assert!(pdf_str.contains("/RoleMap"));
    assert!(pdf_str.contains("/IDTree"));
    assert!(pdf_str.contains("/Scope /Column"));
    assert!(pdf_str.contains("/Alt (CMYK gamut chart)"));
}

#[test]
fn test_12_pdfua_matterhorn_audit_passing_compliant_document() {
    let mut tree = UaStructTreeBuilder::new();
    let root = tree.root();
    let h1 = tree.add_elem(root, UaStructRole::H1, UaNodeAttributes::default());
    let m_h1 = tree.alloc_mcid(h1, 0);
    let h2 = tree.add_elem(root, UaStructRole::H2, UaNodeAttributes::default());
    let m_h2 = tree.alloc_mcid(h2, 0);
    let p = tree.add_elem(root, UaStructRole::P, UaNodeAttributes::default());
    let m_p = tree.alloc_mcid(p, 0);
    let fig = tree.add_elem(
        root,
        UaStructRole::Figure,
        UaNodeAttributes {
            alt: Some("Press registration diagram".to_string()),
            bbox: Some([72.0, 200.0, 300.0, 400.0]),
            ..Default::default()
        },
    );
    let m_fig = tree.alloc_mcid(fig, 0);
    let formula = tree.add_elem(
        root,
        UaStructRole::Formula,
        UaNodeAttributes {
            alt: Some("E equals m c squared".to_string()),
            ..Default::default()
        },
    );
    let m_eq = tree.alloc_mcid(formula, 0);

    let stream = format!(
        "/H1 << /MCID {m_h1} >> BDC BT /F1 18 Tf 72 750 Td (Title) Tj ET EMC\n\
         /H2 << /MCID {m_h2} >> BDC BT /F1 14 Tf 72 720 Td (Section) Tj ET EMC\n\
         /P << /MCID {m_p} >> BDC BT /F1 11 Tf 72 690 Td (Body paragraph) Tj ET EMC\n\
         /Figure << /MCID {m_fig} >> BDC 72 200 228 200 re f EMC\n\
         /Formula << /MCID {m_eq} >> BDC BT /F1 11 Tf 72 150 Td (E=mc2) Tj ET EMC\n\
         /Artifact << /Type /Pagination >> BDC BT /F1 8 Tf 72 30 Td (Page 1) Tj ET EMC\n"
    );

    let auditor = PdfUaAuditor::strict();
    let report =
        auditor.audit_builder(&tree, &[stream.as_bytes()], &PdfUaCatalogContext::default());
    assert!(
        report.compliant,
        "Compliant document should pass Matterhorn audit: {:?}",
        report.findings
    );
    assert!((report.tagged_content_ratio - 1.0).abs() < 1e-9);
    assert_eq!(report.total_untagged_ops, 0);
    assert_eq!(report.verified_mcids, 5);
    assert_eq!(report.heading_outline.len(), 2);
}

#[test]
fn test_13_pdfua_matterhorn_audit_untagged_content_and_nesting() {
    let mut tree = UaStructTreeBuilder::new();
    let p = tree.add_elem(tree.root(), UaStructRole::P, UaNodeAttributes::default());
    let m0 = tree.alloc_mcid(p, 0);

    // Intentionally inject:
    // - untagged Tj (01-001)
    // - Artifact nested inside MCID (01-002)
    // - MCID nested inside Artifact (01-003)
    // - Orphan MCID 99 not mapped in ParentTree (01-005)
    let bad_stream = format!(
        "BT /F1 12 Tf 72 720 Td (Untagged text!) Tj ET\n\
         /P << /MCID {m0} >> BDC /Artifact BMC 10 10 20 20 re f EMC EMC\n\
         /Artifact BMC /P << /MCID 99 >> BDC 30 30 10 10 re f EMC EMC\n"
    );

    let report = PdfUaAuditor::strict().audit_builder(
        &tree,
        &[bad_stream.as_bytes()],
        &PdfUaCatalogContext::default(),
    );
    assert!(!report.compliant);
    assert!(report.has_code("01-001"));
    assert!(report.has_code("01-002"));
    assert!(report.has_code("01-003"));
    assert!(report.has_code("01-005"));
    assert!(report.total_untagged_ops >= 1);
}

#[test]
fn test_14_pdfua_matterhorn_audit_heading_skip_and_missing_alt() {
    let mut tree = UaStructTreeBuilder::new();
    let root = tree.root();
    // Skip H1 -> H3 (14-002) and also mix unnumbered H (14-003)
    let _h1 = tree.add_elem(root, UaStructRole::H1, UaNodeAttributes::default());
    let _h3 = tree.add_elem(root, UaStructRole::H3, UaNodeAttributes::default());
    let _h_unnum = tree.add_elem(root, UaStructRole::H, UaNodeAttributes::default());
    // Figure & Formula without /Alt (13-001, 13-004)
    let _fig = tree.add_elem(root, UaStructRole::Figure, UaNodeAttributes::default());
    let _eq = tree.add_elem(root, UaStructRole::Formula, UaNodeAttributes::default());

    let bad_catalog = PdfUaCatalogContext {
        lang: Some("invalid_lang_tag!!!".to_string()),
        mark_info_marked: false,
        display_doc_title: false,
        title: Some("   ".to_string()),
        has_xmp_metadata: false,
        xmp_pdfua_part: None,
    };

    let report = PdfUaAuditor::strict().audit_builder(&tree, &[b""], &bad_catalog);
    assert!(!report.compliant);
    for expected_code in [
        "06-001", "06-002", "07-001", "07-002", "11-001", "11-006", "13-001", "13-004", "14-002",
        "14-003",
    ] {
        assert!(
            report.has_code(expected_code),
            "Expected Matterhorn code {expected_code}, got {:?}",
            report.failure_codes()
        );
    }
}

#[test]
fn test_15_pdfua_matterhorn_audit_rolemap_cycle_and_table_scope() {
    let mut tree = UaStructTreeBuilder::new();
    // 02-001 cycle: LoopA -> LoopB -> LoopA
    tree.add_role_mapping("LoopA", "LoopB");
    tree.add_role_mapping("LoopB", "LoopA");
    // 02-004 illegal standard role remap: P -> Span
    tree.add_role_mapping("P", "Span");

    let root = tree.root();
    // 02-002 unmapped custom role
    let _custom = tree.add_elem(
        root,
        UaStructRole::Custom("MysteryBlock".to_string()),
        UaNodeAttributes::default(),
    );
    // 15-001 empty TR + 15-003 TH without Scope + 09-001 TD directly under Document
    let tbl = tree.add_elem(root, UaStructRole::Table, UaNodeAttributes::default());
    let _empty_tr = tree.add_elem(tbl, UaStructRole::TR, UaNodeAttributes::default());
    let tr2 = tree.add_elem(tbl, UaStructRole::TR, UaNodeAttributes::default());
    let _th_no_scope = tree.add_elem(tr2, UaStructRole::TH, UaNodeAttributes::default());
    let _orphan_td = tree.add_elem(root, UaStructRole::TD, UaNodeAttributes::default());

    let report =
        PdfUaAuditor::strict().audit_builder(&tree, &[b""], &PdfUaCatalogContext::default());
    assert!(!report.compliant);
    for code in ["02-001", "02-002", "02-004", "09-001", "15-001", "15-003"] {
        assert!(
            report.has_code(code),
            "Expected Matterhorn code {code}, got {:?}",
            report.failure_codes()
        );
    }
}

#[test]
fn test_16_linearize_bit_packed_hint_tables_roundtrip() {
    let page_entries = vec![
        PageOffsetHintEntry {
            object_count: 5,
            page_length: 1200,
            content_offset: 180,
            content_length: 620,
            shared_object_ids: Vec::new(),
            shared_numerators: Vec::new(),
        },
        PageOffsetHintEntry {
            object_count: 3,
            page_length: 940,
            content_offset: 140,
            content_length: 480,
            shared_object_ids: vec![0, 2],
            shared_numerators: vec![1, 3],
        },
        PageOffsetHintEntry {
            object_count: 7,
            page_length: 2150,
            content_offset: 210,
            content_length: 1500,
            shared_object_ids: vec![1],
            shared_numerators: vec![2],
        },
    ];
    let p_tbl = PageOffsetHintTable::from_entries(450, page_entries);
    let p_bytes = p_tbl.encode();
    let (p_decoded, consumed) =
        PageOffsetHintTable::decode(&p_bytes, 3).expect("PageOffsetHintTable must decode");
    assert_eq!(consumed, p_bytes.len());
    assert_eq!(p_decoded, p_tbl);

    let shared_entries = vec![
        SharedObjectHintEntry {
            group_length: 312,
            md5_signature: Some([0xAB; 16]),
            object_count: 1,
        },
        SharedObjectHintEntry {
            group_length: 845,
            md5_signature: None,
            object_count: 3,
        },
        SharedObjectHintEntry {
            group_length: 512,
            md5_signature: Some([0x55; 16]),
            object_count: 2,
        },
    ];
    let s_tbl = SharedObjectHintTable::from_entries(12, 5400, 1, shared_entries);
    let s_bytes = s_tbl.encode();
    let (s_decoded, s_consumed) =
        SharedObjectHintTable::decode(&s_bytes).expect("SharedObjectHintTable must decode");
    assert_eq!(s_consumed, s_bytes.len());
    assert_eq!(s_decoded, s_tbl);
}

#[test]
fn test_17_linearize_pdf_reorganization_part1_to_part11_verification() {
    let raw_pdf = make_sample_multipage_pdf(3);
    let opts = LinearizeOptions::default();
    let lin = linearize_pdf_bytes(&raw_pdf, &opts).expect("Linearization should succeed");

    assert_eq!(lin.params.version, 1);
    assert_eq!(lin.params.page_count, 3);
    assert_eq!(lin.params.file_length, lin.pdf_bytes.len());
    assert!(lin.first_page_xref_offset < lin.params.primary_hint_offset);
    assert!(lin.params.primary_hint_offset < lin.params.end_of_first_page_offset);
    assert!(lin.params.end_of_first_page_offset < lin.main_xref_offset);

    let ver = verify_linearized_pdf(&lin.pdf_bytes);
    assert!(
        ver.valid,
        "Linearized PDF failed verification: {:?}",
        ver.errors
    );
    assert!(ver.first_page_streaming_ready);
    assert_eq!(
        ver.decoded_page_offset_hints
            .as_ref()
            .map(|t| t.entries.len()),
        Some(3)
    );
    assert!(ver.decoded_shared_object_hints.is_some());

    // Confirm standard PdfDocument::parse reads all 3 pages cleanly
    let parsed = PdfDocument::parse(&lin.pdf_bytes, &PdfResourceProfile::standard())
        .expect("Linearized PDF must parse cleanly");
    assert_eq!(parsed.total_page_count(), 3);
}

#[test]
fn test_18_linearize_streaming_first_page_byte_offset_bound_e() {
    let raw_pdf = make_sample_multipage_pdf(4);
    let lin = linearize_pdf_bytes(
        &raw_pdf,
        &LinearizeOptions {
            compress_hint_stream: false,
            ..Default::default()
        },
    )
    .expect("Uncompressed hint-stream linearization must succeed");

    let ver = verify_linearized_pdf(&lin.pdf_bytes);
    assert!(ver.valid, "Verification errors: {:?}", ver.errors);
    let params = ver.params.as_ref().expect("params must be parsed");
    let actual_p1 = ver
        .actual_first_page_offset
        .expect("Page 1 offset must be found");
    assert!(actual_p1 < params.end_of_first_page_offset);
    assert!(params.end_of_first_page_offset < params.file_length);

    // Tampering with file length (appending trailing bytes) must invalidate /L check!
    let mut tampered = lin.pdf_bytes.clone();
    tampered.extend_from_slice(b"\n%extra\n");
    let bad_ver = verify_linearized_pdf(&tampered);
    assert!(!bad_ver.valid);
    assert!(bad_ver.errors.iter().any(|e| e.contains("/L")));
}

#[test]
fn test_19_print_pro_engine_pdfx4_full_pipeline_spots_marks_linearized() {
    let mut cfg = PrintProductionConfig::pdfx4_default();
    cfg.title = "Wave 20 Commercial Print Brochure".to_string();
    cfg.spot_colors.push(SpotColorSpec::pantone_485_c());
    cfg.devicen_spaces.push(DeviceNSpec::cmyk_plus_spot(
        "CS_DN_Gold",
        SpotColorSpec::metallic_gold_871_c(),
    ));
    cfg.linearize = true;

    let pages = vec![
        PrintPageInput::from_trim(
            595.28,
            841.89,
            DEFAULT_BLEED_PT,
            32.0,
            b"q /CS_Spot_0 cs 1 scn 80 600 200 120 re f Q\n".to_vec(),
        ),
        PrintPageInput::from_trim(
            595.28,
            841.89,
            DEFAULT_BLEED_PT,
            32.0,
            b"q /GS_BlackTextOP gs 0 0 0 1 k BT /F1 14 Tf 80 700 Td (Page 2 Press Copy) Tj ET Q\n"
                .to_vec(),
        ),
    ];

    let engine = PdfPrintProEngine::new(cfg);
    let (pdf, report) = engine
        .build_pdf(&pages, None)
        .expect("PDF/X-4 pipeline must succeed");

    assert!(
        report.is_compliant(),
        "PDF/X-4 report had errors: {:?}",
        report.issues
    );
    assert_eq!(report.standard, PdfPrintStandard::PdfX4);
    assert_eq!(report.pdf_version, "1.6");
    assert_eq!(report.page_count, 2);
    assert_eq!(report.compiled_spot_colors.len(), 1);
    assert_eq!(report.compiled_devicen_spaces.len(), 1);
    assert!(report.output_intent.is_some());
    assert_eq!(report.printer_marks_summaries.len(), 2);
    assert!(
        report
            .linearization_report
            .as_ref()
            .is_some_and(|l| l.valid)
    );

    let pdf_str = String::from_utf8_lossy(&pdf);
    assert!(pdf_str.starts_with("%PDF-1.6"));
    assert!(pdf_str.contains("/Linearized 1"));
    assert!(pdf_str.contains("/GTS_PDFX"));
    assert!(pdf_str.contains("/Separation /All"));

    // Preflight standalone check on emitted bytes
    let preflight = engine
        .preflight_pdf(&pdf)
        .expect("Preflight on emitted PDF/X-4 must succeed");
    assert!(
        preflight.is_compliant(),
        "Preflight errors: {:?}",
        preflight.issues
    );
}

#[test]
fn test_20_print_pro_engine_dual_pdfa2b_pdfua1_and_preflight() {
    let mut cfg = PrintProductionConfig::pdfa2b_pdfua1_default();
    cfg.title = "Korea Accessibility Report".to_string();
    cfg.language = "ko-KR".to_string();
    // Also attach printer marks wrapped in PDF/UA Artifact to verify coexistence!
    cfg.printer_marks = Some(PrinterMarksConfig {
        wrap_as_pdfua_artifact: true,
        ..Default::default()
    });

    let mut tree = UaStructTreeBuilder::new();
    let root = tree.root();
    let h1 = tree.add_elem(
        root,
        UaStructRole::H1,
        UaNodeAttributes {
            title: Some("Overview".to_string()),
            ..Default::default()
        },
    );
    let m0 = tree.alloc_mcid(h1, 0);
    let p = tree.add_elem(root, UaStructRole::P, UaNodeAttributes::default());
    let m1 = tree.alloc_mcid(p, 0);

    let page0_stream = format!(
        "/H1 << /MCID {m0} >> BDC BT /F1 18 Tf 72 740 Td (Overview) Tj ET EMC\n\
         /P << /MCID {m1} >> BDC BT /F1 11 Tf 72 710 Td (Accessible body paragraph) Tj ET EMC\n"
    );
    let pages = vec![PrintPageInput::from_trim(
        595.28,
        841.89,
        DEFAULT_BLEED_PT,
        32.0,
        page0_stream.into_bytes(),
    )];

    let engine = PdfPrintProEngine::new(cfg);
    let (pdf, report) = engine
        .build_pdf(&pages, Some(&tree))
        .expect("PDF/A-2b + PDF/UA-1 pipeline must succeed");

    assert!(
        report.is_compliant(),
        "Dual PDF/A-2b + PDF/UA-1 report errors: {:?}",
        report.issues
    );
    assert!(report.pdfua_report.as_ref().is_some_and(|r| r.compliant));
    assert!(
        report
            .linearization_report
            .as_ref()
            .is_some_and(|l| l.valid && l.first_page_streaming_ready)
    );

    // Run standalone preflight on the serialized, linearized PDF byte stream
    let preflight = engine
        .preflight_pdf(&pdf)
        .expect("Preflight must parse and audit serialized PDF");
    assert!(
        preflight.is_compliant(),
        "Serialized PDF preflight failed: {:?}",
        preflight.issues
    );
    assert!(preflight.pdfua_report.as_ref().is_some_and(|r| r.compliant));
}
