#![no_main]

use hwp2x::{ImportProfile, PdfImportOptions, PdfResourceProfile, import_pdf_bytes};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let resources = PdfResourceProfile::constrained()
        .with_max_pages(8)
        .with_max_stream_bytes(2 * 1024 * 1024)
        .with_max_objects(2048);
    let editable = PdfImportOptions::new()
        .with_profile(ImportProfile::Editable)
        .with_resources(resources.clone());
    let _ = import_pdf_bytes(data, &editable);

    let fidelity = PdfImportOptions::new()
        .with_profile(ImportProfile::Fidelity)
        .with_resources(resources);
    let _ = import_pdf_bytes(data, &fidelity);
});
