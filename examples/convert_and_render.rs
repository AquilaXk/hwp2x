// SPDX-License-Identifier: Apache-2.0
// End-to-end parse, validate, cross-format conversion, and multi-backend render example.
//
// Run with: `cargo run --example convert_and_render`

use hwp2x::interop::{export_docx, export_odt};
use hwp2x::paint::validate_paint_document;
use hwp2x::{
    ParseLimits, PdfRenderOptions, RenderProfile, SerializeFormat, SerializeOptions,
    ValidationProfile, layout_document_to_paint_document, parse_bytes_with_limits,
    render_paint_document_to_pdf, render_paint_document_to_pngs, render_paint_document_to_svg,
    serialize_document, validate_document,
};
use std::path::PathBuf;

fn main() -> hwp2x::Result<()> {
    let fixture = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/samples/valid/sample_demo.hwp")
        });

    let raw = std::fs::read(&fixture)?;
    let doc = parse_bytes_with_limits(&raw, None, &ParseLimits::standard())?;
    let report = validate_document(&doc, &ValidationProfile::public_official());
    assert!(
        report.valid,
        "fixture {} failed public-official validation: {:?}",
        fixture.display(),
        report.findings
    );

    let hwpx = serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwpx))?;
    let hml = serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hml))?;
    let docx = export_docx(&doc)?;
    let odt = export_odt(&doc)?;

    let paint = layout_document_to_paint_document(&doc, RenderProfile::Print);
    assert!(validate_paint_document(&paint).is_valid());
    let svgs = render_paint_document_to_svg(&paint);
    let pngs = render_paint_document_to_pngs(&paint, 96.0)?;
    let pdf = render_paint_document_to_pdf(&paint, &PdfRenderOptions::default())?;

    assert!(!svgs.is_empty());
    assert_eq!(svgs.len(), pngs.len());
    assert!(pdf.starts_with(b"%PDF-"));

    println!(
        "convert_and_render OK: src={} pages={} hwpx={}B hml={}B docx={}B odt={}B png0={}B pdf={}B",
        fixture.display(),
        paint.page_count(),
        hwpx.len(),
        hml.len(),
        docx.len(),
        odt.len(),
        pngs[0].len(),
        pdf.len()
    );
    Ok(())
}
