//! HWP 5.0 Compound File Binary (MS-CFB) Compactor, Defragmenter & Forensic Slack Scrubber.
//!
//! Independently parses MS-CFB v3 (512-byte sectors) and v4 (4096-byte sectors) binary
//! containers at the raw sector/FAT/DIFAT/MiniFAT/Directory level to:
//! - Detect and scrub **forensic data leakage** left behind by incremental HWP 5.0 edits:
//!   - Residual non-zero bytes in unallocated (`FREESECT`) sectors
//!   - Unreachable orphan sector chains still marked allocated in the FAT
//!   - Deleted/unlinked directory entries (`obj_type == 0`) retaining old stream names/metadata
//!   - Non-zero stream tail slack bytes past `stream_size` in final regular & mini sectors
//!   - Unreferenced mini-sectors inside the Root Entry MiniStream
//! - Defragment and compact all live streams contiguously with optimal `MiniStream` cutoff
//!   (default `4096` bytes), strictly sequential sector chains (`discontinuities == 0`),
//!   canonical HWP 5.0 sector locality, valid MS-CFB UTF-16 directory BSTs, and deterministic
//!   zeroed timestamps.
//! - Verify 100% stream-level SHA-256 parity between input and compacted output.

use crate::error::{Hwp2xError, Result};
use crate::serializer::crypto_pro::hashes::{hex_encode, sha256_digest};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// MS-CFB container magic header (`D0 CF 11 E0 A1 B1 1A E1`).
pub const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Standard MS-CFB v3 regular sector size (512 bytes).
pub const CFB_V3_SECTOR_SIZE: usize = 512;

/// Standard MS-CFB mini-sector size (64 bytes).
pub const CFB_MINI_SECTOR_SIZE: usize = 64;

/// Default MS-CFB MiniStream cutoff threshold (4096 bytes).
pub const DEFAULT_MINI_STREAM_CUTOFF: u32 = 4096;

/// MS-CFB FAT special sentinel: unallocated/free sector.
pub const FREESECT: u32 = 0xFFFF_FFFF;

/// MS-CFB FAT special sentinel: end of sector chain.
pub const ENDOFCHAIN: u32 = 0xFFFF_FFFE;

/// MS-CFB FAT special sentinel: sector occupied by a FAT table.
pub const FATSECT: u32 = 0xFFFF_FFFD;

/// MS-CFB FAT special sentinel: sector occupied by a DIFAT table.
pub const DIFSECT: u32 = 0xFFFF_FFFC;

/// MS-CFB directory special sentinel: no left/right/child entry.
pub const NOSTREAM: u32 = 0xFFFF_FFFF;

/// Maximum valid regular sector ID (`0xFFFFFFFA`).
const MAXREGSECT: u32 = 0xFFFF_FFFA;

/// Directory entry object types per MS-CFB §2.6.1.
const OBJ_TYPE_UNALLOCATED: u8 = 0;
const OBJ_TYPE_STORAGE: u8 = 1;
const OBJ_TYPE_STREAM: u8 = 2;
const OBJ_TYPE_ROOT: u8 = 5;

// ── Parsed Raw CFB Metadata & Audit Structures ──────────────────────────────

/// Parsed MS-CFB binary header (v3 or v4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfbHeaderInfo {
    pub minor_version: u16,
    pub major_version: u16,
    pub sector_shift: u16,
    pub mini_sector_shift: u16,
    pub sector_size: usize,
    pub mini_sector_size: usize,
    pub num_dir_sectors: u32,
    pub num_fat_sectors: u32,
    pub first_dir_sector: u32,
    pub mini_cutoff: u32,
    pub first_minifat_sector: u32,
    pub num_minifat_sectors: u32,
    pub first_difat_sector: u32,
    pub num_difat_sectors: u32,
}

/// Sector layout and contiguity summary for a single live CFB stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfbStreamLayoutInfo {
    pub path: String,
    pub byte_size: u64,
    pub uses_mini_stream: bool,
    pub start_sector: u32,
    pub sector_count: usize,
    pub discontinuities: usize,
    pub is_contiguous: bool,
    pub tail_slack_nonzero_bytes: usize,
}

/// Comprehensive forensic slack & fragmentation audit of a raw MS-CFB container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CfbSlackAudit {
    pub header: CfbHeaderInfo,
    pub total_file_bytes: usize,
    pub total_sectors: usize,
    pub allocated_sectors: usize,
    pub free_sectors: usize,
    pub orphan_sectors: usize,
    pub live_storages: usize,
    pub live_streams: usize,
    pub deleted_dir_entries: usize,
    pub free_sector_nonzero_bytes: usize,
    pub orphan_sector_nonzero_bytes: usize,
    pub stream_tail_slack_nonzero_bytes: usize,
    pub mini_stream_tail_slack_nonzero_bytes: usize,
    pub dir_slack_nonzero_bytes: usize,
    pub total_leaked_slack_bytes: usize,
    pub fragmented_streams: usize,
    pub total_discontinuities: usize,
    pub fragmentation_ratio: f64,
    pub stream_layouts: Vec<CfbStreamLayoutInfo>,
}

/// Options controlling CFB compaction, defragmentation, and slack scrubbing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfbDefragOptions {
    /// Streams strictly smaller than `mini_cutoff` are packed into the MiniStream (default `4096`).
    pub mini_cutoff: u32,
    /// Preserve the 16-byte CLSID on the Root Entry.
    pub preserve_root_clsid: bool,
    /// Preserve 16-byte CLSIDs on nested Storage entries.
    pub preserve_storage_clsids: bool,
    /// Zero out creation/modification timestamps on all directory entries for determinism.
    pub zero_timestamps: bool,
    /// Allocate stream sectors in canonical HWP 5.0 locality order (`FileHeader`, `DocInfo`,
    /// `BodyText/Section*`, `BinData/*`, `PrvText`, `PrvImage`, `\x05HwpSummaryInformation`, ...).
    pub canonical_hwp5_order: bool,
    /// Re-parse compacted output and verify every live stream's SHA-256 matches input.
    pub verify_stream_parity: bool,
}

impl Default for CfbDefragOptions {
    fn default() -> Self {
        Self {
            mini_cutoff: DEFAULT_MINI_STREAM_CUTOFF,
            preserve_root_clsid: true,
            preserve_storage_clsids: true,
            zero_timestamps: true,
            canonical_hwp5_order: true,
            verify_stream_parity: true,
        }
    }
}

