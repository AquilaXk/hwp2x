use super::*;
use crate::model::{
    CharShape, CheckState, CommonObjAttr, ContainerShape, Document, DocumentLossless,
    DrawingGeometry, EquationObject, FieldControl, FieldKind, FootnoteObject, FormControlKind,
    FormObject, HeadingKind, InlineControl, ParaShape, Paragraph, ParagraphExt, PictureObject,
    RichInlineControl, RichShapeObject, Run, ScrollBarOrientation, Table, TextWrapMode,
};
use crate::pdf_import::crypto::md5;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::pdf_import::{PdfImportOptions, PdfResourceProfile, import_pdf_bytes};
use crate::renderer::layout::{RenderProfile, layout_document_to_paint_document};
use crate::renderer::pdf::{PdfRenderOptions, render_paint_document_to_pdf};
use crate::units::{ColorRef, HwpUnit};
use std::collections::BTreeMap;

/// Build a rich document exercising headings (H1–H3), lists, merged-cell tables, figures with Alt,
/// equations, footnotes, hyperlinks, and headers/footers.
fn build_rich_accessibility_doc() -> Document {
    let mut doc = Document::sample_demo();
    doc.summary.title = "Accessible Standard Report & Spec".to_string();
    doc.summary.author = "Clean-Room Team".to_string();
    doc.summary.subject = "PDF/A-1b & PDF/UA-1 Conformance Test".to_string();
    doc.summary.keywords = "PDFA, PDFUA, Accessibility".to_string();

    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        ..ParaShape::default()
    });
    let h2_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });
    let bullet_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Bullet,
        heading_level: 0,
        ..ParaShape::default()
    });
    let num_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Number,
        heading_level: 0,
        ..ParaShape::default()
    });
    let bold_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(16.0),
        bold: true,
        ..CharShape::default()
    });

    let sec = &mut doc.sections[0];
    sec.paragraphs.insert(
        0,
        Paragraph::styled_text(h1_ps, bold_cs, "Chapter 1 Overview"),
    );
    sec.paragraphs.insert(
        1,
        Paragraph::styled_text(h2_ps, 0, "1.1 Accessibility Structure"),
    );
    sec.paragraphs
        .push(Paragraph::styled_text(bullet_ps, 0, "First bullet item"));
    sec.paragraphs
        .push(Paragraph::styled_text(bullet_ps, 0, "Second bullet item"));
    sec.paragraphs
        .push(Paragraph::styled_text(num_ps, 0, "First numbered item"));

    // Picture with Alt text
    sec.paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Picture(PictureObject {
                bin_item_id: 1,
                width: HwpUnit::from_mm(40.0),
                height: HwpUnit::from_mm(25.0),
                treat_as_char: true,
                wrap_mode: TextWrapMode::TopAndBottom,
                alt_text: "Architecture Diagram of Clean-Room Engine".to_string(),
            }),
        )],
        ..Paragraph::default()
    });

    // Hyperlink + Footnote paragraph
    let mut link_fn_para = Paragraph::default();
    link_fn_para.runs.push(Run::text(0, "Refer to "));
    link_fn_para.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "iso-link".to_string(),
            command: "https://www.iso.org/standard/64599.html".to_string(),
            instruction: String::new(),
            text: "ISO 14289-1 Standard".to_string(),
        }),
    ));
    link_fn_para.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text(
                "PDF/UA-1 defines universal accessibility.",
            )],
        })),
    ));
    sec.paragraphs.push(link_fn_para);

    // Table with RowSpan & ColSpan merged cells
    let content_w = sec.page_def.content_width();
    let mut span_tbl = Table::new_grid(42, 2, 3, content_w);
    if let Some(c) = span_tbl.cell_mut(0, 0) {
        c.is_header = true;
        c.col_span = 2;
        c.paragraphs = vec![Paragraph::from_text("Merged Header")];
    }
    if let Some(c) = span_tbl.cell_mut(0, 2) {
        c.is_header = true;
        c.row_span = 2;
        c.paragraphs = vec![Paragraph::from_text("Tall Cell")];
    }
    if let Some(c) = span_tbl.cell_mut(1, 0) {
        c.is_header = false;
        c.paragraphs = vec![Paragraph::from_text("Data A")];
    }
    if let Some(c) = span_tbl.cell_mut(1, 1) {
        c.is_header = false;
        c.paragraphs = vec![Paragraph::from_text("Data B")];
    }
    // Remove covered cells for clean spanning table structure
    span_tbl.rows[0].cells.remove(1);
    span_tbl.rows[1].cells.remove(2);
    sec.paragraphs.push(Paragraph::with_table(span_tbl));

    // Equation
    sec.paragraphs
        .push(Paragraph::with_equation(EquationObject::new("E = mc^2")));

    doc
}

/// Build an N-page simple PDF containing identifiable ASCII text on every page (`Page 1`, `Page 2`, ...).
fn build_multipage_ascii_pdf(page_count: usize) -> Vec<u8> {
    let mut writer = PdfObjectWriter::with_capacity(8 + page_count * 2);
    let cat_id = writer.reserve();
    let pages_id = writer.reserve();
    let font_id = writer.alloc(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    let mut page_ids = Vec::with_capacity(page_count);
    for p in 1..=page_count {
        let stream = format!(
            "0.200 0.400 0.800 rg\nBT /F1 18 Tf 72 720 Td (Hello Page {p} SecretText) Tj ET\n0.900 0.100 0.100 RG 1 w 72 680 200 20 re S\n"
        );
        let hdr = format!("<< /Length {} >>", stream.len());
        let cid = writer.alloc(build_stream_object(&hdr, stream.as_bytes()));
        let pg = format!(
            "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 595.28 841.89] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {cid} 0 R >>"
        );
        page_ids.push(writer.alloc(pg.into_bytes()));
    }
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    writer.set(
        pages_id,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        )
        .into_bytes(),
    );
    writer.set(
        cat_id,
        format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes(),
    );
    let info_id = writer.alloc(b"<< /Title (Encryption Test Doc) /Author (hwp2x) >>".to_vec());
    let mut extra = BTreeMap::new();
    extra.insert("Info".to_string(), format!("{info_id} 0 R"));
    writer.finish("1.4", cat_id, None, &extra, true)
}

