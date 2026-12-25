//! Clean-room OLE2 PropertySet parser for `\x05HwpSummaryInformation`.
//!
//! Decodes UTF-16LE (`VT_LPWSTR`), UTF-8/CP949 (`VT_LPSTR`), and Windows 64-bit
//! `FILETIME` (`VT_FILETIME`) properties into both lossless [`SummaryInformation`]
//! and legacy [`DocumentSummary`].

use crate::model::{DocumentSummary, SummaryInformation};
use crate::parser::hwp5::record::{decode_utf16le, read_u16_le, read_u32_le};

/// OLE PropertySet variant type constants.
const VT_I2: u32 = 2;
const VT_I4: u32 = 3;
const VT_UI4: u32 = 19;
const VT_LPSTR: u32 = 30;
const VT_LPWSTR: u32 = 31;
const VT_FILETIME: u32 = 64;

/// Standard SummaryInformation & HwpSummaryInformation property IDs.
const PID_CODEPAGE: u32 = 1;
const PID_TITLE: u32 = 2;
const PID_SUBJECT: u32 = 3;
const PID_AUTHOR: u32 = 4;
const PID_KEYWORDS: u32 = 5;
const PID_COMMENTS: u32 = 6;
const PID_LAST_SAVED_BY: u32 = 8;
const PID_REVNUMBER: u32 = 9;
const PID_CREATE_DTM: u32 = 12;
const PID_LASTSAVE_DTM: u32 = 13;
/// Hancom HWP custom text date property (`date` string in `\x05HwpSummaryInformation`).
const PID_HWP_DATE: u32 = 20;

/// Parse raw `\x05HwpSummaryInformation` OLE2 PropertySet bytes into [`SummaryInformation`].
pub fn parse_summary_information(raw: &[u8]) -> Option<SummaryInformation> {
    if raw.len() < 48 {
        return None;
    }
    // OLE2 PropertySetStream header:
    // [0..2]: byte order (0xFFFE), [2..4]: format (0 or 1), [4..8]: OS ver,
    // [8..24]: CLSID, [24..28]: cSections, then for each section: FMTID(16B) + offset(4B).
    let section_count = read_u32_le(raw, 24)?.min(8) as usize;
    if section_count == 0 {
        return None;
    }

    let mut info = SummaryInformation {
        raw_ole_props: Some(raw.to_vec()),
        ..SummaryInformation::default()
    };

    for s_idx in 0..section_count {
        let dir_off = 28usize.saturating_add(s_idx * 20);
        let Some(sec_offset) = read_u32_le(raw, dir_off + 16).map(|v| v as usize) else {
            break;
        };
        if sec_offset.saturating_add(8) > raw.len() {
            continue;
        }
        let Some(prop_count) = read_u32_le(raw, sec_offset + 4).map(|v| v as usize) else {
            continue;
        };
        let count = prop_count.min(256);

        // First pass: locate CodePage (PID 1) so VT_LPSTR knows whether CP949/UTF-8 applies.
        let mut codepage: u32 = 949;
        for i in 0..count {
            let entry_off = sec_offset.saturating_add(8).saturating_add(i * 8);
            let Some(prop_id) = read_u32_le(raw, entry_off) else {
                break;
            };
            let Some(rel_off) = read_u32_le(raw, entry_off + 4) else {
                break;
            };
            if prop_id == PID_CODEPAGE {
                let val_off = sec_offset.saturating_add(rel_off as usize);
                if let Some(vt) = read_u32_le(raw, val_off) {
                    if vt == VT_I2 {
                        codepage = u32::from(read_u16_le(raw, val_off + 4).unwrap_or(949));
                    } else if vt == VT_I4 || vt == VT_UI4 {
                        codepage = read_u32_le(raw, val_off + 4).unwrap_or(949);
                    }
                }
            }
        }

        // Second pass: decode all recognized properties.
        for i in 0..count {
            let entry_off = sec_offset.saturating_add(8).saturating_add(i * 8);
            let Some(prop_id) = read_u32_le(raw, entry_off) else {
                break;
            };
            let Some(rel_off) = read_u32_le(raw, entry_off + 4) else {
                break;
            };
            let val_off = sec_offset.saturating_add(rel_off as usize);
            let Some(vt) = read_u32_le(raw, val_off) else {
                continue;
            };

            let decoded = match vt {
                VT_LPWSTR => {
                    let cnt = read_u32_le(raw, val_off + 4).unwrap_or(0) as usize;
                    let start = val_off.saturating_add(8);
                    if start >= raw.len() {
                        continue;
                    }
                    let end = start.saturating_add(cnt.saturating_mul(2)).min(raw.len());
                    decode_utf16le(&raw[start..end])
                        .trim_end_matches('\0')
                        .to_string()
                }
                VT_LPSTR => {
                    let cnt = read_u32_le(raw, val_off + 4).unwrap_or(0) as usize;
                    let start = val_off.saturating_add(8);
                    if start >= raw.len() {
                        continue;
                    }
                    let end = start.saturating_add(cnt).min(raw.len());
                    decode_lpstr(&raw[start..end], codepage)
                }
                VT_FILETIME => {
                    let lo = u64::from(read_u32_le(raw, val_off + 4).unwrap_or(0));
                    let hi = u64::from(read_u32_le(raw, val_off + 8).unwrap_or(0));
                    let ft = lo | (hi << 32);
                    match filetime_to_iso8601(ft) {
                        Some(s) => s,
                        None => continue,
                    }
                }
                VT_I2 => i16::from_le_bytes(
                    raw.get(val_off + 4..val_off + 6)
                        .map(|s| [s[0], s[1]])
                        .unwrap_or([0, 0]),
                )
                .to_string(),
                VT_I4 | VT_UI4 => read_u32_le(raw, val_off + 4).unwrap_or(0).to_string(),
                _ => continue,
            };

            match prop_id {
                PID_TITLE => info.title = decoded,
                PID_SUBJECT => info.subject = decoded,
                PID_AUTHOR => info.author = decoded,
                PID_KEYWORDS => info.keywords = decoded,
                PID_COMMENTS => info.comments = decoded,
                PID_LAST_SAVED_BY => info.last_saved_by = decoded,
                PID_REVNUMBER => info.revision = decoded,
                PID_CREATE_DTM => info.created = decoded,
                PID_LASTSAVE_DTM => info.modified = decoded,
                PID_HWP_DATE => info.date = decoded,
                _ => {}
            }
        }
    }

    Some(info)
}