/// Complete report summarizing space reclaimed, forensic slack scrubbed, and defragmentation results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CfbDefragReport {
    pub input_bytes: usize,
    pub output_bytes: usize,
    pub bytes_reclaimed: isize,
    pub live_streams: usize,
    pub live_storages: usize,
    pub deleted_entries_purged: usize,
    pub free_sectors_removed: usize,
    pub orphan_sectors_removed: usize,
    pub leaked_slack_bytes_scrubbed: usize,
    pub input_fragmented_streams: usize,
    pub output_fragmented_streams: usize,
    pub all_streams_contiguous: bool,
    pub mini_stream_count: usize,
    pub regular_stream_count: usize,
    pub mini_cutoff_used: u32,
    pub input_sha256: String,
    pub output_sha256: String,
    pub stream_parity_verified: bool,
    pub audit_before: CfbSlackAudit,
    pub audit_after: CfbSlackAudit,
}

/// Output bytes and compaction report returned by [`defragment_cfb`].
#[derive(Debug, Clone)]
pub struct CfbDefragOutput {
    pub bytes: Vec<u8>,
    pub report: CfbDefragReport,
}

/// Extracted live CFB storage/stream hierarchy ready for clean re-emission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CfbExtractedTree {
    pub root_clsid: [u8; 16],
    pub storages: BTreeMap<String, [u8; 16]>,
    pub streams: BTreeMap<String, Vec<u8>>,
}

// ── Internal Raw CFB Parser ─────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct RawDirEntry {
    id: u32,
    name: String,
    obj_type: u8,
    left: u32,
    right: u32,
    child: u32,
    clsid: [u8; 16],
    start_sector: u32,
    size: u64,
    raw_bytes: [u8; 128],
}

struct ParsedRawCfb<'a> {
    raw: &'a [u8],
    header: CfbHeaderInfo,
    total_sectors: usize,
    difat_sectors: Vec<u32>,
    fat_sectors: Vec<u32>,
    fat: Vec<u32>,
    minifat_sectors: Vec<u32>,
    minifat: Vec<u32>,
    dir_sectors: Vec<u32>,
    dir_entries: Vec<RawDirEntry>,
    mini_stream_sectors: Vec<u32>,
    mini_stream_raw: Vec<u8>,
    mini_stream_declared_size: u64,
}

