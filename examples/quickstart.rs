// SPDX-License-Identifier: Apache-2.0
// Ergonomic library quickstart example for hwp2x.
//
// Run with: `cargo run --example quickstart`

use hwp2x::prelude::*;

fn main() -> Result<()> {
    let mut doc = HwpDoc::builder()
        .title("Quarterly Platform Summary")
        .heading(1, "Executive Overview")
        .paragraph("Prepared for {{team}} in {{quarter}}.")
        .build();

    let ctx = TemplateContext::new()
        .set("team", "Document Infrastructure")
        .set("quarter", "2026 Q4");
    let report = doc.render_template(&ctx)?;
    assert_eq!(report.variables_bound, 2);

    let hwpx_bytes = doc.to_hwpx()?;
    let hwp5_bytes = doc.to_hwp5()?;
    assert_eq!(detect_format(&hwpx_bytes), Some(DocumentFormat::Hwpx));
    assert_eq!(detect_format(&hwp5_bytes), Some(DocumentFormat::Hwp5));

    let reopened = HwpDoc::from_bytes(&hwpx_bytes)?;
    let validation = validate_document(
        reopened.document(),
        &ValidationProfile::default_structural(),
    );
    assert!(
        validation.valid,
        "reopened HWPX must pass structural validation"
    );

    let svg = reopened
        .render_svg(0)
        .ok_or_else(|| Hwp2xError::InvalidIndex("missing page 0".to_string()))?;
    let pdf = reopened.pdf_bytes()?;
    assert!(svg.contains("<svg"));
    assert!(pdf.starts_with(b"%PDF-"));

    println!(
        "quickstart OK: hwpx={} B, hwp5={} B, svg={} B, pdf={} B, text_len={}",
        hwpx_bytes.len(),
        hwp5_bytes.len(),
        svg.len(),
        pdf.len(),
        reopened.plain_text().chars().count()
    );
    Ok(())
}