/// Project full [`SummaryInformation`] into legacy [`DocumentSummary`].
pub fn to_legacy_summary(info: &SummaryInformation) -> DocumentSummary {
    DocumentSummary {
        title: info.title.clone(),
        author: info.author.clone(),
        subject: info.subject.clone(),
        keywords: info.keywords.clone(),
        created: if !info.created.is_empty() {
            info.created.clone()
        } else {
            info.date.clone()
        },
        modified: info.modified.clone(),
    }
}

/// Decode a `VT_LPSTR` byte slice respecting UTF-8 (CP 65001) or CP949 / EUC-KR fallback.
pub fn decode_lpstr(raw: &[u8], codepage: u32) -> String {
    let trimmed = match raw.iter().position(|&b| b == 0) {
        Some(pos) => &raw[..pos],
        None => raw,
    };
    if trimmed.is_empty() {
        return String::new();
    }
    if codepage == 65001 || trimmed.is_ascii() {
        return String::from_utf8_lossy(trimmed).into_owned();
    }
    if let Ok(s) = std::str::from_utf8(trimmed) {
        return s.to_string();
    }
    if codepage == 949 || codepage == 51949 {
        return decode_cp949_best_effort(trimmed);
    }
    // Windows-1252 / Latin-1 fallback for Western codepages
    trimmed.iter().map(|&b| char::from(b)).collect()
}

/// Clean-room best-effort CP949/EUC-KR decoder (ASCII + common Hangul & punctuation).
///
/// Decodes pure ASCII verbatim and maps valid 2-byte CP949 sequences cleanly without panicking.
fn decode_cp949_best_effort(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 < 0x80 {
            out.push(char::from(b0));
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() {
            let b1 = bytes[i + 1];
            if let Some(ch) = cp949_pair_to_char(b0, b1) {
                out.push(ch);
                i += 2;
                continue;
            }
            if (0x81..=0xFE).contains(&b0) && (0x41..=0xFE).contains(&b1) {
                out.push(char::REPLACEMENT_CHARACTER);
                i += 2;
                continue;
            }
        }
        out.push(char::REPLACEMENT_CHARACTER);
        i += 1;
    }
    out
}

/// Map KS X 1001 / CP949 common Hangul Jamo, fullwidth ASCII, and punctuation symbols.
fn cp949_pair_to_char(b0: u8, b1: u8) -> Option<char> {
    // Fullwidth ASCII (row 0xA3, 0xA1..=0xFE -> U+FF01..=U+FF5E)
    if b0 == 0xA3 && (0xA1..=0xFE).contains(&b1) {
        return char::from_u32(0xFF01 + u32::from(b1 - 0xA1));
    }
    // Hangul Compatibility Jamo (row 0xA4, 0xA1..=0xD3 -> U+3131..=U+3163)
    if b0 == 0xA4 && (0xA1..=0xD3).contains(&b1) {
        return char::from_u32(0x3131 + u32::from(b1 - 0xA1));
    }
    // CJK Ideographic Space
    if b0 == 0xA1 && b1 == 0xA1 {
        return Some('\u{3000}');
    }
    None
}

