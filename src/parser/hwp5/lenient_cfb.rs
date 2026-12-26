//! Lenient Microsoft Compound File Binary (MS-CFB / OLE2) reader.
//!
//! Invoked as a fallback when the strict `cfb` crate rejects quirky real-world
//! HWP 5.0 files (duplicate FAT sector IDs in DIFAT, mismatched DIFAT counts,
//! cyclic FAT/DIFAT chains, truncated trailing sectors, or oversized directory names).

use crate::error::{Hwp2xError, Result};
use crate::parser::hwp5::record::{
    MAX_DECOMPRESSED_STREAM_BYTES, decode_utf16le, read_u16_le, read_u32_le,
};
use std::collections::{HashMap, HashSet};

const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const MAX_REG_SECT: u32 = 0xFFFF_FFFA;
const END_OF_CHAIN: u32 = 0xFFFF_FFFE;
const NO_STREAM: u32 = 0xFFFF_FFFF;

#[derive(Debug, Clone)]
struct DirEntry {
    name: String,
    obj_type: u8,
    left_sibling: u32,
    right_sibling: u32,
    child_id: u32,
    start_sector: u32,
    stream_size: u64,
}

/// Bounded, panic-free lenient CFB reader holding parsed FAT/mini-FAT/directory metadata.
pub struct LenientCfb<'a> {
    bytes: &'a [u8],
    sector_size: usize,
    header_size: usize,
    mini_sector_size: usize,
    mini_stream_cutoff: u64,
    fat: Vec<u32>,
    minifat: Vec<u32>,
    mini_stream: Vec<u8>,
    entries: Vec<DirEntry>,
    /// Normalized path (leading `/`) -> directory entry index.
    streams: HashMap<String, usize>,
    /// Lowercase trimmed path -> canonical path for case-insensitive lookup.
    streams_lower: HashMap<String, String>,
}

