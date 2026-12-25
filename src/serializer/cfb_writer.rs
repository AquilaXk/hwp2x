//! Clean-room deterministic MS-CFB v3 (OLE2 Compound File Binary) writer.
//!
//! Avoids OS clock calls (`SystemTime::now`) so HWP 5.0 serialization works identically
//! on native platforms and `wasm32-unknown-unknown` with 100% byte reproducibility.

use crate::error::Result;
use std::collections::BTreeMap;

const SECTOR_SIZE: usize = 512;
const MINI_SECTOR_SIZE: usize = 64;
const MINI_CUTOFF: usize = 4096;

const FREESECT: u32 = 0xFFFF_FFFF;
const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
const FATSECT: u32 = 0xFFFF_FFFD;
const NOSTREAM: u32 = 0xFFFF_FFFF;

#[derive(Default)]
struct DirNode {
    name: String,
    is_storage: bool,
    is_root: bool,
    data: Vec<u8>,
    children: BTreeMap<String, DirNode>,
}

/// Deterministic MS-CFB v3 container builder supporting storages and arbitrary stream sizes.
pub struct CleanCfbWriter {
    root: DirNode,
    root_clsid: [u8; 16],
}

impl Default for CleanCfbWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl CleanCfbWriter {
    pub fn new() -> Self {
        Self {
            root: DirNode {
                name: "Root Entry".to_string(),
                is_storage: true,
                is_root: true,
                data: Vec::new(),
                children: BTreeMap::new(),
            },
            root_clsid: [0u8; 16],
        }
    }

    /// Set the 16-byte Root Entry CLSID (useful for nested OLE CFB containers).
    pub fn set_root_clsid(&mut self, clsid: [u8; 16]) {
        self.root_clsid = clsid;
    }

    pub fn create_storage(&mut self, path: &str) {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let mut cur = &mut self.root;
        for part in parts {
            cur = cur
                .children
                .entry(part.to_string())
                .or_insert_with(|| DirNode {
                    name: part.to_string(),
                    is_storage: true,
                    is_root: false,
                    data: Vec::new(),
                    children: BTreeMap::new(),
                });
        }
    }