impl<'a> ParsedRawCfb<'a> {
    fn parse(raw: &'a [u8]) -> Result<Self> {
        if raw.len() < CFB_V3_SECTOR_SIZE {
            return Err(Hwp2xError::InvalidFormat(format!(
                "CFB container too short ({} bytes < 512)",
                raw.len()
            )));
        }
        if raw[0..8] != CFB_MAGIC {
            return Err(Hwp2xError::InvalidFormat(
                "Invalid MS-CFB magic signature".to_string(),
            ));
        }

        let minor_version = read_u16_le(raw, 24);
        let major_version = read_u16_le(raw, 26);
        let byte_order = read_u16_le(raw, 28);
        if byte_order != 0xFFFE {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Unsupported CFB byte order marker: 0x{byte_order:04X}"
            )));
        }
        let sector_shift = read_u16_le(raw, 30);
        let mini_sector_shift = read_u16_le(raw, 32);
        if !(9..=12).contains(&sector_shift) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Unsupported CFB sector shift: {sector_shift}"
            )));
        }
        if mini_sector_shift != 6 {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Unsupported CFB mini-sector shift: {mini_sector_shift} (expected 6)"
            )));
        }

        let sector_size = 1usize << sector_shift;
        let mini_sector_size = 1usize << mini_sector_shift;
        if raw.len() < sector_size {
            return Err(Hwp2xError::InvalidFormat(format!(
                "CFB container shorter than single header sector ({} < {sector_size})",
                raw.len()
            )));
        }

        let num_dir_sectors = read_u32_le(raw, 40);
        let num_fat_sectors = read_u32_le(raw, 44);
        let first_dir_sector = read_u32_le(raw, 48);
        let mini_cutoff = read_u32_le(raw, 56);
        let first_minifat_sector = read_u32_le(raw, 60);
        let num_minifat_sectors = read_u32_le(raw, 64);
        let first_difat_sector = read_u32_le(raw, 68);
        let num_difat_sectors = read_u32_le(raw, 72);

        let header = CfbHeaderInfo {
            minor_version,
            major_version,
            sector_shift,
            mini_sector_shift,
            sector_size,
            mini_sector_size,
            num_dir_sectors,
            num_fat_sectors,
            first_dir_sector,
            mini_cutoff,
            first_minifat_sector,
            num_minifat_sectors,
            first_difat_sector,
            num_difat_sectors,
        };

        let total_sectors = (raw.len() - sector_size) / sector_size;

        // 1. Collect FAT sector IDs from 109 header DIFAT slots + external DIFAT chain.
        let mut fat_sectors: Vec<u32> = Vec::with_capacity(num_fat_sectors as usize);
        let mut seen_fat: BTreeSet<u32> = BTreeSet::new();
        for slot in 0..109 {
            let sid = read_u32_le(raw, 76 + slot * 4);
            if sid <= MAXREGSECT && (sid as usize) < total_sectors && seen_fat.insert(sid) {
                fat_sectors.push(sid);
            }
        }

        let mut difat_sectors: Vec<u32> = Vec::new();
        let mut cur_difat = first_difat_sector;
        let mut seen_difat: BTreeSet<u32> = BTreeSet::new();
        let difat_entries_per_sec = (sector_size / 4) - 1;
        while cur_difat <= MAXREGSECT
            && (cur_difat as usize) < total_sectors
            && seen_difat.insert(cur_difat)
            && difat_sectors.len() < (num_difat_sectors as usize).max(1024)
        {
            difat_sectors.push(cur_difat);
            let sec = sector_slice(raw, sector_size, cur_difat)?;
            for idx in 0..difat_entries_per_sec {
                let sid = read_u32_le(sec, idx * 4);
                if sid <= MAXREGSECT && (sid as usize) < total_sectors && seen_fat.insert(sid) {
                    fat_sectors.push(sid);
                }
            }
            cur_difat = read_u32_le(sec, difat_entries_per_sec * 4);
        }

        // 2. Assemble FAT table from FAT sectors.
        let entries_per_fat = sector_size / 4;
        let mut fat: Vec<u32> = Vec::with_capacity(fat_sectors.len() * entries_per_fat);
        for &fsid in &fat_sectors {
            let sec = sector_slice(raw, sector_size, fsid)?;
            for i in 0..entries_per_fat {
                fat.push(read_u32_le(sec, i * 4));
            }
        }

        // 3. Follow Directory chain and parse 128-byte directory entries.
        let dir_sectors = follow_chain(&fat, first_dir_sector, total_sectors)?;
        let mut dir_entries: Vec<RawDirEntry> = Vec::new();
        for &dsid in &dir_sectors {
            let sec = sector_slice(raw, sector_size, dsid)?;
            let count = sector_size / 128;
            for i in 0..count {
                let start = i * 128;
                let mut rec = [0u8; 128];
                rec.copy_from_slice(&sec[start..start + 128]);
                let entry_id = dir_entries.len() as u32;
                dir_entries.push(parse_dir_entry(entry_id, &rec, major_version));
            }
        }

        if dir_entries.is_empty() || dir_entries[0].obj_type != OBJ_TYPE_ROOT {
            return Err(Hwp2xError::InvalidFormat(
                "CFB container missing valid Root Entry (entry 0)".to_string(),
            ));
        }

        // 4. Follow MiniFAT chain if present.
        let (minifat_sectors, minifat) = if first_minifat_sector <= MAXREGSECT
            && num_minifat_sectors > 0
            && (first_minifat_sector as usize) < total_sectors
        {
            let secs = follow_chain(&fat, first_minifat_sector, total_sectors)?;
            let mut mf = Vec::with_capacity(secs.len() * entries_per_fat);
            for &msid in &secs {
                let sec = sector_slice(raw, sector_size, msid)?;
                for i in 0..entries_per_fat {
                    mf.push(read_u32_le(sec, i * 4));
                }
            }
            (secs, mf)
        } else {
            (Vec::new(), Vec::new())
        };

        // 5. Reconstruct Root Entry MiniStream raw buffer (retaining full sector bytes for slack audit).
        let root_start = dir_entries[0].start_sector;
        let mini_stream_declared_size = dir_entries[0].size;
        let (mini_stream_sectors, mini_stream_raw) = if mini_stream_declared_size > 0
            && root_start <= MAXREGSECT
            && (root_start as usize) < total_sectors
        {
            let secs = follow_chain(&fat, root_start, total_sectors)?;
            let mut buf = Vec::with_capacity(secs.len() * sector_size);
            for &sid in &secs {
                buf.extend_from_slice(sector_slice(raw, sector_size, sid)?);
            }
            (secs, buf)
        } else {
            (Vec::new(), Vec::new())
        };

        Ok(Self {
            raw,
            header,
            total_sectors,
            difat_sectors,
            fat_sectors,
            fat,
            minifat_sectors,
            minifat,
            dir_sectors,
            dir_entries,
            mini_stream_sectors,
            mini_stream_raw,
            mini_stream_declared_size,
        })
    }

    /// Traverse the live directory tree starting at Root Entry (`id = 0`), collecting live
    /// storages, live streams, live directory IDs, sector layouts, and reachable sectors.
    fn audit_and_extract(&self) -> Result<(CfbSlackAudit, CfbExtractedTree)> {
        let mut live_dir_ids: BTreeSet<u32> = BTreeSet::new();
        live_dir_ids.insert(0);

        let mut storages: BTreeMap<String, [u8; 16]> = BTreeMap::new();
        let mut streams: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut stream_layouts: Vec<CfbStreamLayoutInfo> = Vec::new();
        let mut reachable_regular_sectors: BTreeSet<u32> = BTreeSet::new();
        let mut reachable_mini_sectors: BTreeSet<u32> = BTreeSet::new();

        // Mark structural metadata sectors as reachable.
        for &s in &self.difat_sectors {
            reachable_regular_sectors.insert(s);
        }
        for &s in &self.fat_sectors {
            reachable_regular_sectors.insert(s);
        }
        for &s in &self.dir_sectors {
            reachable_regular_sectors.insert(s);
        }
        for &s in &self.minifat_sectors {
            reachable_regular_sectors.insert(s);
        }
        for &s in &self.mini_stream_sectors {
            reachable_regular_sectors.insert(s);
        }

        // Collect all live nodes via explicit stack traversal of each storage's sibling BST.
        let mut storage_queue: Vec<(String, u32)> = Vec::new();
        if self.dir_entries[0].child != NOSTREAM {
            storage_queue.push((String::new(), self.dir_entries[0].child));
        }

        let mut stream_tail_slack_nonzero = 0usize;
        let mut mini_tail_slack_nonzero = 0usize;

        while let Some((parent_path, root_child_id)) = storage_queue.pop() {
            let mut bst_stack = vec![root_child_id];
            let mut visited_siblings: BTreeSet<u32> = BTreeSet::new();

            while let Some(eid) = bst_stack.pop() {
                if eid == NOSTREAM || (eid as usize) >= self.dir_entries.len() {
                    continue;
                }
                if !visited_siblings.insert(eid) || !live_dir_ids.insert(eid) {
                    continue;
                }

                let entry = &self.dir_entries[eid as usize];
                if entry.right != NOSTREAM {
                    bst_stack.push(entry.right);
                }
                if entry.left != NOSTREAM {
                    bst_stack.push(entry.left);
                }

                let full_path = if parent_path.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{parent_path}/{}", entry.name)
                };

                match entry.obj_type {
                    OBJ_TYPE_STORAGE => {
                        storages.insert(full_path.clone(), entry.clsid);
                        if entry.child != NOSTREAM {
                            storage_queue.push((full_path, entry.child));
                        }
                    }
                    OBJ_TYPE_STREAM => {
                        let (payload, layout, tail_slack) = self.read_live_stream(
                            &full_path,
                            entry,
                            &mut reachable_regular_sectors,
                            &mut reachable_mini_sectors,
                        )?;
                        if layout.uses_mini_stream {
                            mini_tail_slack_nonzero += tail_slack;
                        } else {
                            stream_tail_slack_nonzero += tail_slack;
                        }
                        stream_layouts.push(layout);
                        streams.insert(full_path, payload);
                    }
                    _ => {}
                }
            }
        }

        // Inspect unreferenced mini-sectors and MiniStream container tail slack.
        let total_mini_sectors = self.mini_stream_raw.len() / self.header.mini_sector_size;
        let declared_mini_sectors =
            (self.mini_stream_declared_size as usize).div_ceil(self.header.mini_sector_size);
        let active_mini_limit = declared_mini_sectors.min(total_mini_sectors);
        for msid in 0..active_mini_limit {
            if !reachable_mini_sectors.contains(&(msid as u32)) {
                let start = msid * self.header.mini_sector_size;
                let end = start + self.header.mini_sector_size;
                mini_tail_slack_nonzero += count_nonzero(&self.mini_stream_raw[start..end]);
            }
        }
        // Check MiniStream container trailing bytes past declared size inside its final 512-byte sector.
        let declared_ms_usize =
            (self.mini_stream_declared_size as usize).min(self.mini_stream_raw.len());
        if declared_ms_usize < self.mini_stream_raw.len() {
            mini_tail_slack_nonzero += count_nonzero(&self.mini_stream_raw[declared_ms_usize..]);
        }

        // Inspect regular sectors for FREESECT slack and unreachable orphan chains.
        let mut free_sectors = 0usize;
        let mut orphan_sectors = 0usize;
        let mut free_sector_nonzero = 0usize;
        let mut orphan_sector_nonzero = 0usize;

        for sid in 0..self.total_sectors {
            let sid_u32 = sid as u32;
            if reachable_regular_sectors.contains(&sid_u32) {
                continue;
            }
            let fat_val = self.fat.get(sid).copied().unwrap_or(FREESECT);
            let sec = sector_slice(self.raw, self.header.sector_size, sid_u32)?;
            let nz = count_nonzero(sec);
            if fat_val == FREESECT {
                free_sectors += 1;
                free_sector_nonzero += nz;
            } else {
                orphan_sectors += 1;
                orphan_sector_nonzero += nz;
            }
        }

        // Inspect deleted / unlinked directory entry slots for forensic residual data.
        let mut deleted_dir_entries = 0usize;
        let mut dir_slack_nonzero = 0usize;
        for entry in &self.dir_entries {
            if live_dir_ids.contains(&entry.id) {
                continue;
            }
            let residual = count_dir_slot_residual_bytes(&entry.raw_bytes);
            if entry.obj_type != OBJ_TYPE_UNALLOCATED || residual > 0 {
                deleted_dir_entries += 1;
                dir_slack_nonzero += residual;
            }
        }

        stream_layouts.sort_by(|a, b| a.path.cmp(&b.path));
        let fragmented_streams = stream_layouts.iter().filter(|s| !s.is_contiguous).count();
        let total_discontinuities: usize = stream_layouts.iter().map(|s| s.discontinuities).sum();
        let total_stream_hops: usize = stream_layouts
            .iter()
            .map(|s| s.sector_count.saturating_sub(1))
            .sum();
        let fragmentation_ratio = if total_stream_hops == 0 {
            0.0
        } else {
            total_discontinuities as f64 / total_stream_hops as f64
        };

        let total_leaked_slack = free_sector_nonzero
            + orphan_sector_nonzero
            + stream_tail_slack_nonzero
            + mini_tail_slack_nonzero
            + dir_slack_nonzero;

        let audit = CfbSlackAudit {
            header: self.header.clone(),
            total_file_bytes: self.raw.len(),
            total_sectors: self.total_sectors,
            allocated_sectors: reachable_regular_sectors.len(),
            free_sectors,
            orphan_sectors,
            live_storages: storages.len(),
            live_streams: streams.len(),
            deleted_dir_entries,
            free_sector_nonzero_bytes: free_sector_nonzero,
            orphan_sector_nonzero_bytes: orphan_sector_nonzero,
            stream_tail_slack_nonzero_bytes: stream_tail_slack_nonzero,
            mini_stream_tail_slack_nonzero_bytes: mini_tail_slack_nonzero,
            dir_slack_nonzero_bytes: dir_slack_nonzero,
            total_leaked_slack_bytes: total_leaked_slack,
            fragmented_streams,
            total_discontinuities,
            fragmentation_ratio,
            stream_layouts,
        };

        let tree = CfbExtractedTree {
            root_clsid: self.dir_entries[0].clsid,
            storages,
            streams,
        };

        Ok((audit, tree))
    }

    fn read_live_stream(
        &self,
        path: &str,
        entry: &RawDirEntry,
        reachable_regular: &mut BTreeSet<u32>,
        reachable_mini: &mut BTreeSet<u32>,
    ) -> Result<(Vec<u8>, CfbStreamLayoutInfo, usize)> {
        let size = entry.size as usize;
        if size == 0 || entry.start_sector == ENDOFCHAIN || entry.start_sector == FREESECT {
            return Ok((
                Vec::new(),
                CfbStreamLayoutInfo {
                    path: path.to_string(),
                    byte_size: 0,
                    uses_mini_stream: false,
                    start_sector: entry.start_sector,
                    sector_count: 0,
                    discontinuities: 0,
                    is_contiguous: true,
                    tail_slack_nonzero_bytes: 0,
                },
                0,
            ));
        }

        let uses_mini = entry.size < u64::from(self.header.mini_cutoff);
        if uses_mini {
            let max_mini = self.mini_stream_raw.len() / self.header.mini_sector_size;
            let chain = follow_chain(&self.minifat, entry.start_sector, max_mini)?;
            let needed = size.div_ceil(self.header.mini_sector_size);
            let mut payload = Vec::with_capacity(size);
            let mut tail_slack = 0usize;

            for (idx, &msid) in chain.iter().enumerate() {
                reachable_mini.insert(msid);
                let start = (msid as usize) * self.header.mini_sector_size;
                let end = start + self.header.mini_sector_size;
                if end > self.mini_stream_raw.len() {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "CFB mini-sector {msid} out of bounds for stream '{path}'"
                    )));
                }
                let block = &self.mini_stream_raw[start..end];
                if payload.len() < size {
                    let take = (size - payload.len()).min(self.header.mini_sector_size);
                    payload.extend_from_slice(&block[..take]);
                    if take < self.header.mini_sector_size {
                        tail_slack += count_nonzero(&block[take..]);
                    }
                } else if idx >= needed {
                    // Extra over-allocated mini-sectors attached to chain count as tail slack.
                    tail_slack += count_nonzero(block);
                }
            }

            if payload.len() < size {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "CFB mini-stream '{path}' truncated ({} < {size} bytes)",
                    payload.len()
                )));
            }

            let disc = count_chain_discontinuities(&chain);
            let layout = CfbStreamLayoutInfo {
                path: path.to_string(),
                byte_size: entry.size,
                uses_mini_stream: true,
                start_sector: entry.start_sector,
                sector_count: chain.len(),
                discontinuities: disc,
                is_contiguous: disc == 0,
                tail_slack_nonzero_bytes: tail_slack,
            };
            Ok((payload, layout, tail_slack))
        } else {
            let chain = follow_chain(&self.fat, entry.start_sector, self.total_sectors)?;
            let needed = size.div_ceil(self.header.sector_size);
            let mut payload = Vec::with_capacity(size);
            let mut tail_slack = 0usize;

            for (idx, &sid) in chain.iter().enumerate() {
                reachable_regular.insert(sid);
                let sec = sector_slice(self.raw, self.header.sector_size, sid)?;
                if payload.len() < size {
                    let take = (size - payload.len()).min(self.header.sector_size);
                    payload.extend_from_slice(&sec[..take]);
                    if take < self.header.sector_size {
                        tail_slack += count_nonzero(&sec[take..]);
                    }
                } else if idx >= needed {
                    tail_slack += count_nonzero(sec);
                }
            }

            if payload.len() < size {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "CFB regular stream '{path}' truncated ({} < {size} bytes)",
                    payload.len()
                )));
            }

            let disc = count_chain_discontinuities(&chain);
            let layout = CfbStreamLayoutInfo {
                path: path.to_string(),
                byte_size: entry.size,
                uses_mini_stream: false,
                start_sector: entry.start_sector,
                sector_count: chain.len(),
                discontinuities: disc,
                is_contiguous: disc == 0,
                tail_slack_nonzero_bytes: tail_slack,
            };
            Ok((payload, layout, tail_slack))
        }
    }
}

