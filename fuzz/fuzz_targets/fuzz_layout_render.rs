#![no_main]

use hwp2x::{
    ParseLimits, PdfRenderOptions, RenderProfile, layout_document_to_paint_document,
    parse_bytes_with_limits, render_paint_document_to_pdf, render_paint_document_to_pngs,
    render_paint_document_to_svg,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let limits = ParseLimits::standard()
        .with_max_input_bytes(1024 * 1024)
        .with_max_entry_bytes(2 * 1024 * 1024)
        .with_max_total_uncompressed_bytes(4 * 1024 * 1024)
        .with_max_entries(256)
        .with_max_xml_depth(64);
    let Ok(doc) = parse_bytes_with_limits(data, None, &limits) else {
        return;
    };
    let mut paint = layout_document_to_paint_document(&doc, RenderProfile::Print);
    if paint.pages.len() > 2 {
        paint.pages.truncate(2);
    }
    let _ = render_paint_document_to_svg(&paint);
    let _ = render_paint_document_to_pngs(&paint, 72.0);
    let _ = render_paint_document_to_pdf(&paint, &PdfRenderOptions::default());
});
