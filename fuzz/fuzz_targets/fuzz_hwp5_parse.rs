#![no_main]

use hwp2x::{
    ParseLimits, SerializeFormat, SerializeOptions, ValidationProfile, parse_bytes_with_limits,
    serialize_document, validate_document,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let limits = ParseLimits::standard()
        .with_max_input_bytes(2 * 1024 * 1024)
        .with_max_entry_bytes(4 * 1024 * 1024)
        .with_max_total_uncompressed_bytes(8 * 1024 * 1024)
        .with_max_entries(512)
        .with_max_xml_depth(64);
    if let Ok(doc) = parse_bytes_with_limits(data, None, &limits) {
        let _ = validate_document(&doc, &ValidationProfile::default_structural());
        let _ = serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwpx));
    }
});