/// Build all 7 classic Hancom FormObject controls.
fn build_all_7_form_objects() -> Vec<FormObject> {
    vec![
        FormObject {
            kind: FormControlKind::Button,
            name: "submit_btn".to_string(),
            caption: "Submit Form".to_string(),
            back_color: ColorRef::rgb(220, 230, 245),
            ..FormObject::default()
        },
        FormObject {
            kind: FormControlKind::CheckBox,
            name: "agree_chk".to_string(),
            caption: "I Agree".to_string(),
            check_state: CheckState::Checked,
            ..FormObject::default()
        },
        FormObject {
            kind: FormControlKind::RadioButton,
            name: "tier_radio".to_string(),
            caption: "Enterprise".to_string(),
            value: "Enterprise".to_string(),
            check_state: CheckState::Checked,
            ..FormObject::default()
        },
        FormObject {
            kind: FormControlKind::ComboBox,
            name: "country_combo".to_string(),
            items: vec!["KR".to_string(), "US".to_string(), "JP".to_string()],
            selected_indices: vec![0],
            ..FormObject::default()
        },
        FormObject {
            kind: FormControlKind::ListBox,
            name: "features_list".to_string(),
            items: vec![
                "PDFA".to_string(),
                "PDFUA".to_string(),
                "AcroForm".to_string(),
                "CMYK".to_string(),
            ],
            selected_indices: vec![0, 2],
            ..FormObject::default()
        },
        FormObject {
            kind: FormControlKind::Edit,
            name: "notes_edit".to_string(),
            text: "Line 1\nLine 2".to_string(),
            multiline: true,
            ..FormObject::default()
        },
        FormObject {
            kind: FormControlKind::ScrollBar,
            name: "zoom_scroll".to_string(),
            scroll_orientation: ScrollBarOrientation::Horizontal,
            scroll_min: 0,
            scroll_max: 200,
            scroll_value: 100,
            scroll_page_step: 25,
            ..FormObject::default()
        },
    ]
}

// ============================================================================
// 1. PDF/A-1b & PDF/UA-1 Tagged Accessibility Tests
// ============================================================================

#[test]
fn test_xmp_packet_pdfa1b_pdfua1_fields_and_escaping() {
    let meta = XmpMetadata {
        title: "Report <A & B>".to_string(),
        creator: "Alice \"A\"".to_string(),
        description: "Accessibility & Archival".to_string(),
        keywords: "PDF/A, PDF/UA".to_string(),
        ..XmpMetadata::default()
    };
    let bytes = build_xmp_packet(&meta);
    let xml = String::from_utf8(bytes).expect("valid UTF-8 XMP");

    assert!(xml.starts_with("<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>"));
    assert!(xml.ends_with("<?xpacket end=\"w\"?>"));
    assert!(xml.contains("Report &lt;A &amp; B&gt;"));
    assert!(xml.contains("Alice &quot;A&quot;"));
    assert!(xml.contains("<pdf:Producer>hwp2x</pdf:Producer>"));
    assert!(xml.contains("<pdfaid:part>1</pdfaid:part>"));
    assert!(xml.contains("<pdfaid:conformance>B</pdfaid:conformance>"));
    assert!(xml.contains("<pdfuaid:part>1</pdfuaid:part>"));
    assert!(xml.contains("pdfaExtension:schemas"));
    assert!(xml.contains("xmpMM:DocumentID>uuid:"));
}

#[test]
fn test_srgb_icc_v2_profile_binary_validity() {
    let icc = build_srgb_icc_v2_profile();
    assert!(icc.len() >= 128 + 4 + 9 * 12);
    assert_eq!(icc.len() % 4, 0, "ICC profile must be 4-byte aligned");

    let declared_size = u32::from_be_bytes(icc[0..4].try_into().unwrap()) as usize;
    assert_eq!(declared_size, icc.len());
    assert_eq!(&icc[8..12], &[0x02, 0x10, 0x00, 0x00], "ICC v2.1.0");
    assert_eq!(&icc[12..16], b"mntr");
    assert_eq!(&icc[16..20], b"RGB ");
    assert_eq!(&icc[20..24], b"XYZ ");
    assert_eq!(&icc[36..40], b"acsp");

    // Verify all 9 required tags exist and lie within bounds
    let tag_count = u32::from_be_bytes(icc[128..132].try_into().unwrap());
    assert_eq!(tag_count, 9);
    let mut sigs = Vec::new();
    for i in 0..9 {
        let base = 132 + i * 12;
        let sig = &icc[base..base + 4];
        let off = u32::from_be_bytes(icc[base + 4..base + 8].try_into().unwrap()) as usize;
        let sz = u32::from_be_bytes(icc[base + 8..base + 12].try_into().unwrap()) as usize;
        assert!(off + sz <= icc.len(), "tag out of bounds");
        sigs.push(std::str::from_utf8(sig).unwrap().to_string());
    }
    for req in [
        "desc", "cprt", "wtpt", "rXYZ", "gXYZ", "bXYZ", "rTRC", "gTRC", "bTRC",
    ] {
        assert!(sigs.contains(&req.to_string()), "missing ICC tag {req}");
    }

    // Verify MD5 Profile ID in header bytes 84..100
    let mut zeroed = icc.clone();
    zeroed[84..100].fill(0);
    assert_eq!(&icc[84..100], &md5(&zeroed));
}