fn sector_slice(raw: &[u8], sector_size: usize, sid: u32) -> Result<&[u8]> {
    let start = (sid as usize)
        .checked_add(1)
        .and_then(|v| v.checked_mul(sector_size))
        .ok_or_else(|| Hwp2xError::InvalidFormat(format!("CFB sector {sid} offset overflow")))?;
    let end = start
        .checked_add(sector_size)
        .ok_or_else(|| Hwp2xError::InvalidFormat(format!("CFB sector {sid} end overflow")))?;
    if end > raw.len() {
        return Err(Hwp2xError::InvalidFormat(format!(
            "CFB sector {sid} exceeds file size ({end} > {})",
            raw.len()
        )));
    }
    Ok(&raw[start..end])
}

fn follow_chain(table: &[u32], start: u32, max_sector_count: usize) -> Result<Vec<u32>> {
    let mut chain = Vec::new();
    let mut seen: BTreeSet<u32> = BTreeSet::new();
    let mut cur = start;

    while cur <= MAXREGSECT {
        if (cur as usize) >= max_sector_count {
            return Err(Hwp2xError::InvalidFormat(format!(
                "CFB sector chain references out-of-range sector {cur} (max {max_sector_count})"
            )));
        }
        if !seen.insert(cur) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "CFB sector chain cycle detected at sector {cur}"
            )));
        }
        chain.push(cur);
        cur = table.get(cur as usize).copied().unwrap_or(ENDOFCHAIN);
        if cur == ENDOFCHAIN || cur == FREESECT {
            break;
        }
    }
    Ok(chain)
}