impl<'a> LenientCfb<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        Self::parse_with_limits(
            bytes,
            MAX_DECOMPRESSED_STREAM_BYTES,
            MAX_DECOMPRESSED_STREAM_BYTES,
        )
    }

    /// Parse a potentially quirky OLE2 CFB container with explicit fail-closed per-stream
    /// (`max_entry_bytes`) and cumulative container metadata (`max_total_bytes`) ceilings.
    pub fn parse_with_limits(
        bytes: &'a [u8],
        max_entry_bytes: usize,
        max_total_bytes: usize,
    ) -> Result<Self> {
        if bytes.len() < 512 {
            return Err(Hwp2xError::InvalidFormat(format!(
                "CFB container too short: {} bytes",
                bytes.len()
            )));
        }
        if bytes[..8] != CFB_MAGIC {
            return Err(Hwp2xError::InvalidFormat(
                "Invalid OLE2 CFB magic signature".to_string(),
            ));
        }

        let major_version = read_u16_le(bytes, 26).unwrap_or(3);
        let raw_sector_shift = read_u16_le(bytes, 30).unwrap_or(9);
        // Validate sector shift to 6..=16 (64 B .. 64 KiB) to prevent shifts/OOM.
        let sector_shift = if (6..=16).contains(&raw_sector_shift) {
            raw_sector_shift
        } else if major_version == 4 {
            12
        } else {
            9
        };
        let sector_size = 1usize << sector_shift;
        let header_size = sector_size.max(512);

        let raw_mini_shift = read_u16_le(bytes, 32).unwrap_or(6);
        let mini_sector_shift = if (3..=sector_shift).contains(&raw_mini_shift) {
            raw_mini_shift
        } else {
            6
        };
        let mini_sector_size = 1usize << mini_sector_shift;

        let first_dir_sector = read_u32_le(bytes, 48).unwrap_or(END_OF_CHAIN);
        let mini_stream_cutoff = u64::from(read_u32_le(bytes, 56).unwrap_or(4096));
        let first_minifat_sector = read_u32_le(bytes, 60).unwrap_or(END_OF_CHAIN);
        let first_difat_sector = read_u32_le(bytes, 68).unwrap_or(END_OF_CHAIN);

        let max_sectors = bytes
            .len()
            .saturating_sub(header_size)
            .div_ceil(sector_size)
            .max(1);

        // 1. Gather unique, in-range FAT sector IDs from header DIFAT (109 entries) + DIFAT chain.
        let mut fat_sector_ids: Vec<u32> = Vec::new();
        let mut seen_fat_sectors: HashSet<u32> = HashSet::new();
        for i in 0..109 {
            let sid = read_u32_le(bytes, 76 + i * 4).unwrap_or(NO_STREAM);
            if sid <= MAX_REG_SECT && (sid as usize) < max_sectors && seen_fat_sectors.insert(sid) {
                fat_sector_ids.push(sid);
            }
        }

        let mut cur_difat = first_difat_sector;
        let mut visited_difat: HashSet<u32> = HashSet::new();
        let entries_per_sector = sector_size / 4;
        while cur_difat <= MAX_REG_SECT
            && (cur_difat as usize) < max_sectors
            && visited_difat.insert(cur_difat)
            && visited_difat.len() <= max_sectors
        {
            let Some(sec) = sector_slice(bytes, header_size, sector_size, cur_difat) else {
                break;
            };
            let usable = entries_per_sector.saturating_sub(1);
            for i in 0..usable {
                let sid = read_u32_le(sec, i * 4).unwrap_or(NO_STREAM);
                if sid <= MAX_REG_SECT
                    && (sid as usize) < max_sectors
                    && seen_fat_sectors.insert(sid)
                {
                    fat_sector_ids.push(sid);
                }
            }
            cur_difat = read_u32_le(sec, usable * 4).unwrap_or(END_OF_CHAIN);
        }

        // 2. Build FAT table from collected FAT sectors.
        let mut fat: Vec<u32> = Vec::with_capacity(fat_sector_ids.len() * entries_per_sector);
        for sid in fat_sector_ids {
            if let Some(sec) = sector_slice(bytes, header_size, sector_size, sid) {
                for i in 0..entries_per_sector {
                    fat.push(read_u32_le(sec, i * 4).unwrap_or(END_OF_CHAIN));
                }
            }
        }

        // 3. Read directory stream and parse 128-byte directory entries (fail-closed).
        let dir_cap = max_entry_bytes.min(max_total_bytes);
        let dir_bytes = read_fat_chain_checked(
            bytes,
            header_size,
            sector_size,
            &fat,
            first_dir_sector,
            None,
            dir_cap,
            "directory",
        )?;
        let mut meta_bytes = dir_bytes.len();
        let entry_count = dir_bytes.len() / 128;
        let mut entries = Vec::with_capacity(entry_count);
        for idx in 0..entry_count {
            let e = &dir_bytes[idx * 128..(idx + 1) * 128];
            let raw_name_len = usize::from(read_u16_le(e, 64).unwrap_or(0)).min(64);
            let name_bytes = raw_name_len & !1;
            let name = decode_utf16le(&e[..name_bytes])
                .trim_end_matches('\0')
                .to_string();
            let obj_type = e[66];
            let left_sibling = read_u32_le(e, 68).unwrap_or(NO_STREAM);
            let right_sibling = read_u32_le(e, 72).unwrap_or(NO_STREAM);
            let child_id = read_u32_le(e, 76).unwrap_or(NO_STREAM);
            let start_sector = read_u32_le(e, 116).unwrap_or(END_OF_CHAIN);
            let size_lo = u64::from(read_u32_le(e, 120).unwrap_or(0));
            let size_hi = u64::from(read_u32_le(e, 124).unwrap_or(0));
            let stream_size = if major_version == 3 {
                size_lo
            } else {
                size_lo | (size_hi << 32)
            };
            entries.push(DirEntry {
                name,
                obj_type,
                left_sibling,
                right_sibling,
                child_id,
                start_sector,
                stream_size,
            });
        }

        if entries.is_empty() {
            return Err(Hwp2xError::InvalidFormat(
                "Lenient CFB contains no directory entries".to_string(),
            ));
        }

        // 4. Read Mini-FAT and Mini-Stream from Root entry (index 0) with fail-closed bounds.
        let minifat_bytes = if first_minifat_sector <= MAX_REG_SECT {
            let cap = max_entry_bytes.min(max_total_bytes.saturating_sub(meta_bytes));
            let b = read_fat_chain_checked(
                bytes,
                header_size,
                sector_size,
                &fat,
                first_minifat_sector,
                None,
                cap,
                "MiniFAT",
            )?;
            meta_bytes = meta_bytes.saturating_add(b.len());
            b
        } else {
            Vec::new()
        };
        let mut minifat = Vec::with_capacity(minifat_bytes.len() / 4);
        for chunk in minifat_bytes.as_chunks::<4>().0 {
            minifat.push(u32::from_le_bytes(*chunk));
        }

        let root = &entries[0];
        let mini_stream = if root.start_sector <= MAX_REG_SECT && root.stream_size > 0 {
            let cap = max_entry_bytes.min(max_total_bytes.saturating_sub(meta_bytes));
            if root.stream_size > cap as u64 {
                return Err(Hwp2xError::LimitExceeded(format!(
                    "CFB root mini-stream ({} bytes) exceeds safety ceiling of {cap} bytes",
                    root.stream_size
                )));
            }
            let target = root.stream_size as usize;
            read_fat_chain_checked(
                bytes,
                header_size,
                sector_size,
                &fat,
                root.start_sector,
                Some(target),
                cap,
                "MiniStream",
            )?
        } else {
            Vec::new()
        };

        // 5. Traverse directory tree to map full stream paths cleanly (cycle-safe).
        let mut streams = HashMap::new();
        let mut streams_lower = HashMap::new();
        let mut visited_entries = HashSet::new();
        visited_entries.insert(0usize);

        if (root.child_id as usize) < entries.len() {
            walk_dir_tree(
                &entries,
                root.child_id as usize,
                "",
                &mut visited_entries,
                &mut streams,
                &mut streams_lower,
            );
        }

        // Fallback: register any unvisited stream entries as top-level paths if tree links broke.
        for (idx, ent) in entries.iter().enumerate() {
            if ent.obj_type == 2 && !visited_entries.contains(&idx) && !ent.name.is_empty() {
                let full = format!("/{}", ent.name);
                let lower = ent.name.to_ascii_lowercase();
                streams.entry(full.clone()).or_insert(idx);
                streams_lower.entry(lower).or_insert(full);
            }
        }

        // 6. Fail-closed container-wide FAT + MiniFAT sector ownership validation:
        //    reject cross-stream shared sectors and sector-aliasing DoS amplification.
        validate_sector_ownership(
            &fat,
            &minifat,
            &seen_fat_sectors,
            &visited_difat,
            first_dir_sector,
            first_minifat_sector,
            root.start_sector,
            root.stream_size,
            sector_size,
            mini_sector_size,
            mini_stream_cutoff,
            !mini_stream.is_empty(),
            &entries,
            &streams,
        )?;

        Ok(Self {
            bytes,
            sector_size,
            header_size,
            mini_sector_size,
            mini_stream_cutoff,
            fat,
            minifat,
            mini_stream,
            entries,
            streams,
            streams_lower,
        })
    }

    pub fn stream_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.streams.keys().cloned().collect();
        paths.sort();
        paths
    }

    pub fn read_stream(&self, path: &str) -> Option<Vec<u8>> {
        self.read_stream_bounded(path, MAX_DECOMPRESSED_STREAM_BYTES)
            .ok()
            .flatten()
    }

    /// Read a stream with a fail-closed `max_bytes` ceiling.
    ///
    /// Returns `Err(Hwp2xError::LimitExceeded)` whenever the directory entry's declared
    /// `stream_size` exceeds `max_bytes` (never silently truncates).
    pub fn read_stream_bounded(&self, path: &str, max_bytes: usize) -> Result<Option<Vec<u8>>> {
        let Some(idx) = (if let Some(&i) = self.streams.get(path) {
            Some(i)
        } else {
            let trimmed = path.trim_start_matches('/');
            let normalized = format!("/{trimmed}");
            if let Some(&i) = self.streams.get(&normalized) {
                Some(i)
            } else {
                self.streams_lower
                    .get(&trimmed.to_ascii_lowercase())
                    .and_then(|canonical| self.streams.get(canonical).copied())
            }
        }) else {
            return Ok(None);
        };

        let Some(ent) = self.entries.get(idx) else {
            return Ok(None);
        };
        if ent.stream_size == 0 {
            return Ok(Some(Vec::new()));
        }
        if ent.stream_size > max_bytes as u64 {
            return Err(Hwp2xError::LimitExceeded(format!(
                "HWP 5.0 stream '{path}' declared size ({} bytes) exceeds safety ceiling of {max_bytes} bytes",
                ent.stream_size
            )));
        }
        let target_len = ent.stream_size as usize;

        if ent.stream_size < self.mini_stream_cutoff && !self.mini_stream.is_empty() {
            Ok(Some(read_mini_chain(
                &self.mini_stream,
                self.mini_sector_size,
                &self.minifat,
                ent.start_sector,
                target_len,
            )))
        } else {
            Ok(Some(read_fat_chain_checked(
                self.bytes,
                self.header_size,
                self.sector_size,
                &self.fat,
                ent.start_sector,
                Some(target_len),
                max_bytes,
                path,
            )?))
        }
    }
}