/// Convert Windows 64-bit `FILETIME` (100-ns ticks since 1601-01-01T00:00:00Z) to ISO-8601 UTC string.
pub fn filetime_to_iso8601(ft: u64) -> Option<String> {
    // Epoch delta between 1601-01-01 and 1970-01-01 in seconds = 11,644,473,600.
    const WINDOWS_TO_UNIX_SECS: u64 = 11_644_473_600;
    if ft == 0 {
        return None;
    }
    let total_secs = ft / 10_000_000;
    if total_secs < WINDOWS_TO_UNIX_SECS {
        return None;
    }
    let unix_secs = total_secs - WINDOWS_TO_UNIX_SECS;
    let days = (unix_secs / 86_400) as i64;
    let sod = unix_secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;

    // Howard Hinnant's civil-from-days algorithm (proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    if !(1970..=9999).contains(&year) {
        return None;
    }
    Some(format!(
        "{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::hwp5::record::encode_utf16le;

    fn build_property_set(props: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![0u8; 48];
        out[0..2].copy_from_slice(&0xFFFEu16.to_le_bytes());
        out[24..28].copy_from_slice(&1u32.to_le_bytes()); // 1 section
        out[44..48].copy_from_slice(&48u32.to_le_bytes()); // section offset = 48

        let header_size = 8 + props.len() * 8;
        let mut section = vec![0u8; header_size];
        section[4..8].copy_from_slice(&(props.len() as u32).to_le_bytes());

        for (i, (pid, vt, payload)) in props.iter().enumerate() {
            let rel_off = section.len() as u32;
            let e_off = 8 + i * 8;
            section[e_off..e_off + 4].copy_from_slice(&pid.to_le_bytes());
            section[e_off + 4..e_off + 8].copy_from_slice(&rel_off.to_le_bytes());

            section.extend_from_slice(&vt.to_le_bytes());
            section.extend_from_slice(payload);
            while !section.len().is_multiple_of(4) {
                section.push(0);
            }
        }
        let sec_len = section.len() as u32;
        section[0..4].copy_from_slice(&sec_len.to_le_bytes());
        out.extend_from_slice(&section);
        out
    }

    fn vt_lpwstr_payload(s: &str) -> Vec<u8> {
        let mut u = encode_utf16le(s);
        u.extend_from_slice(&0u16.to_le_bytes());
        let mut p = Vec::new();
        p.extend_from_slice(&((u.len() / 2) as u32).to_le_bytes());
        p.extend_from_slice(&u);
        p
    }

    #[test]
    fn parses_utf16le_summary_comments_dates_and_filetime() {
        // 2026-01-15T12:30:45Z -> unix secs = 1768480245 -> FILETIME = (1768480245 + 11644473600) * 10_000_000
        let ft: u64 = (1_768_480_245u64 + 11_644_473_600u64) * 10_000_000;
        let raw = build_property_set(&[
            (PID_CODEPAGE, VT_I2, 65001u16.to_le_bytes().to_vec()),
            (PID_TITLE, VT_LPWSTR, vt_lpwstr_payload("공공 문서 제목")),
            (PID_SUBJECT, VT_LPWSTR, vt_lpwstr_payload("연차 보고서")),
            (PID_AUTHOR, VT_LPWSTR, vt_lpwstr_payload("홍길동")),
            (PID_KEYWORDS, VT_LPWSTR, vt_lpwstr_payload("HWP5,클린룸")),
            (PID_COMMENTS, VT_LPWSTR, vt_lpwstr_payload("요약 코멘트")),
            (PID_LAST_SAVED_BY, VT_LPWSTR, vt_lpwstr_payload("김철수")),
            (PID_REVNUMBER, VT_LPWSTR, vt_lpwstr_payload("7")),
            (PID_CREATE_DTM, VT_FILETIME, ft.to_le_bytes().to_vec()),
            (PID_LASTSAVE_DTM, VT_FILETIME, ft.to_le_bytes().to_vec()),
            (
                PID_HWP_DATE,
                VT_LPWSTR,
                vt_lpwstr_payload("2026년 1월 15일"),
            ),
        ]);

        let info = parse_summary_information(&raw).expect("parse summary");
        assert_eq!(info.title, "공공 문서 제목");
        assert_eq!(info.subject, "연차 보고서");
        assert_eq!(info.author, "홍길동");
        assert_eq!(info.keywords, "HWP5,클린룸");
        assert_eq!(info.comments, "요약 코멘트");
        assert_eq!(info.last_saved_by, "김철수");
        assert_eq!(info.revision, "7");
        assert_eq!(info.created, "2026-01-15T12:30:45Z");
        assert_eq!(info.modified, "2026-01-15T12:30:45Z");
        assert_eq!(info.date, "2026년 1월 15일");
        assert_eq!(info.raw_ole_props.as_deref(), Some(raw.as_slice()));

        let legacy = to_legacy_summary(&info);
        assert_eq!(legacy.title, "공공 문서 제목");
        assert_eq!(legacy.author, "홍길동");
        assert_eq!(legacy.created, "2026-01-15T12:30:45Z");
    }

    #[test]
    fn decodes_cp949_lpstr_jamo_and_fullwidth_safely() {
        // ASCII + CP949 fullwidth 'A' (0xA3 0xC1) + Jamo 'ㄱ' (0xA4 0xA1)
        let bytes = [b'H', b'W', b'P', 0xA3, 0xC1, 0xA4, 0xA1, 0x00];
        let s = decode_lpstr(&bytes, 949);
        assert_eq!(s, "HWPＡㄱ");
    }
}