fn parse_dir_entry(id: u32, rec: &[u8; 128], major_version: u16) -> RawDirEntry {
    let name_len = (read_u16_le(rec, 64) as usize).min(64);
    let u16_count = name_len / 2;
    let mut code_units = Vec::with_capacity(u16_count);
    for i in 0..u16_count {
        let cu = read_u16_le(rec, i * 2);
        if cu == 0 {
            break;
        }
        code_units.push(cu);
    }
    let name = String::from_utf16_lossy(&code_units);
    let obj_type = rec[66];
    let left = read_u32_le(rec, 68);
    let right = read_u32_le(rec, 72);
    let child = read_u32_le(rec, 76);
    let mut clsid = [0u8; 16];
    clsid.copy_from_slice(&rec[80..96]);
    let start_sector = read_u32_le(rec, 116);
    let size = if major_version >= 4 {
        u64::from_le_bytes([
            rec[120], rec[121], rec[122], rec[123], rec[124], rec[125], rec[126], rec[127],
        ])
    } else {
        u64::from(read_u32_le(rec, 120))
    };

    RawDirEntry {
        id,
        name,
        obj_type,
        left,
        right,
        child,
        clsid,
        start_sector,
        size,
        raw_bytes: *rec,
    }
}

/// Count non-zero bytes in an unused/deleted 128-byte directory entry slot, ignoring the standard
/// `NOSTREAM` (`0xFFFFFFFF`) sentinel in the sibling/child pointer bytes `68..80`.
fn count_dir_slot_residual_bytes(rec: &[u8; 128]) -> usize {
    let mut count = 0usize;
    for (idx, &b) in rec.iter().enumerate() {
        if (68..80).contains(&idx) {
            if b != 0x00 && b != 0xFF {
                count += 1;
            }
        } else if b != 0 {
            count += 1;
        }
    }
    count
}

fn count_chain_discontinuities(chain: &[u32]) -> usize {
    chain
        .windows(2)
        .filter(|w| w[1] != w[0].saturating_add(1))
        .count()
}

#[inline]
fn count_nonzero(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b != 0).count()
}

// ── Public Audit & Defragment / Compactor API ───────────────────────────────

/// Inspect a raw HWP 5.0 / MS-CFB container for freed sectors, orphan chains, deleted directory
/// entries, non-zero tail slack bytes, and stream sector fragmentation.
pub fn inspect_cfb_slack(cfb_bytes: &[u8]) -> Result<CfbSlackAudit> {
    let parsed = ParsedRawCfb::parse(cfb_bytes)?;
    let (audit, _) = parsed.audit_and_extract()?;
    Ok(audit)
}

/// Extract the clean live storage & stream hierarchy from a raw MS-CFB container.
pub fn extract_live_cfb_streams(cfb_bytes: &[u8]) -> Result<CfbExtractedTree> {
    let parsed = ParsedRawCfb::parse(cfb_bytes)?;
    let (_, tree) = parsed.audit_and_extract()?;
    Ok(tree)
}

/// Compact and defragment an HWP 5.0 / MS-CFB container with default options (`mini_cutoff = 4096`,
/// full slack scrubbing, contiguous sector packing, canonical HWP 5.0 stream ordering, and SHA-256
/// stream parity verification).
pub fn defragment_cfb(cfb_bytes: &[u8]) -> Result<CfbDefragOutput> {
    defragment_cfb_with_options(cfb_bytes, &CfbDefragOptions::default())
}