    pub fn write_stream(&mut self, path: &str, data: Vec<u8>) {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            return;
        }
        let mut cur = &mut self.root;
        for part in &parts[..parts.len() - 1] {
            cur = cur
                .children
                .entry((*part).to_string())
                .or_insert_with(|| DirNode {
                    name: (*part).to_string(),
                    is_storage: true,
                    is_root: false,
                    data: Vec::new(),
                    children: BTreeMap::new(),
                });
        }
        let leaf = parts[parts.len() - 1];
        cur.children.insert(
            leaf.to_string(),
            DirNode {
                name: leaf.to_string(),
                is_storage: false,
                is_root: false,
                data,
                children: BTreeMap::new(),
            },
        );
    }

    pub fn finish(self) -> Result<Vec<u8>> {
        struct FlatEntry {
            name: String,
            obj_type: u8,
            left: u32,
            right: u32,
            child: u32,
            start_sector: u32,
            size: u32,
            data: Vec<u8>,
        }

        let mut entries: Vec<FlatEntry> = Vec::new();

        fn flatten(node: &DirNode, entries: &mut Vec<FlatEntry>) -> u32 {
            let my_id = entries.len() as u32;
            let obj_type = if node.is_root {
                5
            } else if node.is_storage {
                1
            } else {
                2
            };
            entries.push(FlatEntry {
                name: node.name.clone(),
                obj_type,
                left: NOSTREAM,
                right: NOSTREAM,
                child: NOSTREAM,
                start_sector: if node.is_storage { 0 } else { ENDOFCHAIN },
                size: node.data.len() as u32,
                data: node.data.clone(),
            });

            if !node.children.is_empty() {
                // MS-CFB directory BST ordering: shorter name first, then uppercase UTF-16 code units.
                let mut child_nodes: Vec<&DirNode> = node.children.values().collect();
                child_nodes.sort_by(|a, b| cfb_name_cmp(&a.name, &b.name));
                let child_ids: Vec<u32> = child_nodes.iter().map(|c| flatten(c, entries)).collect();
                let root_child = build_balanced_bst(&child_ids, entries);
                entries[my_id as usize].child = root_child;
            }
            my_id
        }

        fn build_balanced_bst(ids: &[u32], entries: &mut [FlatEntry]) -> u32 {
            if ids.is_empty() {
                return NOSTREAM;
            }
            let mid = ids.len() / 2;
            let node_id = ids[mid];
            let left = build_balanced_bst(&ids[..mid], entries);
            let right = build_balanced_bst(&ids[mid + 1..], entries);
            entries[node_id as usize].left = left;
            entries[node_id as usize].right = right;
            node_id
        }

        flatten(&self.root, &mut entries);

        let mut sectors: Vec<[u8; SECTOR_SIZE]> = Vec::new();
        let mut fat: Vec<u32> = Vec::new();
        let mut mini_stream: Vec<u8> = Vec::new();
        let mut mini_fat: Vec<u32> = Vec::new();

        let alloc_regular =
            |data: &[u8], sectors: &mut Vec<[u8; SECTOR_SIZE]>, fat: &mut Vec<u32>| -> u32 {
                if data.is_empty() {
                    return ENDOFCHAIN;
                }
                let first = sectors.len() as u32;
                let num = data.len().div_ceil(SECTOR_SIZE);
                for i in 0..num {
                    let mut sec = [0u8; SECTOR_SIZE];
                    let start = i * SECTOR_SIZE;
                    let end = (start + SECTOR_SIZE).min(data.len());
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

        // 1. Allocate stream payloads (mini-stream for < 4096 bytes, regular FAT for >= 4096 bytes)
        for entry in entries.iter_mut().skip(1) {
            if entry.obj_type != 2 || entry.data.is_empty() {
                continue;
            }
            if entry.data.len() < MINI_CUTOFF {
                let first_mini = mini_fat.len() as u32;
                let num_mini = entry.data.len().div_ceil(MINI_SECTOR_SIZE);
                for i in 0..num_mini {
                    let start = i * MINI_SECTOR_SIZE;
                    let end = (start + MINI_SECTOR_SIZE).min(entry.data.len());
                    let mut block = [0u8; MINI_SECTOR_SIZE];
                    block[..end - start].copy_from_slice(&entry.data[start..end]);
                    mini_stream.extend_from_slice(&block);
                    mini_fat.push(if i + 1 < num_mini {
                        first_mini + (i as u32) + 1
                    } else {
                        ENDOFCHAIN
                    });
                }
                entry.start_sector = first_mini;
            } else {
                entry.start_sector = alloc_regular(&entry.data, &mut sectors, &mut fat);
            }
        }

        // 2. Write mini-stream into regular sectors and link Root Entry
        if !mini_stream.is_empty() {
            let ms_start = alloc_regular(&mini_stream, &mut sectors, &mut fat);
            entries[0].start_sector = ms_start;
            entries[0].size = mini_stream.len() as u32;
        } else {
            entries[0].start_sector = ENDOFCHAIN;
            entries[0].size = 0;
        }

        // 3. Write Mini-FAT sectors if present
        let (minifat_start, num_minifat) = if !mini_fat.is_empty() {
            let mut mf_bytes = Vec::with_capacity(mini_fat.len() * 4);
            for &v in &mini_fat {
                mf_bytes.extend_from_slice(&v.to_le_bytes());
            }
            while mf_bytes.len() % SECTOR_SIZE != 0 {
                mf_bytes.extend_from_slice(&FREESECT.to_le_bytes());
            }
            let num = (mf_bytes.len() / SECTOR_SIZE) as u32;
            let start = alloc_regular(&mf_bytes, &mut sectors, &mut fat);
            (start, num)
        } else {
            (ENDOFCHAIN, 0u32)
        };

        // 4. Write Directory sectors (4 entries of 128 bytes per 512-byte sector)
        let mut dir_bytes = Vec::new();
        for (entry_idx, e) in entries.iter().enumerate() {
            let mut rec = [0u8; 128];
            let name_u16: Vec<u16> = e.name.encode_utf16().take(31).collect();
            for (idx, u) in name_u16.iter().enumerate() {
                rec[idx * 2..idx * 2 + 2].copy_from_slice(&u.to_le_bytes());
            }
            let name_byte_len = ((name_u16.len() + 1) * 2) as u16;
            rec[64..66].copy_from_slice(&name_byte_len.to_le_bytes());
            rec[66] = e.obj_type;
            rec[67] = 1; // Black
            rec[68..72].copy_from_slice(&e.left.to_le_bytes());
            rec[72..76].copy_from_slice(&e.right.to_le_bytes());
            rec[76..80].copy_from_slice(&e.child.to_le_bytes());
            if entry_idx == 0 {
                rec[80..96].copy_from_slice(&self.root_clsid);
            }
            rec[116..120].copy_from_slice(&e.start_sector.to_le_bytes());
            rec[120..124].copy_from_slice(&e.size.to_le_bytes());
            dir_bytes.extend_from_slice(&rec);
        }
        while dir_bytes.len() % SECTOR_SIZE != 0 {
            let mut empty = [0u8; 128];
            empty[68..72].copy_from_slice(&NOSTREAM.to_le_bytes());
            empty[72..76].copy_from_slice(&NOSTREAM.to_le_bytes());
            empty[76..80].copy_from_slice(&NOSTREAM.to_le_bytes());
            dir_bytes.extend_from_slice(&empty);
        }
        let dir_start = alloc_regular(&dir_bytes, &mut sectors, &mut fat);

        // 5. Allocate FAT sectors (and DIFAT sectors if num_fat > 109)
        const DIFSECT: u32 = 0xFFFF_FFFC;
        let entries_per_fat = SECTOR_SIZE / 4; // 128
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
            let mut sec = [0u8; SECTOR_SIZE];
            for j in 0..entries_per_fat {
                let v = fat[fi * entries_per_fat + j];
                sec[j * 4..j * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            sectors.push(sec);
        }
        for di in 0..num_difat {
            let mut sec = [0u8; SECTOR_SIZE];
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

        // 6. Emit 512-byte MS-CFB v3 Header
        let mut hdr = [0u8; SECTOR_SIZE];
        hdr[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        hdr[24..26].copy_from_slice(&0x003Eu16.to_le_bytes()); // Minor version
        hdr[26..28].copy_from_slice(&0x0003u16.to_le_bytes()); // Major version 3
        hdr[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes()); // Little endian
        hdr[30..32].copy_from_slice(&9u16.to_le_bytes()); // Sector shift (512)
        hdr[32..34].copy_from_slice(&6u16.to_le_bytes()); // Mini sector shift (64)
        hdr[44..48].copy_from_slice(&(num_fat as u32).to_le_bytes());
        hdr[48..52].copy_from_slice(&dir_start.to_le_bytes());
        hdr[56..60].copy_from_slice(&(MINI_CUTOFF as u32).to_le_bytes());
        hdr[60..64].copy_from_slice(&minifat_start.to_le_bytes());
        hdr[64..68].copy_from_slice(&num_minifat.to_le_bytes());
        hdr[68..72].copy_from_slice(&difat_start.to_le_bytes()); // First DIFAT sector
        hdr[72..76].copy_from_slice(&(num_difat as u32).to_le_bytes()); // Num DIFAT sectors

        for slot in 0..109 {
            let v = if slot < num_fat {
                fat_start + slot as u32
            } else {
                FREESECT
            };
            hdr[76 + slot * 4..80 + slot * 4].copy_from_slice(&v.to_le_bytes());
        }

        let mut out = Vec::with_capacity((1 + sectors.len()) * SECTOR_SIZE);
        out.extend_from_slice(&hdr);
        for sec in sectors {
            out.extend_from_slice(&sec);
        }
        Ok(out)
    }
}

fn cfb_name_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let ua: Vec<u16> = a.to_uppercase().encode_utf16().collect();
    let ub: Vec<u16> = b.to_uppercase().encode_utf16().collect();
    ua.len().cmp(&ub.len()).then_with(|| ua.cmp(&ub))
}