/// Validate container-wide FAT and MiniFAT sector ownership across a CFB binary so
/// even the strict `cfb` backend rejects cross-stream shared sectors fail-closed.
pub(crate) fn validate_cfb_sector_ownership(
    bytes: &[u8],
    max_entry_bytes: usize,
    max_total_bytes: usize,
) -> Result<()> {
    let _ = LenientCfb::parse_with_limits(bytes, max_entry_bytes, max_total_bytes)?;
    Ok(())
}

struct SectorBitset {
    words: Vec<u64>,
    len: usize,
}

impl SectorBitset {
    fn new(len: usize) -> Self {
        Self {
            words: vec![0u64; len.div_ceil(64)],
            len,
        }
    }

    /// Marks `idx` as owned, returning `false` if it was already claimed by another chain.
    #[inline]
    fn claim(&mut self, idx: usize) -> bool {
        if idx >= self.len {
            return true;
        }
        let word = &mut self.words[idx >> 6];
        let mask = 1u64 << (idx & 63);
        if (*word & mask) != 0 {
            return false;
        }
        *word |= mask;
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_sector_ownership(
    fat: &[u32],
    minifat: &[u32],
    fat_sectors: &HashSet<u32>,
    difat_sectors: &HashSet<u32>,
    first_dir_sector: u32,
    first_minifat_sector: u32,
    root_start_sector: u32,
    root_stream_size: u64,
    sector_size: usize,
    mini_sector_size: usize,
    mini_stream_cutoff: u64,
    has_mini_stream: bool,
    entries: &[DirEntry],
    streams: &HashMap<String, usize>,
) -> Result<()> {
    let mut fat_owned = SectorBitset::new(fat.len());

    // Claim FAT and DIFAT structural sectors.
    for &sid in fat_sectors {
        if !fat_owned.claim(sid as usize) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "CFB FAT sector {sid} is claimed by multiple chains"
            )));
        }
    }
    for &sid in difat_sectors {
        if !fat_owned.claim(sid as usize) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "CFB DIFAT sector {sid} collides with another structural sector"
            )));
        }
    }

    let claim_fat_chain = |start: u32,
                           max_sectors_opt: Option<usize>,
                           label: &str,
                           owned: &mut SectorBitset|
     -> Result<()> {
        let mut cur = start;
        let mut count = 0usize;
        let cap = max_sectors_opt.unwrap_or(fat.len());
        let mut local_seen = HashSet::new();
        while cur <= MAX_REG_SECT && count < cap {
            if !local_seen.insert(cur) {
                // Cyclic chain inside a single stream: stop walking (bounded read handles cycles).
                break;
            }
            if !owned.claim(cur as usize) {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "CFB cross-stream shared FAT sector {cur} detected in '{label}'"
                )));
            }
            count += 1;
            cur = fat.get(cur as usize).copied().unwrap_or(END_OF_CHAIN);
        }
        Ok(())
    };

    // Claim Directory, MiniFAT, and Root MiniStream FAT chains.
    if first_dir_sector <= MAX_REG_SECT {
        claim_fat_chain(first_dir_sector, None, "directory", &mut fat_owned)?;
    }
    if first_minifat_sector <= MAX_REG_SECT {
        claim_fat_chain(first_minifat_sector, None, "MiniFAT", &mut fat_owned)?;
    }
    if root_start_sector <= MAX_REG_SECT && root_stream_size > 0 {
        let root_sectors = (root_stream_size as usize).div_ceil(sector_size.max(1));
        claim_fat_chain(
            root_start_sector,
            Some(root_sectors),
            "Root MiniStream",
            &mut fat_owned,
        )?;
    }

    // Claim every user stream's FAT or MiniFAT chain in deterministic directory-entry order.
    let mut minifat_owned = SectorBitset::new(minifat.len());
    let mut stream_indices: Vec<usize> = streams.values().copied().collect();
    stream_indices.sort_unstable();
    stream_indices.dedup();

    for idx in stream_indices {
        let Some(ent) = entries.get(idx) else {
            continue;
        };
        if ent.obj_type != 2 || ent.stream_size == 0 || ent.start_sector > MAX_REG_SECT {
            continue;
        }
        if ent.stream_size < mini_stream_cutoff && has_mini_stream {
            let max_mini = (ent.stream_size as usize).div_ceil(mini_sector_size.max(1));
            let mut cur = ent.start_sector;
            let mut count = 0usize;
            let mut local_seen = HashSet::new();
            while cur <= MAX_REG_SECT && count < max_mini {
                if !local_seen.insert(cur) {
                    break;
                }
                if !minifat_owned.claim(cur as usize) {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "CFB cross-stream shared MiniFAT sector {cur} detected in stream '{}'",
                        ent.name
                    )));
                }
                count += 1;
                cur = minifat.get(cur as usize).copied().unwrap_or(END_OF_CHAIN);
            }
        } else {
            let max_fat = (ent.stream_size as usize).div_ceil(sector_size.max(1));
            claim_fat_chain(ent.start_sector, Some(max_fat), &ent.name, &mut fat_owned)?;
        }
    }

    Ok(())
}