/// Compact and defragment an HWP 5.0 / MS-CFB container using explicit [`CfbDefragOptions`].
pub fn defragment_cfb_with_options(
    cfb_bytes: &[u8],
    opts: &CfbDefragOptions,
) -> Result<CfbDefragOutput> {
    let input_sha256 = hex_encode(&sha256_digest(cfb_bytes));
    let parsed = ParsedRawCfb::parse(cfb_bytes)?;
    let (audit_before, tree) = parsed.audit_and_extract()?;

    let compacted_bytes = emit_compacted_cfb_v3(&tree, opts)?;
    let output_sha256 = hex_encode(&sha256_digest(&compacted_bytes));

    let reparsed = ParsedRawCfb::parse(&compacted_bytes)?;
    let (audit_after, reparsed_tree) = reparsed.audit_and_extract()?;

    let mut stream_parity_verified = false;
    if opts.verify_stream_parity {
        if tree.streams.len() != reparsed_tree.streams.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "CFB compaction stream count mismatch: input {} vs output {}",
                tree.streams.len(),
                reparsed_tree.streams.len()
            )));
        }
        for (path, orig_bytes) in &tree.streams {
            let Some(new_bytes) = reparsed_tree.streams.get(path) else {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "CFB compaction lost live stream '{path}'"
                )));
            };
            if sha256_digest(orig_bytes) != sha256_digest(new_bytes) {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "CFB compaction SHA-256 parity mismatch on stream '{path}'"
                )));
            }
        }
        stream_parity_verified = true;
    }

    let mini_cutoff = opts.mini_cutoff.max(64);
    let mini_stream_count = tree
        .streams
        .values()
        .filter(|d| !d.is_empty() && (d.len() as u64) < u64::from(mini_cutoff))
        .count();
    let regular_stream_count = tree
        .streams
        .values()
        .filter(|d| (d.len() as u64) >= u64::from(mini_cutoff))
        .count();

    let leaked_scrubbed = audit_before
        .total_leaked_slack_bytes
        .saturating_sub(audit_after.total_leaked_slack_bytes);

    let report = CfbDefragReport {
        input_bytes: cfb_bytes.len(),
        output_bytes: compacted_bytes.len(),
        bytes_reclaimed: cfb_bytes.len() as isize - compacted_bytes.len() as isize,
        live_streams: audit_after.live_streams,
        live_storages: audit_after.live_storages,
        deleted_entries_purged: audit_before
            .deleted_dir_entries
            .saturating_sub(audit_after.deleted_dir_entries),
        free_sectors_removed: audit_before
            .free_sectors
            .saturating_sub(audit_after.free_sectors),
        orphan_sectors_removed: audit_before
            .orphan_sectors
            .saturating_sub(audit_after.orphan_sectors),
        leaked_slack_bytes_scrubbed: leaked_scrubbed,
        input_fragmented_streams: audit_before.fragmented_streams,
        output_fragmented_streams: audit_after.fragmented_streams,
        all_streams_contiguous: audit_after.fragmented_streams == 0
            && audit_after.total_discontinuities == 0,
        mini_stream_count,
        regular_stream_count,
        mini_cutoff_used: mini_cutoff,
        input_sha256,
        output_sha256,
        stream_parity_verified,
        audit_before,
        audit_after,
    };

    Ok(CfbDefragOutput {
        bytes: compacted_bytes,
        report,
    })
}

/// Verify that a raw MS-CFB container has zero leaked slack bytes, zero free/orphan sectors,
/// zero deleted directory entries, and 100% contiguous sector chains for every stream.
pub fn verify_cfb_contiguous_and_clean(cfb_bytes: &[u8]) -> Result<bool> {
    let audit = inspect_cfb_slack(cfb_bytes)?;
    Ok(audit.total_leaked_slack_bytes == 0
        && audit.free_sectors == 0
        && audit.orphan_sectors == 0
        && audit.deleted_dir_entries == 0
        && audit.fragmented_streams == 0
        && audit.total_discontinuities == 0)
}

// ── Clean-Room Contiguous MS-CFB v3 Emitter ─────────────────────────────────

#[derive(Default)]
struct CompactDirNode {
    name: String,
    full_path: String,
    is_storage: bool,
    is_root: bool,
    clsid: [u8; 16],
    data: Vec<u8>,
    children: BTreeMap<String, CompactDirNode>,
}