#[test]
fn test_export_tagged_pdf_full_structure_tree_output_intent_and_mcids() {
    let doc = build_rich_accessibility_doc();
    let opts = TaggedPdfOptions::default();
    let pdf = export_tagged_pdf(&doc, &opts).expect("export tagged PDF");
    let text = String::from_utf8_lossy(&pdf);

    assert!(pdf.starts_with(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n"));
    // XMP Metadata packet (uncompressed)
    assert!(text.contains("/Type /Metadata /Subtype /XML"));
    assert!(text.contains("<pdfaid:part>1</pdfaid:part>"));
    assert!(text.contains("<pdfaid:conformance>B</pdfaid:conformance>"));
    assert!(text.contains("<pdfuaid:part>1</pdfuaid:part>"));
    assert!(text.contains("<pdf:Producer>hwp2x</pdf:Producer>"));
    // sRGB ICC /OutputIntents
    assert!(text.contains("/OutputIntents"));
    assert!(text.contains("/S /GTS_PDFA1"));
    assert!(text.contains("sRGB IEC61966-2.1"));
    // Catalog PDF/UA-1 requirements
    assert!(text.contains("/MarkInfo << /Marked true >>"));
    assert!(text.contains("/ViewerPreferences << /DisplayDocTitle true >>"));
    assert!(text.contains("/Lang (ko-KR)"));
    assert!(text.contains("/Tabs /S"));
    // Logical Structure Tree objects
    assert!(text.contains("/Type /StructTreeRoot"));
    assert!(text.contains("/ParentTree "));
    assert!(text.contains("/RoleMap "));
    assert!(text.contains("/S /Document"));
    assert!(text.contains("/S /H1"));
    assert!(text.contains("/S /H2"));
    assert!(text.contains("/S /P"));
    assert!(text.contains("/S /Table"));
    assert!(text.contains("/S /TR"));
    assert!(text.contains("/S /TH"));
    assert!(text.contains("/S /TD"));
    assert!(text.contains("/ColSpan 2"));
    assert!(text.contains("/RowSpan 2"));
    assert!(text.contains("/Scope /Column"));
    assert!(text.contains("/S /Figure"));
    assert!(text.contains("/Alt (Architecture Diagram of Clean-Room Engine)"));
    assert!(text.contains("/S /L "));
    assert!(text.contains("/S /LI "));
    assert!(text.contains("/S /Lbl "));
    assert!(text.contains("/S /LBody "));
    assert!(text.contains("/S /Note "));
    assert!(text.contains("/S /Link "));
    assert!(text.contains("/S /Formula "));
    // Marked Content operators + Pagination Artifacts
    assert!(text.contains("<< /MCID 0 >> BDC"));
    assert!(text.contains("EMC\n"));
    assert!(text.contains("/Artifact << /Type /Pagination /Subtype /Header >> BDC"));
    assert!(text.contains("/Artifact << /Type /Pagination /Subtype /Footer >> BDC"));

    // Verify clean parseability by our own PDF parser
    let parsed =
        PdfDocument::parse(&pdf, &PdfResourceProfile::standard()).expect("parse tagged PDF");
    assert!(parsed.total_page_count() >= 1);
    let root_ref = parsed.trailer.get("Root").expect("trailer /Root");
    let catalog = parsed
        .resolve(root_ref)
        .and_then(PdfObj::as_dict)
        .expect("catalog dict");
    assert!(catalog.contains_key("StructTreeRoot"));
    assert!(catalog.contains_key("OutputIntents"));
    assert!(catalog.contains_key("Metadata"));
    assert!(catalog.contains_key("MarkInfo"));
}

// ============================================================================
// 2. Interactive PDF AcroForm Exporter Tests (All 7 FormObject Kinds)
// ============================================================================

#[test]
fn test_acroform_all_7_form_objects_and_lossless_export() {
    let forms = build_all_7_form_objects();
    assert_eq!(forms.len(), 7);

    // Check individual spec mappings for every single FormControlKind
    let specs: Vec<AcroFormFieldSpec> = forms
        .iter()
        .enumerate()
        .map(|(i, f)| {
            build_acroform_field_spec(
                f,
                [
                    50.0,
                    700.0 - (i as f64) * 60.0,
                    220.0,
                    730.0 - (i as f64) * 60.0,
                ],
                0,
                &format!("f_{i}"),
                10.0,
            )
        })
        .collect();

    // Button -> /FT /Btn with FF_PUSHBUTTON
    assert_eq!(specs[0].field_type, AcroFieldType::Btn);
    assert_ne!(specs[0].flags & FF_PUSHBUTTON, 0);
    assert!(specs[0].value_pdf.is_none());

    // CheckBox -> /FT /Btn with /Yes & /Off state appearance streams
    assert_eq!(specs[1].field_type, AcroFieldType::Btn);
    assert_eq!(specs[1].value_pdf.as_deref(), Some("/Yes"));
    assert_eq!(specs[1].appearance_state.as_deref(), Some("Yes"));
    match &specs[1].normal_appearance {
        AppearanceNormal::States(map) => {
            assert!(map.contains_key("Yes"));
            assert!(map.contains_key("Off"));
        }
        _ => panic!("CheckBox must produce state map appearance"),
    }

    // RadioButton -> /FT /Btn with FF_RADIO | FF_NO_TOGGLE_TO_OFF and /Enterprise & /Off states
    assert_eq!(specs[2].field_type, AcroFieldType::Btn);
    assert_ne!(specs[2].flags & FF_RADIO, 0);
    assert_ne!(specs[2].flags & FF_NO_TOGGLE_TO_OFF, 0);
    assert_eq!(specs[2].value_pdf.as_deref(), Some("/Enterprise"));
    match &specs[2].normal_appearance {
        AppearanceNormal::States(map) => {
            assert!(map.contains_key("Enterprise"));
            assert!(map.contains_key("Off"));
        }
        _ => panic!("RadioButton must produce state map appearance"),
    }

    // ComboBox -> /FT /Ch with FF_COMBO & /Opt
    assert_eq!(specs[3].field_type, AcroFieldType::Ch);
    assert_ne!(specs[3].flags & FF_COMBO, 0);
    assert_eq!(specs[3].options, vec!["KR", "US", "JP"]);
    assert_eq!(specs[3].value_pdf.as_deref(), Some("(KR)"));

    // ListBox -> /FT /Ch with FF_MULTI_SELECT & /Opt & /I
    assert_eq!(specs[4].field_type, AcroFieldType::Ch);
    assert_ne!(specs[4].flags & FF_MULTI_SELECT, 0);
    assert_eq!(specs[4].selected_indices, vec![0, 2]);
    assert_eq!(specs[4].value_pdf.as_deref(), Some("[(PDFA) (AcroForm)]"));

    // Edit -> /FT /Tx with FF_MULTILINE
    assert_eq!(specs[5].field_type, AcroFieldType::Tx);
    assert_ne!(specs[5].flags & FF_MULTILINE, 0);

    // ScrollBar -> /FT /Tx with value 100 and scrollbar vector appearance
    assert_eq!(specs[6].field_type, AcroFieldType::Tx);
    assert_eq!(specs[6].value_pdf.as_deref(), Some("(100)"));
    assert!(
        specs[6]
            .tooltip
            .as_deref()
            .unwrap_or("")
            .contains("ScrollBar Horizontal [0..=200]")
    );

    // Also test Password + ReadOnly Edit flags
    let pw_edit = FormObject {
        kind: FormControlKind::Edit,
        name: "secret_pin".to_string(),
        text: "1234".to_string(),
        password: true,
        read_only: true,
        ..FormObject::default()
    };
    let pw_spec = build_acroform_field_spec(&pw_edit, [50.0, 100.0, 200.0, 122.0], 0, "pw", 10.0);
    assert_ne!(pw_spec.flags & FF_PASSWORD, 0);
    assert_ne!(pw_spec.flags & FF_READ_ONLY, 0);
    match &pw_spec.normal_appearance {
        AppearanceNormal::Single(ap) => assert!(ap.contains("(****)")),
        _ => panic!("Edit must produce single appearance stream"),
    }

    // Embed all 7 FormObjects into a DocumentLossless (including inside a ContainerShape)
    let mut lossless = DocumentLossless::from_document(Document::sample_demo());
    let mut ext = ParagraphExt::default();
    for f in &forms[..5] {
        ext.rich_controls
            .push(RichInlineControl::Shape(Box::new(RichShapeObject {
                common: CommonObjAttr {
                    width: HwpUnit::from_mm(45.0),
                    height: HwpUnit::from_mm(10.0),
                    ..CommonObjAttr::default()
                },
                geometry: DrawingGeometry::Form(f.clone()),
                ..RichShapeObject::default()
            })));
    }
    // Put remaining 2 controls inside a nested ContainerShape
    let container_children: Vec<RichShapeObject> = forms[5..]
        .iter()
        .map(|f| RichShapeObject {
            common: CommonObjAttr {
                width: HwpUnit::from_mm(50.0),
                height: HwpUnit::from_mm(12.0),
                ..CommonObjAttr::default()
            },
            geometry: DrawingGeometry::Form(f.clone()),
            ..RichShapeObject::default()
        })
        .collect();
    ext.rich_controls
        .push(RichInlineControl::Shape(Box::new(RichShapeObject {
            geometry: DrawingGeometry::Container(ContainerShape {
                children: container_children,
            }),
            ..RichShapeObject::default()
        })));
    lossless.paragraph_exts.insert((0, 0), ext);

    let pdf = export_lossless_acroform_pdf(&lossless, &AcroFormOptions::default())
        .expect("export lossless AcroForm PDF");
    let text = String::from_utf8_lossy(&pdf);

    assert!(text.contains("/AcroForm "));
    assert!(text.contains("/Subtype /Widget"));
    assert!(text.contains("/FT /Btn"));
    assert!(text.contains("/FT /Ch"));
    assert!(text.contains("/FT /Tx"));
    assert!(text.contains("/Opt [(KR) (US) (JP)]"));
    assert!(text.contains("/MK <<"));
    assert!(text.contains("/AP << /N "));
    assert!(text.contains("/I [0 2]"));

    // Verify clean parseability & field count (7 FormObjects + 2 ClickHere fields in sample_demo = 9)
    let parsed =
        PdfDocument::parse(&pdf, &PdfResourceProfile::standard()).expect("parse AcroForm PDF");
    let root_ref = parsed.trailer.get("Root").unwrap();
    let catalog = parsed.resolve(root_ref).and_then(PdfObj::as_dict).unwrap();
    let acro = parsed
        .resolve(catalog.get("AcroForm").unwrap())
        .and_then(PdfObj::as_dict)
        .unwrap();
    let fields = parsed
        .resolve(acro.get("Fields").unwrap())
        .and_then(PdfObj::as_array)
        .unwrap();
    assert_eq!(fields.len(), 9, "7 FormObjects + 2 ClickHere fields");
}

// ============================================================================
// 3. PDF Standard Security R4 (AES-128) & R6 (AES-256) Round-Trip Tests
// ============================================================================

#[test]
fn test_pdf_permissions_bitflag_round_trip() {
    assert_eq!(PdfPermissions::allow_all().to_p_flags(), -4);
    assert_eq!(PdfPermissions::read_only().to_p_flags(), -3904);
    assert_eq!(
        PdfPermissions::from_p_flags(PdfPermissions::allow_all().to_p_flags()),
        PdfPermissions::allow_all()
    );
    assert_eq!(
        PdfPermissions::from_p_flags(PdfPermissions::read_only().to_p_flags()),
        PdfPermissions::read_only()
    );

    let custom = PdfPermissions {
        print: true,
        print_high_res: false,
        copy: true,
        modify: false,
        annotate: true,
        fill_forms: true,
        accessibility: true,
        assemble: false,
    };
    let encoded = custom.to_p_flags();
    assert_eq!(encoded & 0x3, 0, "bits 1-2 must be 0");
    assert_eq!(PdfPermissions::from_p_flags(encoded), custom);
}

#[test]
fn test_pdf_r4_aes128_encrypt_round_trip_through_pdf_import() {
    let plain_pdf = build_multipage_ascii_pdf(2);
    let opts = PdfEncryptionOptions {
        revision: PdfEncryptionRevision::R4Aes128,
        user_password: "user-r4-pass".to_string(),
        owner_password: "owner-r4-secret".to_string(),
        permissions: PdfPermissions::print_and_accessibility_only(),
        encrypt_metadata: true,
    };

    let enc_pdf = encrypt_pdf_bytes(&plain_pdf, &opts).expect("encrypt R4 PDF");
    let raw_str = String::from_utf8_lossy(&enc_pdf);
    assert!(raw_str.contains("/V 4 /R 4 /Length 128"));
    assert!(raw_str.contains("/CFM /AESV2"));
    assert!(
        !raw_str.contains("SecretText"),
        "Plaintext content stream must be encrypted in R4 PDF"
    );

    // 1. Decrypt with user password via our own crate::pdf_import!
    let res_user = import_pdf_bytes(
        &enc_pdf,
        &PdfImportOptions {
            password: Some("user-r4-pass".to_string()),
            ..PdfImportOptions::default()
        },
    )
    .expect("R4 decrypt with user password");
    assert_eq!(res_user.stats.page_count, 2);
    let combined_text: String = res_user.document.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        combined_text.contains("Hello Page 1 SecretText"),
        "Expected decrypted page 1 text, got: {combined_text}"
    );
    assert!(combined_text.contains("Hello Page 2 SecretText"));

    // 2. Decrypt with owner password
    let res_owner = import_pdf_bytes(
        &enc_pdf,
        &PdfImportOptions {
            password: Some("owner-r4-secret".to_string()),
            ..PdfImportOptions::default()
        },
    )
    .expect("R4 decrypt with owner password");
    assert_eq!(res_owner.stats.page_count, 2);

    // 3. Reject wrong password
    let err_wrong = import_pdf_bytes(
        &enc_pdf,
        &PdfImportOptions {
            password: Some("totally-wrong".to_string()),
            ..PdfImportOptions::default()
        },
    )
    .expect_err("wrong password must fail");
    assert!(err_wrong.to_string().contains("WrongPassword"));

    // 4. Reject missing password
    let err_none = import_pdf_bytes(&enc_pdf, &PdfImportOptions::default())
        .expect_err("missing password must fail");
    assert!(err_none.to_string().contains("PasswordRequired"));
}

#[test]
fn test_pdf_r6_aes256_encrypt_round_trip_through_pdf_import() {
    let plain_pdf = build_multipage_ascii_pdf(2);
    let opts = PdfEncryptionOptions {
        revision: PdfEncryptionRevision::R6Aes256,
        user_password: "한글-R6-User!".to_string(),
        owner_password: "Owner-R6-Master#2026".to_string(),
        permissions: PdfPermissions::read_only(),
        encrypt_metadata: false,
    };

    let enc_pdf = encrypt_pdf_bytes(&plain_pdf, &opts).expect("encrypt R6 PDF");
    let raw_str = String::from_utf8_lossy(&enc_pdf);
    assert!(raw_str.contains("/V 5 /R 6 /Length 256"));
    assert!(raw_str.contains("/CFM /AESV3"));
    assert!(raw_str.contains("/OE <"));
    assert!(raw_str.contains("/UE <"));
    assert!(raw_str.contains("/Perms <"));
    assert!(raw_str.contains("/EncryptMetadata false"));
    assert!(
        !raw_str.contains("SecretText"),
        "Plaintext content stream must be encrypted in R6 PDF"
    );

    // 1. Decrypt with Unicode UTF-8 user password via crate::pdf_import!
    let res_user = import_pdf_bytes(
        &enc_pdf,
        &PdfImportOptions {
            password: Some("한글-R6-User!".to_string()),
            ..PdfImportOptions::default()
        },
    )
    .expect("R6 decrypt with user password");
    assert_eq!(res_user.stats.page_count, 2);
    let extracted: String = res_user.document.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(extracted.contains("Hello Page 1 SecretText"));
    assert!(extracted.contains("Hello Page 2 SecretText"));

    // 2. Decrypt with owner password
    let res_owner = import_pdf_bytes(
        &enc_pdf,
        &PdfImportOptions {
            password: Some("Owner-R6-Master#2026".to_string()),
            ..PdfImportOptions::default()
        },
    )
    .expect("R6 decrypt with owner password");
    assert_eq!(res_owner.stats.page_count, 2);

    // 3. Reject wrong password
    let err_wrong = import_pdf_bytes(
        &enc_pdf,
        &PdfImportOptions {
            password: Some("wrong-r6".to_string()),
            ..PdfImportOptions::default()
        },
    )
    .expect_err("wrong R6 password must fail");
    assert!(err_wrong.to_string().contains("WrongPassword"));

    // 4. Reject missing password
    let err_none = import_pdf_bytes(&enc_pdf, &PdfImportOptions::default())
        .expect_err("missing R6 password must fail");
    assert!(err_none.to_string().contains("PasswordRequired"));
}

// ============================================================================
// 4. Saddle-Stitch Booklet, N-Up Imposition & Prepress Print Marks Tests
// ============================================================================

#[test]
fn test_saddle_stitch_booklet_ordering_4_8_12_and_padded() {
    // 4-page booklet: 1 sheet -> Front [4, 1], Back [2, 3]
    let b4 = compute_booklet_sheets(4, false);
    assert_eq!(b4.len(), 1);
    assert_eq!(b4[0].front, [Some(4), Some(1)]);
    assert_eq!(b4[0].back, [Some(2), Some(3)]);

    // 8-page booklet: 2 sheets -> [8,1]/[2,7], [6,3]/[4,5]
    let b8 = compute_booklet_sheets(8, false);
    assert_eq!(b8.len(), 2);
    assert_eq!(b8[0].front, [Some(8), Some(1)]);
    assert_eq!(b8[0].back, [Some(2), Some(7)]);
    assert_eq!(b8[1].front, [Some(6), Some(3)]);
    assert_eq!(b8[1].back, [Some(4), Some(5)]);

    // 12-page booklet: 3 sheets -> [12,1]/[2,11], [10,3]/[4,9], [8,5]/[6,7]
    let b12 = compute_booklet_sheets(12, false);
    assert_eq!(b12.len(), 3);
    assert_eq!(b12[0].front, [Some(12), Some(1)]);
    assert_eq!(b12[0].back, [Some(2), Some(11)]);
    assert_eq!(b12[1].front, [Some(10), Some(3)]);
    assert_eq!(b12[1].back, [Some(4), Some(9)]);
    assert_eq!(b12[2].front, [Some(8), Some(5)]);
    assert_eq!(b12[2].back, [Some(6), Some(7)]);

    // 5-page booklet pads to 8 (pages 6, 7, 8 are None blank slots)
    let b5 = compute_booklet_sheets(5, false);
    assert_eq!(b5.len(), 2);
    assert_eq!(b5[0].front, [None, Some(1)]);
    assert_eq!(b5[0].back, [Some(2), None]);
    assert_eq!(b5[1].front, [None, Some(3)]);
    assert_eq!(b5[1].back, [Some(4), Some(5)]);

    // RTL 4-page booklet: Front [1, 4], Back [3, 2]
    let b4_rtl = compute_booklet_sheets(4, true);
    assert_eq!(b4_rtl[0].front, [Some(1), Some(4)]);
    assert_eq!(b4_rtl[0].back, [Some(3), Some(2)]);
}

#[test]
fn test_impose_pdf_booklet_2up_4up_and_print_marks() {
    let src8 = build_multipage_ascii_pdf(8);

    // 1. Saddle-stitch booklet with full prepress marks + CMYK conversion
    let booklet_res = impose_pdf_bytes(
        &src8,
        &ImpositionOptions {
            mode: ImpositionMode::SaddleStitchBooklet { rtl_binding: false },
            sheet_width_pt: 841.89,
            sheet_height_pt: 595.28,
            print_marks: Some(PrintMarksOptions::default()),
            cmyk_profile: Some(CmykProfile::fogra39()),
            ..ImpositionOptions::default()
        },
    )
    .expect("impose 8-page booklet");

    assert_eq!(booklet_res.source_page_count, 8);
    assert_eq!(booklet_res.output_sheet_count, 4); // 2 physical duplex sheets = 4 PDF sides
    assert_eq!(booklet_res.padded_page_count, 8);
    assert_eq!(
        booklet_res.sheet_page_assignments,
        vec![
            vec![Some(8), Some(1)],
            vec![Some(2), Some(7)],
            vec![Some(6), Some(3)],
            vec![Some(4), Some(5)],
        ]
    );

    let pdf_str = String::from_utf8_lossy(&booklet_res.pdf_bytes);
    assert!(pdf_str.contains("/Subtype /Form"));
    assert!(pdf_str.contains("/SrcP8 Do"));
    assert!(pdf_str.contains("/SrcP1 Do"));
    assert!(pdf_str.contains("/BleedBox ["));
    assert!(pdf_str.contains("/TrimBox ["));
    assert!(pdf_str.contains("/CropBox ["));
    // Registration CMYK marks & color bar patches
    assert!(pdf_str.contains("1.000 1.000 1.000 1.000 K"));
    assert!(pdf_str.contains("1.000 0.000 0.000 0.000 k")); // Cyan bar patch
    assert!(pdf_str.contains("Booklet Sheet 1 Front [8 | 1]"));

    // Verify MediaBox > BleedBox > TrimBox strictly
    let b = booklet_res.page_boxes;
    assert!(b.media_box[2] > b.bleed_box[2]);
    assert!(b.bleed_box[2] > b.trim_box[2]);
    assert!(b.trim_box[0] > b.bleed_box[0]);
    assert!(b.bleed_box[0] > b.media_box[0]);

    // Parse back imposed PDF cleanly
    let parsed_booklet =
        PdfDocument::parse(&booklet_res.pdf_bytes, &PdfResourceProfile::standard())
            .expect("parse imposed booklet PDF");
    assert_eq!(parsed_booklet.total_page_count(), 4);

    // 2. 2-Up imposition of 8 pages -> 4 sheets
    let nup2 = impose_pdf_bytes(
        &src8,
        &ImpositionOptions {
            mode: ImpositionMode::NUp(NUpLayout::TwoUp),
            ..ImpositionOptions::default()
        },
    )
    .expect("2-up imposition");
    assert_eq!(nup2.output_sheet_count, 4);

    // 3. 4-Up imposition of 8 pages -> 2 sheets
    let nup4 = impose_pdf_bytes(
        &src8,
        &ImpositionOptions {
            mode: ImpositionMode::NUp(NUpLayout::FourUp),
            gutter_pt: 8.0,
            outer_margin_pt: 12.0,
            draw_cell_borders: true,
            ..ImpositionOptions::default()
        },
    )
    .expect("4-up imposition");
    assert_eq!(nup4.output_sheet_count, 2);
    assert_eq!(
        nup4.sheet_page_assignments[0],
        vec![Some(1), Some(2), Some(3), Some(4)]
    );
    assert_eq!(
        nup4.sheet_page_assignments[1],
        vec![Some(5), Some(6), Some(7), Some(8)]
    );

    // 4. 6-Up & 9-Up grid counts
    assert_eq!(compute_nup_sheets(10, NUpLayout::SixUp).len(), 2);
    assert_eq!(compute_nup_sheets(10, NUpLayout::NineUp).len(), 2);
}

// ============================================================================
// 5. CMYK UCR/GCR Invariants & DeviceCMYK Emitter Tests
// ============================================================================

#[test]
fn test_cmyk_ucr_gcr_invariants_and_tac_limit() {
    let profiles = [
        CmykProfile::fogra39(),
        CmykProfile::swop_v2(),
        CmykProfile::japan_color_2001(),
        CmykProfile::ucr_standard(),
    ];

    for profile in &profiles {
        // Pure white -> 0 ink
        assert_eq!(profile.rgb_to_cmyk(ColorRef::WHITE), CmykColor::WHITE);
        // Pure black -> pure K plate (0/0/0/100)
        assert_eq!(profile.rgb_to_cmyk(ColorRef::BLACK), CmykColor::BLACK);

        // Saturated primaries have zero gray component -> K == 0.0
        for primary in [
            ColorRef::rgb(255, 0, 0),
            ColorRef::rgb(0, 255, 0),
            ColorRef::rgb(0, 0, 255),
            ColorRef::rgb(0, 255, 255),
            ColorRef::rgb(255, 0, 255),
            ColorRef::rgb(255, 255, 0),
        ] {
            let cmyk = profile.rgb_to_cmyk(primary);
            assert!(cmyk.k.abs() < 1e-9, "Primary {:?} must have K=0", primary);
        }

        // Dense 7x7x7 RGB cube invariant sweep
        let steps = [0u8, 32, 64, 128, 192, 224, 255];
        for &r in &steps {
            for &g in &steps {
                for &b in &steps {
                    let cmyk = profile.rgb_to_cmyk(ColorRef::rgb(r, g, b));
                    assert!(cmyk.is_valid(), "invalid CMYK {:?} for ({r},{g},{b})", cmyk);
                    assert!(
                        cmyk.total_ink_coverage() <= profile.total_ink_limit + 1e-6,
                        "TAC exceeded for {}: {} > {}",
                        profile.name,
                        cmyk.total_ink_coverage(),
                        profile.total_ink_limit
                    );
                }
            }
        }
    }

    // Compare UCR vs GCR on a light neutral gray (gray = 0.25 < ucr_start = 0.40)
    let light_gray = ColorRef::rgb(191, 191, 191);
    let ucr_cmyk = CmykProfile::ucr_standard().rgb_to_cmyk(light_gray);
    let gcr_cmyk = CmykProfile::fogra39().rgb_to_cmyk(light_gray);
    assert!(ucr_cmyk.k.abs() < 1e-9, "UCR keeps highlights clean of K");
    assert!(gcr_cmyk.k > 0.05, "GCR replaces neutral gray in highlights");

    // Dark shadow neutral gray: both UCR & GCR produce substantial K, reduce TAC vs pure CMY, and preserve colorimetry
    let dark_gray = ColorRef::rgb(30, 30, 30);
    let no_bg_profile = CmykProfile {
        mode: BlackGenerationMode::None,
        total_ink_limit: 4.0,
        ..CmykProfile::fogra39()
    };
    let pure_cmy_dark = no_bg_profile.rgb_to_cmyk(dark_gray);
    let ucr_dark = CmykProfile::ucr_standard().rgb_to_cmyk(dark_gray);
    let gcr_dark = CmykProfile::fogra39().rgb_to_cmyk(dark_gray);
    assert!(ucr_dark.k > 0.4);
    assert!(gcr_dark.k > 0.5);
    assert!(gcr_dark.total_ink_coverage() < pure_cmy_dark.total_ink_coverage());
    assert!(gcr_dark.total_ink_coverage() <= CmykProfile::fogra39().total_ink_limit + 1e-6);
    assert_eq!(gcr_dark.to_rgb_approx(), dark_gray);

    // Content-stream rewriting: rg/RG/g/G -> k/K
    let rgb_stream = "1 0 0 rg\n0 0 1 RG\n0 g\n0.5 G\nq 0 1 0 rg 0 0 10 10 re f Q\nBT (1 0 0 rg literal) Tj ET\n";
    let cmyk_stream = convert_rgb_content_stream_to_cmyk(rgb_stream, &CmykProfile::fogra39());
    assert!(cmyk_stream.contains("0.000 1.000 1.000 0.000 k\n"));
    assert!(cmyk_stream.contains("1.000 1.000 0.000 0.000 K\n"));
    assert!(cmyk_stream.contains("0.000 0.000 0.000 1.000 k\n"));
    assert!(cmyk_stream.contains("0.000 0.000 0.000 0.500 K\n"));
    assert!(cmyk_stream.contains("q 1.000 0.000 1.000 0.000 k 0 0 10 10 re f Q\n"));
    // Literal text strings must NEVER be rewritten!
    assert!(cmyk_stream.contains("(1 0 0 rg literal)"));

    // Full PDF-to-CMYK conversion
    let rgb_pdf = build_multipage_ascii_pdf(1);
    let cmyk_pdf =
        convert_pdf_to_cmyk(&rgb_pdf, &CmykProfile::fogra39(), false).expect("convert PDF to CMYK");
    let cmyk_pdf_str = String::from_utf8_lossy(&cmyk_pdf);
    assert!(cmyk_pdf_str.contains(" k\n"));
    assert!(cmyk_pdf_str.contains(" K "));
    assert!(!cmyk_pdf_str.contains("0.200 0.400 0.800 rg"));
    assert!(!cmyk_pdf_str.contains("0.900 0.100 0.100 RG"));
}

// ============================================================================
// 6. 100% Byte-Reproducible Determinism Across Every Module
// ============================================================================

#[test]
fn test_100_percent_byte_reproducible_determinism() {
    let doc = build_rich_accessibility_doc();

    // 1. Tagged PDF/A-1b + PDF/UA-1
    let tagged_a = export_tagged_pdf(&doc, &TaggedPdfOptions::default()).unwrap();
    let tagged_b = export_tagged_pdf(&doc, &TaggedPdfOptions::default()).unwrap();
    assert_eq!(
        tagged_a, tagged_b,
        "export_tagged_pdf must be byte-identical"
    );

    // 2. AcroForm PDF
    let forms = build_all_7_form_objects();
    let placements: Vec<AcroFormPlacement> = forms
        .into_iter()
        .enumerate()
        .map(|(i, form)| AcroFormPlacement {
            page_index: 0,
            rect_pt: [
                50.0,
                700.0 - (i as f64) * 50.0,
                220.0,
                728.0 - (i as f64) * 50.0,
            ],
            form,
        })
        .collect();
    let acro_opts = AcroFormOptions {
        extra_forms: placements,
        ..AcroFormOptions::default()
    };
    let acro_a = export_acroform_pdf(&doc, &acro_opts).unwrap();
    let acro_b = export_acroform_pdf(&doc, &acro_opts).unwrap();
    assert_eq!(acro_a, acro_b, "export_acroform_pdf must be byte-identical");

    // 3. R4 & R6 Encryption
    let src_pdf = build_multipage_ascii_pdf(4);
    let r4_opts = PdfEncryptionOptions {
        revision: PdfEncryptionRevision::R4Aes128,
        user_password: "u4".to_string(),
        owner_password: "o4".to_string(),
        ..PdfEncryptionOptions::default()
    };
    assert_eq!(
        encrypt_pdf_bytes(&src_pdf, &r4_opts).unwrap(),
        encrypt_pdf_bytes(&src_pdf, &r4_opts).unwrap(),
        "R4 encryption must be byte-identical"
    );

    let r6_opts = PdfEncryptionOptions {
        revision: PdfEncryptionRevision::R6Aes256,
        user_password: "u6".to_string(),
        owner_password: "o6".to_string(),
        ..PdfEncryptionOptions::default()
    };
    assert_eq!(
        encrypt_pdf_bytes(&src_pdf, &r6_opts).unwrap(),
        encrypt_pdf_bytes(&src_pdf, &r6_opts).unwrap(),
        "R6 encryption must be byte-identical"
    );

    // 4. Booklet Imposition + Print Marks + CMYK
    let imp_opts = ImpositionOptions {
        mode: ImpositionMode::SaddleStitchBooklet { rtl_binding: false },
        print_marks: Some(PrintMarksOptions::default()),
        cmyk_profile: Some(CmykProfile::swop_v2()),
        ..ImpositionOptions::default()
    };
    let imp_a = impose_pdf_bytes(&src_pdf, &imp_opts).unwrap().pdf_bytes;
    let imp_b = impose_pdf_bytes(&src_pdf, &imp_opts).unwrap().pdf_bytes;
    assert_eq!(imp_a, imp_b, "impose_pdf_bytes must be byte-identical");

    // 5. Integration check with PaintDocument -> PDF -> Imposition -> R6 Encrypt -> pdf_import
    let paint_doc =
        layout_document_to_paint_document(&Document::sample_demo(), RenderProfile::Print);
    let base_pdf = render_paint_document_to_pdf(&paint_doc, &PdfRenderOptions::default()).unwrap();
    let enc_base = encrypt_pdf_bytes(&base_pdf, &r6_opts).unwrap();
    let imported = import_pdf_bytes(
        &enc_base,
        &PdfImportOptions {
            password: Some("u6".to_string()),
            ..PdfImportOptions::default()
        },
    )
    .expect("round-trip real PaintDocument PDF through R6 encryptor + pdf_import");
    assert!(imported.stats.page_count >= 1);
}

#[test]
fn test_struct_tree_builder_manual_multi_page_mcr_and_custom_role_map() {
    let mut builder = StructTreeBuilder::new();
    builder.add_role_mapping("CalloutBox", "Sect");
    let sec = builder.add_elem(
        builder.root(),
        StructRole::Custom("CalloutBox".to_string()),
        StructAttributes {
            lang: Some("en-US".to_string()),
            title: Some("Important Note".to_string()),
            ..StructAttributes::default()
        },
    );
    let m0 = builder.alloc_mcid(sec, 0);
    let m1 = builder.alloc_mcid(sec, 1);
    assert_eq!(m0, 0);
    assert_eq!(m1, 0);

    let mut writer = PdfObjectWriter::with_capacity(16);
    let p0 = writer.alloc(b"<< /Type /Page >>".to_vec());
    let p1 = writer.alloc(b"<< /Type /Page >>".to_vec());
    let emission = builder.emit_to_pdf(&mut writer, &[p0, p1]);
    assert_eq!(emission.elem_count, 2);
    assert_eq!(emission.page_struct_parents, vec![0, 1]);

    let pdf = writer.finish("1.4", p0, None, &BTreeMap::new(), true);
    let s = String::from_utf8_lossy(&pdf);
    assert!(s.contains("/CalloutBox /Sect"));
    assert!(s.contains("/Type /MCR /Pg"));
    assert!(s.contains("/Lang (en-US)"));
    assert!(s.contains("/T (Important Note)"));
}