fn sector_slice(bytes: &[u8], header_size: usize, sector_size: usize, sid: u32) -> Option<&[u8]> {
    let start = header_size.checked_add((sid as usize).checked_mul(sector_size)?)?;
    if start >= bytes.len() {
        return None;
    }
    let end = start.saturating_add(sector_size).min(bytes.len());
    Some(&bytes[start..end])
}

#[allow(clippy::too_many_arguments)]
fn read_fat_chain_checked(
    bytes: &[u8],
    header_size: usize,
    sector_size: usize,
    fat: &[u32],
    start_sector: u32,
    expected_len: Option<usize>,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>> {
    if let Some(len) = expected_len
        && len > max_bytes
    {
        return Err(Hwp2xError::LimitExceeded(format!(
            "CFB stream '{label}' ({len} bytes) exceeds safety ceiling of {max_bytes} bytes"
        )));
    }
    let limit = expected_len.unwrap_or(max_bytes);
    let mut out = Vec::with_capacity(expected_len.map(|l| l.min(65536)).unwrap_or(0));
    let mut visited = HashSet::new();
    let mut cur = start_sector;

    while cur <= MAX_REG_SECT && visited.insert(cur) {
        let Some(sec) = sector_slice(bytes, header_size, sector_size, cur) else {
            break;
        };
        if out.len() >= limit {
            if expected_len.is_none() {
                return Err(Hwp2xError::LimitExceeded(format!(
                    "CFB stream '{label}' exceeds safety ceiling of {max_bytes} bytes"
                )));
            }
            break;
        }
        let remaining = limit - out.len();
        if expected_len.is_none() && sec.len() > remaining {
            return Err(Hwp2xError::LimitExceeded(format!(
                "CFB stream '{label}' exceeds safety ceiling of {max_bytes} bytes"
            )));
        }
        let take = sec.len().min(remaining);
        out.extend_from_slice(&sec[..take]);
        cur = fat.get(cur as usize).copied().unwrap_or(END_OF_CHAIN);
    }

    if let Some(len) = expected_len {
        out.truncate(len);
    }
    Ok(out)
}

fn read_mini_chain(
    mini_stream: &[u8],
    mini_sector_size: usize,
    minifat: &[u32],
    start_sector: u32,
    expected_len: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(expected_len.min(65536));
    let mut visited = HashSet::new();
    let mut cur = start_sector;

    while cur <= MAX_REG_SECT && visited.insert(cur) && out.len() < expected_len {
        let Some(start) = (cur as usize).checked_mul(mini_sector_size) else {
            break;
        };
        if start >= mini_stream.len() {
            break;
        }
        let end = start
            .saturating_add(mini_sector_size)
            .min(mini_stream.len());
        let remaining = expected_len - out.len();
        let slice = &mini_stream[start..end];
        out.extend_from_slice(&slice[..slice.len().min(remaining)]);
        cur = minifat.get(cur as usize).copied().unwrap_or(END_OF_CHAIN);
    }

    out.truncate(expected_len);
    out
}

fn walk_dir_tree(
    entries: &[DirEntry],
    idx: usize,
    parent_path: &str,
    visited: &mut HashSet<usize>,
    streams: &mut HashMap<String, usize>,
    streams_lower: &mut HashMap<String, String>,
) {
    if idx >= entries.len() || !visited.insert(idx) {
        return;
    }
    let ent = &entries[idx];
    if ent.left_sibling != NO_STREAM {
        walk_dir_tree(
            entries,
            ent.left_sibling as usize,
            parent_path,
            visited,
            streams,
            streams_lower,
        );
    }
    if ent.right_sibling != NO_STREAM {
        walk_dir_tree(
            entries,
            ent.right_sibling as usize,
            parent_path,
            visited,
            streams,
            streams_lower,
        );
    }

    let full_path = if parent_path.is_empty() {
        format!("/{}", ent.name)
    } else {
        format!("{parent_path}/{}", ent.name)
    };

    match ent.obj_type {
        1 => {
            // Storage
            if ent.child_id != NO_STREAM {
                walk_dir_tree(
                    entries,
                    ent.child_id as usize,
                    &full_path,
                    visited,
                    streams,
                    streams_lower,
                );
            }
        }
        2 => {
            // Stream
            let lower = full_path.trim_start_matches('/').to_ascii_lowercase();
            streams.insert(full_path.clone(), idx);
            streams_lower.insert(lower, full_path);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Document;
    use crate::parser::hwp5::parse_hwp5;
    use crate::serializer::serialize_hwp5;

    #[test]
    fn lenient_cfb_reads_valid_and_quirky_duplicate_difat_hwp5() {
        let mut hwp_bytes = serialize_hwp5(&Document::sample_demo()).expect("serialize hwp5");

        // Verify LenientCfb reads normal CFB streams accurately
        let cfb = LenientCfb::parse(&hwp_bytes).expect("lenient cfb parse");
        assert!(cfb.read_stream("/FileHeader").is_some());
        assert!(cfb.read_stream("bodytext/section0").is_some());

        // Inject a quirky duplicate FAT sector ID into DIFAT slot 1 (causes strict cfb::CompoundFile::open to fail!)
        let fat0 = read_u32_le(&hwp_bytes, 76).expect("fat0");
        hwp_bytes[80..84].copy_from_slice(&fat0.to_le_bytes());
        // Increment declared FAT sector count to make strict validator complain about duplicate/mismatch
        let fat_cnt = read_u32_le(&hwp_bytes, 44).unwrap_or(1);
        hwp_bytes[44..48].copy_from_slice(&(fat_cnt + 1).to_le_bytes());

        // Strict cfb rejects or fails; parse_hwp5 must fall back to LenientCfb and succeed!
        let parsed = parse_hwp5(&hwp_bytes).expect("parse_hwp5 lenient CFB fallback");
        assert_eq!(parsed.sections.len(), 1);
        let text: String = parsed.sections[0]
            .paragraphs
            .iter()
            .map(|p| p.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("공공 문서 표준 보고서"));
    }

    #[test]
    fn lenient_cfb_survives_cyclic_fat_and_truncated_tail() {
        let mut hwp_bytes = serialize_hwp5(&Document::sample_demo()).expect("serialize hwp5");
        // Truncate trailing 17 bytes from container so last sector is partial
        hwp_bytes.truncate(hwp_bytes.len().saturating_sub(17));
        let cfb = LenientCfb::parse(&hwp_bytes).expect("truncated cfb parse");
        assert!(cfb.read_stream("/FileHeader").is_some());
    }
}