/// Emit a clean, zero-slack, contiguous-sector MS-CFB v3 container from [`CfbExtractedTree`].
pub fn emit_compacted_cfb_v3(tree: &CfbExtractedTree, opts: &CfbDefragOptions) -> Result<Vec<u8>> {
    let mini_cutoff = opts.mini_cutoff.max(64) as usize;
    let mut root = CompactDirNode {
        name: "Root Entry".to_string(),
        full_path: String::new(),
        is_storage: true,
        is_root: true,
        clsid: if opts.preserve_root_clsid {
            tree.root_clsid
        } else {
            [0u8; 16]
        },
        data: Vec::new(),
        children: BTreeMap::new(),
    };

    // 1. Insert all explicit storages (including empty storages and their CLSIDs).
    for (path, clsid) in &tree.storages {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let mut cur = &mut root;
        let mut acc = String::new();
        for (i, part) in parts.iter().enumerate() {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(part);
            let is_leaf = i + 1 == parts.len();
            cur = cur
                .children
                .entry((*part).to_string())
                .or_insert_with(|| CompactDirNode {
                    name: (*part).to_string(),
                    full_path: acc.clone(),
                    is_storage: true,
                    is_root: false,
                    clsid: [0u8; 16],
                    data: Vec::new(),
                    children: BTreeMap::new(),
                });
            if is_leaf && opts.preserve_storage_clsids {
                cur.clsid = *clsid;
            }
        }
    }

    // 2. Insert all live streams.
    for (path, data) in &tree.streams {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut cur = &mut root;
        let mut acc = String::new();
        for part in &parts[..parts.len() - 1] {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(part);
            cur = cur
                .children
                .entry((*part).to_string())
                .or_insert_with(|| CompactDirNode {
                    name: (*part).to_string(),
                    full_path: acc.clone(),
                    is_storage: true,
                    is_root: false,
                    clsid: [0u8; 16],
                    data: Vec::new(),
                    children: BTreeMap::new(),
                });
        }
        let leaf = parts[parts.len() - 1];
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(leaf);
        cur.children.insert(
            leaf.to_string(),
            CompactDirNode {
                name: leaf.to_string(),
                full_path: acc,
                is_storage: false,
                is_root: false,
                clsid: [0u8; 16],
                data: data.clone(),
                children: BTreeMap::new(),
            },
        );
    }

    // 3. Flatten into directory table with valid MS-CFB UTF-16 balanced BSTs.
    struct FlatEntry {
        name: String,
        full_path: String,
        obj_type: u8,
        clsid: [u8; 16],
        left: u32,
        right: u32,
        child: u32,
        start_sector: u32,
        size: u32,
        data: Vec<u8>,
    }

    fn flatten(node: &CompactDirNode, out: &mut Vec<FlatEntry>) -> u32 {
        let my_id = out.len() as u32;
        let obj_type = if node.is_root {
            OBJ_TYPE_ROOT
        } else if node.is_storage {
            OBJ_TYPE_STORAGE
        } else {
            OBJ_TYPE_STREAM
        };
        out.push(FlatEntry {
            name: node.name.clone(),
            full_path: node.full_path.clone(),
            obj_type,
            clsid: node.clsid,
            left: NOSTREAM,
            right: NOSTREAM,
            child: NOSTREAM,
            start_sector: if node.is_storage { 0 } else { ENDOFCHAIN },
            size: node.data.len() as u32,
            data: node.data.clone(),
        });

        if !node.children.is_empty() {
            let mut kids: Vec<&CompactDirNode> = node.children.values().collect();
            kids.sort_by(|a, b| cfb_name_cmp(&a.name, &b.name));
            let kid_ids: Vec<u32> = kids.iter().map(|c| flatten(c, out)).collect();
            let root_kid = build_balanced_bst(&kid_ids, out);
            out[my_id as usize].child = root_kid;
        }
        my_id
    }

    fn build_balanced_bst(ids: &[u32], entries: &mut [FlatEntry]) -> u32 {
        if ids.is_empty() {
            return NOSTREAM;
        }
        let mid = ids.len() / 2;
        let id = ids[mid];
        let left = build_balanced_bst(&ids[..mid], entries);
        let right = build_balanced_bst(&ids[mid + 1..], entries);
        entries[id as usize].left = left;
        entries[id as usize].right = right;
        id
    }

    let mut entries: Vec<FlatEntry> = Vec::new();
    flatten(&root, &mut entries);

    // 4. Determine canonical stream sector allocation order (independent of BST sibling order!).
    let mut alloc_order: Vec<usize> = (1..entries.len())
        .filter(|&idx| entries[idx].obj_type == OBJ_TYPE_STREAM && !entries[idx].data.is_empty())
        .collect();
    if opts.canonical_hwp5_order {
        alloc_order.sort_by(|&a, &b| {
            canonical_hwp5_stream_cmp(&entries[a].full_path, &entries[b].full_path)
        });
    } else {
        alloc_order.sort_by(|&a, &b| entries[a].full_path.cmp(&entries[b].full_path));
    }

    let mut sectors: Vec<[u8; CFB_V3_SECTOR_SIZE]> = Vec::new();
    let mut fat: Vec<u32> = Vec::new();
    let mut mini_stream: Vec<u8> = Vec::new();
    let mut mini_fat: Vec<u32> = Vec::new();

    let alloc_regular =
        |data: &[u8], sectors: &mut Vec<[u8; CFB_V3_SECTOR_SIZE]>, fat: &mut Vec<u32>| -> u32 {
            if data.is_empty() {
                return ENDOFCHAIN;
            }
            let first = sectors.len() as u32;
            let num = data.len().div_ceil(CFB_V3_SECTOR_SIZE);
            for i in 0..num {
                let mut sec = [0u8; CFB_V3_SECTOR_SIZE];
                let start = i * CFB_V3_SECTOR_SIZE;
                let end = (start + CFB_V3_SECTOR_SIZE).min(data.len());
                sec[..end - start].copy_from_slice(&data[start..end]);
                sectors.push(sec);
                fat.push(if i + 1 < num {
                    first + (i as u32) + 1
                } else {
                    ENDOFCHAIN
                });
            }
            first
        };

    // 5. Pack every live stream contiguously into either MiniStream (< mini_cutoff) or regular FAT.
    for idx in alloc_order {
        let data_len = entries[idx].data.len();
        if data_len < mini_cutoff {
            let first_mini = mini_fat.len() as u32;
            let num_mini = data_len.div_ceil(CFB_MINI_SECTOR_SIZE);
            for i in 0..num_mini {
                let start = i * CFB_MINI_SECTOR_SIZE;
                let end = (start + CFB_MINI_SECTOR_SIZE).min(data_len);
                let mut block = [0u8; CFB_MINI_SECTOR_SIZE];
                block[..end - start].copy_from_slice(&entries[idx].data[start..end]);
                mini_stream.extend_from_slice(&block);
                mini_fat.push(if i + 1 < num_mini {
                    first_mini + (i as u32) + 1
                } else {
                    ENDOFCHAIN
                });
            }
            entries[idx].start_sector = first_mini;
        } else {
            entries[idx].start_sector = alloc_regular(&entries[idx].data, &mut sectors, &mut fat);
        }
    }

    // 6. Write MiniStream contiguously and update Root Entry.
    if !mini_stream.is_empty() {
        let ms_start = alloc_regular(&mini_stream, &mut sectors, &mut fat);
        entries[0].start_sector = ms_start;
        entries[0].size = mini_stream.len() as u32;
    } else {
        entries[0].start_sector = ENDOFCHAIN;
        entries[0].size = 0;
    }

    // 7. Write MiniFAT sectors contiguously if present.
    let (minifat_start, num_minifat) = if !mini_fat.is_empty() {
        let mut mf_bytes = Vec::with_capacity(mini_fat.len() * 4);
        for &v in &mini_fat {
            mf_bytes.extend_from_slice(&v.to_le_bytes());
        }
        while !mf_bytes.len().is_multiple_of(CFB_V3_SECTOR_SIZE) {
            mf_bytes.extend_from_slice(&FREESECT.to_le_bytes());
        }
        let num = (mf_bytes.len() / CFB_V3_SECTOR_SIZE) as u32;
        let start = alloc_regular(&mf_bytes, &mut sectors, &mut fat);
        (start, num)
    } else {
        (ENDOFCHAIN, 0u32)
    };

    // 8. Write Directory sectors contiguously (zeroed unused slots, zeroed timestamps).
    let mut dir_bytes = Vec::with_capacity(entries.len() * 128);
    for e in &entries {
        let mut rec = [0u8; 128];
        let name_u16: Vec<u16> = e.name.encode_utf16().take(31).collect();
        for (i, &cu) in name_u16.iter().enumerate() {
            rec[i * 2..i * 2 + 2].copy_from_slice(&cu.to_le_bytes());
        }
        let name_byte_len = ((name_u16.len() + 1) * 2) as u16;
        rec[64..66].copy_from_slice(&name_byte_len.to_le_bytes());
        rec[66] = e.obj_type;
        rec[67] = 1; // Black RB-tree node color
        rec[68..72].copy_from_slice(&e.left.to_le_bytes());
        rec[72..76].copy_from_slice(&e.right.to_le_bytes());
        rec[76..80].copy_from_slice(&e.child.to_le_bytes());
        rec[80..96].copy_from_slice(&e.clsid);
        // Bytes 96..116: state_bits, creation_time, modified_time left zero for determinism.
        let _ = opts.zero_timestamps;
        rec[116..120].copy_from_slice(&e.start_sector.to_le_bytes());
        rec[120..124].copy_from_slice(&e.size.to_le_bytes());
        dir_bytes.extend_from_slice(&rec);
    }
    while !dir_bytes.len().is_multiple_of(CFB_V3_SECTOR_SIZE) {
        let mut empty = [0u8; 128];
        empty[68..72].copy_from_slice(&NOSTREAM.to_le_bytes());
        empty[72..76].copy_from_slice(&NOSTREAM.to_le_bytes());
        empty[76..80].copy_from_slice(&NOSTREAM.to_le_bytes());
        dir_bytes.extend_from_slice(&empty);
    }
    let dir_start = alloc_regular(&dir_bytes, &mut sectors, &mut fat);

    // 9. Solve fixed-point FAT & DIFAT sector counts and emit them contiguously.
    let entries_per_fat = CFB_V3_SECTOR_SIZE / 4; // 128
    let mut num_fat = 1usize;
    let mut num_difat = 0usize;
    loop {
        let needed_difat = if num_fat > 109 {
            (num_fat - 109).div_ceil(127)
        } else {
            0
        };
        let needed_fat = (fat.len() + num_fat + needed_difat)
            .div_ceil(entries_per_fat)
            .max(1);
        if needed_fat == num_fat && needed_difat == num_difat {
            break;
        }
        num_fat = needed_fat;
        num_difat = needed_difat;
    }

    let fat_start = sectors.len() as u32;
    fat.extend(std::iter::repeat_n(FATSECT, num_fat));
    let difat_start = if num_difat > 0 {
        let start = fat.len() as u32;
        fat.extend(std::iter::repeat_n(DIFSECT, num_difat));
        start
    } else {
        ENDOFCHAIN
    };
    while fat.len() < num_fat * entries_per_fat {
        fat.push(FREESECT);
    }

    for fi in 0..num_fat {
        let mut sec = [0u8; CFB_V3_SECTOR_SIZE];
        for j in 0..entries_per_fat {
            let v = fat[fi * entries_per_fat + j];
            sec[j * 4..j * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        sectors.push(sec);
    }

    for di in 0..num_difat {
        let mut sec = [0u8; CFB_V3_SECTOR_SIZE];
        for slot in 0..127 {
            let fat_idx = 109 + di * 127 + slot;
            let v = if fat_idx < num_fat {
                fat_start + fat_idx as u32
            } else {
                FREESECT
            };
            sec[slot * 4..slot * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let next_difat = if di + 1 < num_difat {
            difat_start + (di as u32) + 1
        } else {
            ENDOFCHAIN
        };
        sec[127 * 4..128 * 4].copy_from_slice(&next_difat.to_le_bytes());
        sectors.push(sec);
    }

    // 10. Emit 512-byte MS-CFB v3 Header.
    let mut hdr = [0u8; CFB_V3_SECTOR_SIZE];
    hdr[0..8].copy_from_slice(&CFB_MAGIC);
    hdr[24..26].copy_from_slice(&0x003Eu16.to_le_bytes());
    hdr[26..28].copy_from_slice(&0x0003u16.to_le_bytes());
    hdr[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
    hdr[30..32].copy_from_slice(&9u16.to_le_bytes());
    hdr[32..34].copy_from_slice(&6u16.to_le_bytes());
    hdr[44..48].copy_from_slice(&(num_fat as u32).to_le_bytes());
    hdr[48..52].copy_from_slice(&dir_start.to_le_bytes());
    hdr[56..60].copy_from_slice(&(mini_cutoff as u32).to_le_bytes());
    hdr[60..64].copy_from_slice(&minifat_start.to_le_bytes());
    hdr[64..68].copy_from_slice(&num_minifat.to_le_bytes());
    hdr[68..72].copy_from_slice(&difat_start.to_le_bytes());
    hdr[72..76].copy_from_slice(&(num_difat as u32).to_le_bytes());

    for slot in 0..109 {
        let v = if slot < num_fat {
            fat_start + slot as u32
        } else {
            FREESECT
        };
        hdr[76 + slot * 4..80 + slot * 4].copy_from_slice(&v.to_le_bytes());
    }

    let mut out = Vec::with_capacity((1 + sectors.len()) * CFB_V3_SECTOR_SIZE);
    out.extend_from_slice(&hdr);
    for sec in sectors {
        out.extend_from_slice(&sec);
    }
    Ok(out)
}

/// Official MS-CFB directory BST comparator (shorter UTF-16 length first, then uppercase code units).
fn cfb_name_cmp(a: &str, b: &str) -> Ordering {
    let ua: Vec<u16> = a.to_uppercase().encode_utf16().collect();
    let ub: Vec<u16> = b.to_uppercase().encode_utf16().collect();
    ua.len().cmp(&ub.len()).then_with(|| ua.cmp(&ub))
}

/// Canonical HWP 5.0 stream sector-allocation ordering for optimal sequential read locality.
fn canonical_hwp5_stream_cmp(a: &str, b: &str) -> Ordering {
    hwp5_stream_rank(a)
        .cmp(&hwp5_stream_rank(b))
        .then_with(|| a.cmp(b))
}

fn hwp5_stream_rank(path: &str) -> (u8, u32) {
    if path == "FileHeader" {
        return (0, 0);
    }
    if path == "DocInfo" {
        return (1, 0);
    }
    if let Some(rest) = path.strip_prefix("BodyText/Section")
        && let Ok(n) = rest.parse::<u32>()
    {
        return (2, n);
    }
    if let Some(rest) = path.strip_prefix("ViewText/Section")
        && let Ok(n) = rest.parse::<u32>()
    {
        return (3, n);
    }
    if path.starts_with("BinData/") {
        return (4, 0);
    }
    if path == "PrvText" {
        return (5, 0);
    }
    if path == "PrvImage" {
        return (5, 1);
    }
    if path == "\x05HwpSummaryInformation" {
        return (6, 0);
    }
    if path.starts_with("DocOptions/") {
        return (7, 0);
    }
    if path.starts_with("Scripts/") {
        return (8, 0);
    }
    (9, 0)
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}
