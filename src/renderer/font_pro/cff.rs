//! Pure-Rust CFF (Compact Font Format v1.0) & Type 2 CharString Interpreter.
//!
//! Implements Adobe Technical Note #5176 (The Compact Font Format Specification)
//! and Adobe Technical Note #5177 (The Type 2 Charstring Format), supporting both
//! name-keyed OpenType CFF (`.otf`) and CID-keyed OpenType CFF/TTC collections
//! (such as Noto Sans CJK / Noto Serif CJK) with full `FDArray`/`FDSelect` dispatch,
//! global and local subroutine execution, hint/counter mask parsing, flex curves,
//! and direct emission to [`crate::paint::VectorPath`].
//!
//! 100% pure Rust, zero `unsafe`, and fully WASM-safe.

use crate::paint::VectorPath;

/// Maximum operand stack capacity in Type 2 CharStrings (spec defines 48; we allow 64).
pub const MAX_CHARSTRING_STACK: usize = 64;
/// Maximum subroutine call nesting depth (spec defines 10; we allow 16 to tolerate quirky fonts).
pub const MAX_SUBR_CALL_DEPTH: usize = 16;
/// Maximum operations executed per glyph to guard against malicious/cyclic subroutines.
pub const MAX_CHARSTRING_OPS: usize = 100_000;
/// Transient storage array size for Type 2 `put` / `get` operators (Adobe TN #5177 §4.4).
pub const TRANSIENT_STORAGE_LEN: usize = 32;

/// Errors produced during CFF table parsing or Type 2 CharString interpretation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CffError {
    #[error("truncated or malformed SFNT/TTC container")]
    TruncatedContainer,
    #[error("face index {face_index} out of bounds (num_faces={num_faces})")]
    FaceIndexOutOfBounds { face_index: u32, num_faces: u32 },
    #[error("SFNT font does not contain a 'CFF ' table")]
    MissingCffTable,
    #[error("unsupported CFF version {major}.{minor} (expected 1.0)")]
    UnsupportedVersion { major: u8, minor: u8 },
    #[error("invalid CFF header or offset size ({0})")]
    InvalidHeader(u8),
    #[error("unexpected end of CFF data at offset {0}")]
    UnexpectedEof(usize),
    #[error("invalid CFF INDEX structure")]
    InvalidIndex,
    #[error("CFF INDEX lookup out of bounds (index={index}, count={count})")]
    IndexOutOfBounds { index: usize, count: usize },
    #[error("invalid CFF DICT operand or real number encoding")]
    InvalidDictData,
    #[error("Top DICT is missing required CharStrings offset")]
    MissingCharStrings,
    #[error("invalid FDSelect format ({0}) or out-of-range glyph id")]
    InvalidFdSelect(u8),
    #[error("glyph id {gid} out of bounds (num_glyphs={num_glyphs})")]
    GlyphOutOfBounds { gid: u16, num_glyphs: usize },
    #[error("Type 2 CharString stack overflow")]
    StackOverflow,
    #[error("Type 2 CharString stack underflow for operator {0}")]
    StackUnderflow(&'static str),
    #[error("Type 2 CharString subroutine call depth exceeded ({MAX_SUBR_CALL_DEPTH})")]
    SubrDepthExceeded,
    #[error("Type 2 CharString subroutine index {0} out of bounds")]
    InvalidSubrIndex(i32),
    #[error("Type 2 CharString exceeded instruction budget ({MAX_CHARSTRING_OPS})")]
    InstructionLimitExceeded,
    #[error("unsupported or invalid Type 2 CharString operator 0x{0:04X}")]
    UnsupportedOperator(u16),
    #[error("Type 2 CharString storage index {0} out of bounds")]
    InvalidStorageIndex(i32),
}

/// Parsed CFF header (Adobe TN #5176 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CffHeader {
    pub major: u8,
    pub minor: u8,
    pub hdr_size: u8,
    pub off_size: u8,
}

/// Zero-copy view over a CFF INDEX table (Adobe TN #5176 §5).
#[derive(Debug, Clone, Copy)]
pub struct CffIndex<'a> {
    count: u16,
    off_size: u8,
    offsets: &'a [u8],
    data: &'a [u8],
    total_size: usize,
}

impl<'a> CffIndex<'a> {
    /// Parse a CFF INDEX starting at `offset` within `cff_data`.
    pub fn parse(cff_data: &'a [u8], offset: usize) -> Result<Self, CffError> {
        let count = read_u16_be(cff_data, offset)?;
        if count == 0 {
            return Ok(Self {
                count: 0,
                off_size: 0,
                offsets: &[],
                data: &[],
                total_size: 2,
            });
        }
        let off_size = *cff_data
            .get(offset + 2)
            .ok_or(CffError::UnexpectedEof(offset + 2))?;
        if !(1..=4).contains(&off_size) {
            return Err(CffError::InvalidIndex);
        }

        let num_offsets = usize::from(count) + 1;
        let offsets_start = offset + 3;
        let offsets_len = num_offsets
            .checked_mul(usize::from(off_size))
            .ok_or(CffError::InvalidIndex)?;
        let offsets_end = offsets_start
            .checked_add(offsets_len)
            .ok_or(CffError::InvalidIndex)?;
        if offsets_end > cff_data.len() {
            return Err(CffError::UnexpectedEof(offsets_end));
        }

        let offsets = &cff_data[offsets_start..offsets_end];
        let first_off = read_offset(offsets, 0, off_size)?;
        let last_off = read_offset(offsets, usize::from(count), off_size)?;
        if first_off < 1 || last_off < first_off {
            return Err(CffError::InvalidIndex);
        }

        // CFF offsets are 1-based relative to the byte preceding the object data array.
        let data_len = last_off - 1;
        let data_end = offsets_end
            .checked_add(data_len)
            .ok_or(CffError::InvalidIndex)?;
        if data_end > cff_data.len() {
            return Err(CffError::UnexpectedEof(data_end));
        }

        Ok(Self {
            count,
            off_size,
            offsets,
            data: &cff_data[offsets_end..data_end],
            total_size: data_end - offset,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        usize::from(self.count)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub fn total_size(&self) -> usize {
        self.total_size
    }

    /// Retrieve the raw byte slice of entry `index`.
    pub fn get(&self, index: usize) -> Result<&'a [u8], CffError> {
        if index >= self.len() {
            return Err(CffError::IndexOutOfBounds {
                index,
                count: self.len(),
            });
        }
        let start = read_offset(self.offsets, index, self.off_size)?;
        let end = read_offset(self.offsets, index + 1, self.off_size)?;
        if start < 1 || end < start {
            return Err(CffError::InvalidIndex);
        }
        let rel_start = start - 1;
        let rel_end = end - 1;
        self.data
            .get(rel_start..rel_end)
            .ok_or(CffError::InvalidIndex)
    }
}

/// Parsed Top DICT metadata (Adobe TN #5176 §9, Table 9 & Table 10).
#[derive(Debug, Clone, PartialEq)]
pub struct TopDict {
    pub full_name_sid: Option<u16>,
    pub family_name_sid: Option<u16>,
    pub weight_sid: Option<u16>,
    pub font_bbox: [f64; 4],
    pub font_matrix: [f64; 6],
    pub charset_offset: Option<usize>,
    pub encoding_offset: Option<usize>,
    pub charstrings_offset: Option<usize>,
    pub private_size_offset: Option<(usize, usize)>,
    /// CIDFont ROS `(registry_sid, ordering_sid, supplement)` if CID-keyed.
    pub ros: Option<(u16, u16, i32)>,
    /// CIDFont Font DICT INDEX offset (`12 36`).
    pub fd_array_offset: Option<usize>,
    /// CIDFont FDSelect offset (`12 37`).
    pub fd_select_offset: Option<usize>,
}

impl Default for TopDict {
    fn default() -> Self {
        Self {
            full_name_sid: None,
            family_name_sid: None,
            weight_sid: None,
            font_bbox: [0.0, 0.0, 0.0, 0.0],
            font_matrix: [0.001, 0.0, 0.0, 0.001, 0.0, 0.0],
            charset_offset: None,
            encoding_offset: None,
            charstrings_offset: None,
            private_size_offset: None,
            ros: None,
            fd_array_offset: None,
            fd_select_offset: None,
        }
    }
}

/// Parsed Private DICT and its optional Local Subr INDEX (Adobe TN #5176 §15, Table 23).
#[derive(Debug, Clone)]
pub struct PrivateDict<'a> {
    pub default_width_x: f64,
    pub nominal_width_x: f64,
    pub local_subrs: Option<CffIndex<'a>>,
}

impl Default for PrivateDict<'_> {
    fn default() -> Self {
        Self {
            default_width_x: 0.0,
            nominal_width_x: 0.0,
            local_subrs: None,
        }
    }
}

/// Per-FD entry inside a CIDFont `FDArray`.
#[derive(Debug, Clone)]
pub struct FontDict<'a> {
    pub private: PrivateDict<'a>,
    pub font_matrix: Option<[f64; 6]>,
}

/// Parsed CIDFont `FDSelect` mapping `GID -> FDArray index` (Adobe TN #5176 §19).
#[derive(Debug, Clone)]
pub enum FdSelect<'a> {
    Format0(&'a [u8]),
    Format3 {
        ranges: Vec<(u16, u8)>,
        sentinel: u16,
    },
}

impl<'a> FdSelect<'a> {
    /// Parse an `FDSelect` table at `offset` within `cff_data`.
    pub fn parse(cff_data: &'a [u8], offset: usize, num_glyphs: usize) -> Result<Self, CffError> {
        let format = *cff_data
            .get(offset)
            .ok_or(CffError::UnexpectedEof(offset))?;
        match format {
            0 => {
                let end = offset + 1 + num_glyphs;
                let slice = cff_data
                    .get(offset + 1..end)
                    .ok_or(CffError::UnexpectedEof(end))?;
                Ok(Self::Format0(slice))
            }
            3 => {
                let n_ranges = usize::from(read_u16_be(cff_data, offset + 1)?);
                let mut ranges = Vec::with_capacity(n_ranges);
                let mut pos = offset + 3;
                for _ in 0..n_ranges {
                    let first = read_u16_be(cff_data, pos)?;
                    let fd = *cff_data
                        .get(pos + 2)
                        .ok_or(CffError::UnexpectedEof(pos + 2))?;
                    ranges.push((first, fd));
                    pos += 3;
                }
                let sentinel = read_u16_be(cff_data, pos)?;
                Ok(Self::Format3 { ranges, sentinel })
            }
            other => Err(CffError::InvalidFdSelect(other)),
        }
    }

    /// Resolve the `FDArray` index for glyph `gid`.
    pub fn font_dict_index(&self, gid: u16) -> Result<usize, CffError> {
        match self {
            Self::Format0(fds) => fds
                .get(usize::from(gid))
                .map(|&b| usize::from(b))
                .ok_or(CffError::InvalidFdSelect(0)),
            Self::Format3 { ranges, sentinel } => {
                if gid >= *sentinel || ranges.is_empty() {
                    return Err(CffError::InvalidFdSelect(3));
                }
                let idx = ranges.partition_point(|&(first, _)| first <= gid);
                if idx == 0 {
                    return Err(CffError::InvalidFdSelect(3));
                }
                Ok(usize::from(ranges[idx - 1].1))
            }
        }
    }
}

/// Extracted outline and advance metrics for a single CFF glyph.
#[derive(Debug, Clone, PartialEq)]
pub struct CffGlyphOutline {
    pub glyph_id: u16,
    /// Glyph contour outline in font design units (standard Y-up font coordinate space).
    pub path: VectorPath,
    /// Optional width computed from Type 2 CharString (`nominalWidthX + delta` or `defaultWidthX`).
    pub width: Option<f64>,
    /// Analytical bounding box `[min_x, min_y, max_x, max_y]` in font design units, if non-empty.
    pub bbox: Option<[f64; 4]>,
    /// Total stem hints encountered (`hstem` + `vstem` + implicit `hintmask` stems).
    pub stem_count: usize,
}

/// Parsed CFF v1.0 font table capable of interpreting any glyph's Type 2 CharString.
#[derive(Debug, Clone)]
pub struct CffFont<'a> {
    pub header: CffHeader,
    pub font_name: String,
    pub top_dict: TopDict,
    pub string_index: CffIndex<'a>,
    pub global_subrs: CffIndex<'a>,
    pub charstrings: CffIndex<'a>,
    pub private_dict: PrivateDict<'a>,
    pub fd_array: Vec<FontDict<'a>>,
    pub fd_select: Option<FdSelect<'a>>,
}

impl<'a> CffFont<'a> {
    /// Parse a CFF font from either an `.otf` / `.ttc` OpenType container or a raw `CFF ` table.
    pub fn from_font_bytes(font_bytes: &'a [u8], face_index: u32) -> Result<Self, CffError> {
        let cff_slice = extract_cff_table(font_bytes, face_index)?;
        Self::parse_cff_table(cff_slice)
    }

    /// Parse a raw CFF v1.0 byte stream (contents of the OpenType `CFF ` table).
    pub fn parse_cff_table(data: &'a [u8]) -> Result<Self, CffError> {
        if data.len() < 4 {
            return Err(CffError::UnexpectedEof(4));
        }
        let header = CffHeader {
            major: data[0],
            minor: data[1],
            hdr_size: data[2],
            off_size: data[3],
        };
        if header.major != 1 || header.minor != 0 {
            return Err(CffError::UnsupportedVersion {
                major: header.major,
                minor: header.minor,
            });
        }
        if header.hdr_size < 4
            || usize::from(header.hdr_size) > data.len()
            || !(1..=4).contains(&header.off_size)
        {
            return Err(CffError::InvalidHeader(header.hdr_size));
        }

        let mut cursor = usize::from(header.hdr_size);

        // 1. Name INDEX
        let name_index = CffIndex::parse(data, cursor)?;
        cursor += name_index.total_size();
        let font_name = if !name_index.is_empty() {
            String::from_utf8_lossy(name_index.get(0)?).into_owned()
        } else {
            String::new()
        };

        // 2. Top DICT INDEX
        let top_dict_index = CffIndex::parse(data, cursor)?;
        cursor += top_dict_index.total_size();
        if top_dict_index.is_empty() {
            return Err(CffError::InvalidDictData);
        }
        let top_dict = parse_top_dict(top_dict_index.get(0)?)?;

        // 3. String INDEX
        let string_index = CffIndex::parse(data, cursor)?;
        cursor += string_index.total_size();

        // 4. Global Subr INDEX
        let global_subrs = CffIndex::parse(data, cursor)?;

        // 5. CharStrings INDEX
        let charstrings_offset = top_dict
            .charstrings_offset
            .ok_or(CffError::MissingCharStrings)?;
        let charstrings = CffIndex::parse(data, charstrings_offset)?;

        // 6. Private DICT (+ Local Subr INDEX) for name-keyed fonts
        let private_dict = if let Some((size, offset)) = top_dict.private_size_offset {
            parse_private_dict(data, offset, size)?
        } else {
            PrivateDict::default()
        };

        // 7. CIDFont FDArray + FDSelect (if CID-keyed)
        let mut fd_array = Vec::new();
        let mut fd_select = None;
        if let Some(fd_array_offset) = top_dict.fd_array_offset {
            let fd_index = CffIndex::parse(data, fd_array_offset)?;
            fd_array.reserve(fd_index.len());
            for i in 0..fd_index.len() {
                let fd_dict_bytes = fd_index.get(i)?;
                let parsed_fd = parse_font_dict(data, fd_dict_bytes)?;
                fd_array.push(parsed_fd);
            }
            if let Some(fd_select_offset) = top_dict.fd_select_offset {
                fd_select = Some(FdSelect::parse(data, fd_select_offset, charstrings.len())?);
            }
        }

        Ok(Self {
            header,
            font_name,
            top_dict,
            string_index,
            global_subrs,
            charstrings,
            private_dict,
            fd_array,
            fd_select,
        })
    }

    /// Number of glyphs contained in the CFF `CharStrings` INDEX.
    #[inline]
    pub fn num_glyphs(&self) -> usize {
        self.charstrings.len()
    }

    /// Returns `true` if this CFF font is CID-keyed (contains ROS / FDArray).
    #[inline]
    pub fn is_cid_keyed(&self) -> bool {
        self.top_dict.ros.is_some() || !self.fd_array.is_empty()
    }

    /// Resolve a CFF String ID (SID) to a string (custom String INDEX entries `SID >= 391`).
    pub fn lookup_sid(&self, sid: u16) -> Option<String> {
        if sid < 391 {
            return standard_string(sid).map(str::to_string);
        }
        let idx = usize::from(sid - 391);
        self.string_index
            .get(idx)
            .ok()
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }

    /// Return the units-per-em inferred from `TopDict.font_matrix` (typically `1000.0`).
    pub fn units_per_em(&self) -> f64 {
        let sx = self.top_dict.font_matrix[0];
        if sx.abs() > 1e-9 {
            (1.0 / sx).abs()
        } else {
            1000.0
        }
    }

    /// Interpret the Type 2 CharString for glyph `gid` and emit its [`VectorPath`] outline
    /// in font design units.
    pub fn outline_glyph(&self, gid: u16) -> Result<CffGlyphOutline, CffError> {
        let idx = usize::from(gid);
        if idx >= self.charstrings.len() {
            return Err(CffError::GlyphOutOfBounds {
                gid,
                num_glyphs: self.charstrings.len(),
            });
        }
        let charstring = self.charstrings.get(idx)?;

        let private = if let Some(ref fd_select) = self.fd_select {
            let fd_idx = fd_select.font_dict_index(gid)?;
            self.fd_array
                .get(fd_idx)
                .map(|fd| &fd.private)
                .unwrap_or(&self.private_dict)
        } else {
            &self.private_dict
        };

        let mut vm = Type2Vm::new(
            &self.global_subrs,
            private.local_subrs.as_ref(),
            private.default_width_x,
            private.nominal_width_x,
        );
        vm.execute(charstring)?;

        let bbox = vm
            .path
            .bounding_box()
            .map(|r| [r.x, r.y, r.x + r.width, r.y + r.height]);

        Ok(CffGlyphOutline {
            glyph_id: gid,
            path: vm.path,
            width: vm.width,
            bbox,
            stem_count: vm.stem_count,
        })
    }

    /// Interpret glyph `gid` and transform it into scaled screen coordinates
    /// (with optional Y-axis flip and baseline origin translation).
    pub fn outline_glyph_scaled(
        &self,
        gid: u16,
        font_size_px: f64,
        origin_x: f64,
        baseline_y: f64,
        flip_y: bool,
    ) -> Result<CffGlyphOutline, CffError> {
        let mut outline = self.outline_glyph(gid)?;
        let scale = font_size_px / self.units_per_em().max(1.0);
        let sy = if flip_y { -scale } else { scale };
        let m = crate::paint::Transform2D::from_array([scale, 0.0, 0.0, sy, origin_x, baseline_y]);
        outline.path = outline.path.transform(&m);
        outline.bbox = outline
            .path
            .bounding_box()
            .map(|r| [r.x, r.y, r.x + r.width, r.y + r.height]);
        Ok(outline)
    }
}

/// Extract the raw `CFF ` table slice from an `.otf`, `.ttc`, or raw CFF stream.
pub fn extract_cff_table(font_bytes: &[u8], face_index: u32) -> Result<&[u8], CffError> {
    if font_bytes.len() < 4 {
        return Err(CffError::TruncatedContainer);
    }
    let tag = &font_bytes[0..4];
    let sfnt_offset = if tag == b"ttcf" {
        // OpenType Collection (TTC) header: tag(4), major(2), minor(2), numFonts(4), offsets[numFonts]
        if font_bytes.len() < 12 {
            return Err(CffError::TruncatedContainer);
        }
        let num_faces = read_u32_be(font_bytes, 8)?;
        if face_index >= num_faces {
            return Err(CffError::FaceIndexOutOfBounds {
                face_index,
                num_faces,
            });
        }
        let off_pos = 12 + (face_index as usize) * 4;
        read_u32_be(font_bytes, off_pos)? as usize
    } else if tag == b"OTTO" || tag == [0x00, 0x01, 0x00, 0x00] || tag == b"true" {
        if face_index != 0 {
            return Err(CffError::FaceIndexOutOfBounds {
                face_index,
                num_faces: 1,
            });
        }
        0
    } else if font_bytes[0] == 1 && font_bytes[1] == 0 && font_bytes[2] >= 4 {
        // Raw CFF v1.0 stream
        return Ok(font_bytes);
    } else {
        return Err(CffError::TruncatedContainer);
    };

    if sfnt_offset + 12 > font_bytes.len() {
        return Err(CffError::TruncatedContainer);
    }
    let num_tables = usize::from(read_u16_be(font_bytes, sfnt_offset + 4)?);
    let dir_start = sfnt_offset + 12;
    let dir_end = dir_start + num_tables * 16;
    if dir_end > font_bytes.len() {
        return Err(CffError::TruncatedContainer);
    }

    for i in 0..num_tables {
        let rec = dir_start + i * 16;
        if &font_bytes[rec..rec + 4] == b"CFF " {
            let tbl_off = read_u32_be(font_bytes, rec + 8)? as usize;
            let tbl_len = read_u32_be(font_bytes, rec + 12)? as usize;
            let tbl_end = tbl_off
                .checked_add(tbl_len)
                .ok_or(CffError::TruncatedContainer)?;
            return font_bytes
                .get(tbl_off..tbl_end)
                .ok_or(CffError::TruncatedContainer);
        }
    }

    Err(CffError::MissingCffTable)
}

/// Compute Adobe TN #5177 §2.3 subroutine bias from the number of subroutines in an INDEX.
#[inline]
pub const fn subr_bias(subr_count: usize) -> i32 {
    if subr_count < 1240 {
        107
    } else if subr_count < 33900 {
        1131
    } else {
        32768
    }
}

/// Parse a CFF Top DICT byte slice.
fn parse_top_dict(bytes: &[u8]) -> Result<TopDict, CffError> {
    let mut dict = TopDict::default();
    let mut operands = Vec::<f64>::with_capacity(16);
    let mut pos = 0;

    while pos < bytes.len() {
        let b0 = bytes[pos];
        if b0 <= 21 {
            // Operator
            let op = if b0 == 12 {
                pos += 1;
                let b1 = *bytes.get(pos).ok_or(CffError::InvalidDictData)?;
                pos += 1;
                0x0C00u16 | u16::from(b1)
            } else {
                pos += 1;
                u16::from(b0)
            };

            match op {
                2 if !operands.is_empty() => dict.full_name_sid = Some(operands[0] as u16),
                3 if !operands.is_empty() => dict.family_name_sid = Some(operands[0] as u16),
                4 if !operands.is_empty() => dict.weight_sid = Some(operands[0] as u16),
                5 if operands.len() >= 4 => {
                    dict.font_bbox = [operands[0], operands[1], operands[2], operands[3]];
                }
                15 if !operands.is_empty() => dict.charset_offset = Some(operands[0] as usize),
                16 if !operands.is_empty() => dict.encoding_offset = Some(operands[0] as usize),
                17 if !operands.is_empty() => dict.charstrings_offset = Some(operands[0] as usize),
                18 if operands.len() >= 2 => {
                    dict.private_size_offset = Some((operands[0] as usize, operands[1] as usize));
                }
                0x0C07 if operands.len() >= 6 => {
                    dict.font_matrix = [
                        operands[0],
                        operands[1],
                        operands[2],
                        operands[3],
                        operands[4],
                        operands[5],
                    ];
                }
                0x0C1E if operands.len() >= 3 => {
                    dict.ros = Some((operands[0] as u16, operands[1] as u16, operands[2] as i32));
                }
                0x0C24 if !operands.is_empty() => {
                    dict.fd_array_offset = Some(operands[0] as usize);
                }
                0x0C25 if !operands.is_empty() => {
                    dict.fd_select_offset = Some(operands[0] as usize);
                }
                _ => {}
            }
            operands.clear();
        } else {
            let val = read_dict_number(bytes, &mut pos)?;
            operands.push(val);
        }
    }

    Ok(dict)
}

/// Parse a CIDFont per-FD Font DICT byte slice.
fn parse_font_dict<'a>(cff_data: &'a [u8], bytes: &[u8]) -> Result<FontDict<'a>, CffError> {
    let mut private_size_offset = None;
    let mut font_matrix = None;
    let mut operands = Vec::<f64>::with_capacity(8);
    let mut pos = 0;

    while pos < bytes.len() {
        let b0 = bytes[pos];
        if b0 <= 21 {
            let op = if b0 == 12 {
                pos += 1;
                let b1 = *bytes.get(pos).ok_or(CffError::InvalidDictData)?;
                pos += 1;
                0x0C00u16 | u16::from(b1)
            } else {
                pos += 1;
                u16::from(b0)
            };
            match op {
                18 if operands.len() >= 2 => {
                    private_size_offset = Some((operands[0] as usize, operands[1] as usize));
                }
                0x0C07 if operands.len() >= 6 => {
                    font_matrix = Some([
                        operands[0],
                        operands[1],
                        operands[2],
                        operands[3],
                        operands[4],
                        operands[5],
                    ]);
                }
                _ => {}
            }
            operands.clear();
        } else {
            operands.push(read_dict_number(bytes, &mut pos)?);
        }
    }

    let private = if let Some((size, offset)) = private_size_offset {
        parse_private_dict(cff_data, offset, size)?
    } else {
        PrivateDict::default()
    };

    Ok(FontDict {
        private,
        font_matrix,
    })
}

/// Parse a CFF Private DICT at `offset..offset+size` within `cff_data`.
fn parse_private_dict<'a>(
    cff_data: &'a [u8],
    offset: usize,
    size: usize,
) -> Result<PrivateDict<'a>, CffError> {
    let end = offset.checked_add(size).ok_or(CffError::InvalidDictData)?;
    let bytes = cff_data
        .get(offset..end)
        .ok_or(CffError::UnexpectedEof(end))?;

    let mut default_width_x = 0.0;
    let mut nominal_width_x = 0.0;
    let mut subrs_rel_offset: Option<usize> = None;

    let mut operands = Vec::<f64>::with_capacity(16);
    let mut pos = 0;

    while pos < bytes.len() {
        let b0 = bytes[pos];
        if b0 <= 21 {
            let op = if b0 == 12 {
                pos += 1;
                let b1 = *bytes.get(pos).ok_or(CffError::InvalidDictData)?;
                pos += 1;
                0x0C00u16 | u16::from(b1)
            } else {
                pos += 1;
                u16::from(b0)
            };
            match op {
                19 if !operands.is_empty() => {
                    let rel = operands[0] as isize;
                    if rel > 0 {
                        subrs_rel_offset = Some(rel as usize);
                    }
                }
                20 if !operands.is_empty() => default_width_x = operands[0],
                21 if !operands.is_empty() => nominal_width_x = operands[0],
                _ => {}
            }
            operands.clear();
        } else {
            operands.push(read_dict_number(bytes, &mut pos)?);
        }
    }

    let local_subrs = if let Some(rel) = subrs_rel_offset {
        let subr_off = offset.checked_add(rel).ok_or(CffError::InvalidIndex)?;
        Some(CffIndex::parse(cff_data, subr_off)?)
    } else {
        None
    };

    Ok(PrivateDict {
        default_width_x,
        nominal_width_x,
        local_subrs,
    })
}

/// Decode a CFF DICT integer or BCD real number (Adobe TN #5176 §4).
fn read_dict_number(bytes: &[u8], pos: &mut usize) -> Result<f64, CffError> {
    let b0 = *bytes.get(*pos).ok_or(CffError::UnexpectedEof(*pos))?;
    *pos += 1;

    match b0 {
        32..=246 => Ok(f64::from(i32::from(b0) - 139)),
        247..=250 => {
            let b1 = *bytes.get(*pos).ok_or(CffError::UnexpectedEof(*pos))?;
            *pos += 1;
            Ok(f64::from((i32::from(b0) - 247) * 256 + i32::from(b1) + 108))
        }
        251..=254 => {
            let b1 = *bytes.get(*pos).ok_or(CffError::UnexpectedEof(*pos))?;
            *pos += 1;
            Ok(f64::from(
                -(i32::from(b0) - 251) * 256 - i32::from(b1) - 108,
            ))
        }
        28 => {
            let slice = bytes
                .get(*pos..*pos + 2)
                .ok_or(CffError::UnexpectedEof(*pos + 2))?;
            *pos += 2;
            Ok(f64::from(i16::from_be_bytes([slice[0], slice[1]])))
        }
        29 => {
            let slice = bytes
                .get(*pos..*pos + 4)
                .ok_or(CffError::UnexpectedEof(*pos + 4))?;
            *pos += 4;
            Ok(f64::from(i32::from_be_bytes([
                slice[0], slice[1], slice[2], slice[3],
            ])))
        }
        30 => read_bcd_real(bytes, pos),
        _ => Err(CffError::InvalidDictData),
    }
}

/// Decode a CFF DICT BCD real number (prefix byte `30` already consumed).
fn read_bcd_real(bytes: &[u8], pos: &mut usize) -> Result<f64, CffError> {
    let mut text = String::with_capacity(24);
    loop {
        let byte = *bytes.get(*pos).ok_or(CffError::UnexpectedEof(*pos))?;
        *pos += 1;
        for nibble in [byte >> 4, byte & 0x0F] {
            match nibble {
                0..=9 => text.push((b'0' + nibble) as char),
                0xA => text.push('.'),
                0xB => text.push('E'),
                0xC => text.push_str("E-"),
                0xD => return Err(CffError::InvalidDictData),
                0xE => text.push('-'),
                0xF => {
                    return text.parse::<f64>().map_err(|_| CffError::InvalidDictData);
                }
                _ => unreachable!(),
            }
        }
    }
}

/// Call frame for Type 2 CharString subroutine execution.
#[derive(Debug, Clone, Copy)]
struct CallFrame<'a> {
    code: &'a [u8],
    pc: usize,
}

/// Stack-based Type 2 CharString virtual machine (Adobe TN #5177).
struct Type2Vm<'a> {
    global_subrs: &'a CffIndex<'a>,
    local_subrs: Option<&'a CffIndex<'a>>,
    default_width_x: f64,
    nominal_width_x: f64,
    stack: Vec<f64>,
    storage: [f64; TRANSIENT_STORAGE_LEN],
    path: VectorPath,
    x: f64,
    y: f64,
    subpath_open: bool,
    has_parsed_width: bool,
    width: Option<f64>,
    stem_count: usize,
    op_count: usize,
    prng_state: u32,
}

impl<'a> Type2Vm<'a> {
    fn new(
        global_subrs: &'a CffIndex<'a>,
        local_subrs: Option<&'a CffIndex<'a>>,
        default_width_x: f64,
        nominal_width_x: f64,
    ) -> Self {
        Self {
            global_subrs,
            local_subrs,
            default_width_x,
            nominal_width_x,
            stack: Vec::with_capacity(MAX_CHARSTRING_STACK),
            storage: [0.0; TRANSIENT_STORAGE_LEN],
            path: VectorPath::with_capacity(32),
            x: 0.0,
            y: 0.0,
            subpath_open: false,
            has_parsed_width: false,
            width: None,
            stem_count: 0,
            op_count: 0,
            prng_state: 0x1234_5678,
        }
    }

    #[inline]
    fn push(&mut self, val: f64) -> Result<(), CffError> {
        if self.stack.len() >= MAX_CHARSTRING_STACK {
            return Err(CffError::StackOverflow);
        }
        self.stack.push(val);
        Ok(())
    }

    #[inline]
    fn pop(&mut self, op_name: &'static str) -> Result<f64, CffError> {
        self.stack.pop().ok_or(CffError::StackUnderflow(op_name))
    }

    /// Consume optional glyph width delta from `stack[0]` if this is the first stack-clearing op.
    fn consume_optional_width(&mut self, has_extra_width: bool) {
        if !self.has_parsed_width {
            self.has_parsed_width = true;
            if has_extra_width && !self.stack.is_empty() {
                let delta = self.stack.remove(0);
                self.width = Some(self.nominal_width_x + delta);
            } else {
                self.width = Some(self.default_width_x);
            }
        }
    }

    #[inline]
    fn close_subpath_if_open(&mut self) {
        if self.subpath_open {
            self.path.close();
            self.subpath_open = false;
        }
    }

    #[inline]
    fn emit_move(&mut self, dx: f64, dy: f64) {
        self.close_subpath_if_open();
        self.x += dx;
        self.y += dy;
        self.path.move_to(self.x, self.y);
        self.subpath_open = true;
    }

    #[inline]
    fn emit_line(&mut self, dx: f64, dy: f64) {
        self.x += dx;
        self.y += dy;
        self.path.line_to(self.x, self.y);
    }

    #[inline]
    fn emit_cubic(&mut self, dx1: f64, dy1: f64, dx2: f64, dy2: f64, dx3: f64, dy3: f64) {
        let x1 = self.x + dx1;
        let y1 = self.y + dy1;
        let x2 = x1 + dx2;
        let y2 = y1 + dy2;
        let x3 = x2 + dx3;
        let y3 = y2 + dy3;
        self.x = x3;
        self.y = y3;
        self.path.cubic_to(x1, y1, x2, y2, x3, y3);
    }

    fn execute(&mut self, root_code: &'a [u8]) -> Result<(), CffError> {
        let mut frames = Vec::with_capacity(MAX_SUBR_CALL_DEPTH);
        frames.push(CallFrame {
            code: root_code,
            pc: 0,
        });

        while let Some(frame) = frames.last_mut() {
            if frame.pc >= frame.code.len() {
                frames.pop();
                continue;
            }

            self.op_count += 1;
            if self.op_count > MAX_CHARSTRING_OPS {
                return Err(CffError::InstructionLimitExceeded);
            }

            let b0 = frame.code[frame.pc];
            frame.pc += 1;

            match b0 {
                // Number encodings (Adobe TN #5177 Table 1)
                32..=246 => {
                    self.push(f64::from(i32::from(b0) - 139))?;
                }
                247..=250 => {
                    let b1 = *frame
                        .code
                        .get(frame.pc)
                        .ok_or(CffError::UnexpectedEof(frame.pc))?;
                    frame.pc += 1;
                    self.push(f64::from((i32::from(b0) - 247) * 256 + i32::from(b1) + 108))?;
                }
                251..=254 => {
                    let b1 = *frame
                        .code
                        .get(frame.pc)
                        .ok_or(CffError::UnexpectedEof(frame.pc))?;
                    frame.pc += 1;
                    self.push(f64::from(
                        -(i32::from(b0) - 251) * 256 - i32::from(b1) - 108,
                    ))?;
                }
                28 => {
                    let slice = frame
                        .code
                        .get(frame.pc..frame.pc + 2)
                        .ok_or(CffError::UnexpectedEof(frame.pc + 2))?;
                    frame.pc += 2;
                    self.push(f64::from(i16::from_be_bytes([slice[0], slice[1]])))?;
                }
                255 => {
                    // 16.16 signed fixed-point number
                    let slice = frame
                        .code
                        .get(frame.pc..frame.pc + 4)
                        .ok_or(CffError::UnexpectedEof(frame.pc + 4))?;
                    frame.pc += 4;
                    let fixed = i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]);
                    self.push(f64::from(fixed) / 65536.0)?;
                }

                // Stem hinting operators: hstem (1), vstem (3), hstemhm (18), vstemhm (23)
                1 | 3 | 18 | 23 => {
                    let odd = self.stack.len() % 2 == 1;
                    self.consume_optional_width(odd);
                    self.stem_count += self.stack.len() / 2;
                    self.stack.clear();
                }

                // Mask operators: hintmask (19), cntrmask (20)
                19 | 20 => {
                    if !self.stack.is_empty() {
                        let odd = self.stack.len() % 2 == 1;
                        self.consume_optional_width(odd);
                        self.stem_count += self.stack.len() / 2;
                        self.stack.clear();
                    } else if !self.has_parsed_width {
                        self.consume_optional_width(false);
                    }
                    let mask_bytes = self.stem_count.div_ceil(8);
                    let next_pc = frame.pc + mask_bytes;
                    if next_pc > frame.code.len() {
                        return Err(CffError::UnexpectedEof(next_pc));
                    }
                    frame.pc = next_pc;
                }

                // Path movement operators
                4 => {
                    // vmoveto: dy
                    self.consume_optional_width(self.stack.len() > 1);
                    if self.stack.is_empty() {
                        return Err(CffError::StackUnderflow("vmoveto"));
                    }
                    let dy = self.stack[0];
                    self.stack.clear();
                    self.emit_move(0.0, dy);
                }
                21 => {
                    // rmoveto: dx dy
                    self.consume_optional_width(self.stack.len() > 2);
                    if self.stack.len() < 2 {
                        return Err(CffError::StackUnderflow("rmoveto"));
                    }
                    let dx = self.stack[0];
                    let dy = self.stack[1];
                    self.stack.clear();
                    self.emit_move(dx, dy);
                }
                22 => {
                    // hmoveto: dx
                    self.consume_optional_width(self.stack.len() > 1);
                    if self.stack.is_empty() {
                        return Err(CffError::StackUnderflow("hmoveto"));
                    }
                    let dx = self.stack[0];
                    self.stack.clear();
                    self.emit_move(dx, 0.0);
                }

                // Line operators
                5 => {
                    // rlineto: {dxa dya}+
                    let mut i = 0;
                    while i + 1 < self.stack.len() {
                        self.emit_line(self.stack[i], self.stack[i + 1]);
                        i += 2;
                    }
                    self.stack.clear();
                }
                6 => {
                    // hlineto: alternating H, V, H, V...
                    let mut horizontal = true;
                    for i in 0..self.stack.len() {
                        let d = self.stack[i];
                        if horizontal {
                            self.emit_line(d, 0.0);
                        } else {
                            self.emit_line(0.0, d);
                        }
                        horizontal = !horizontal;
                    }
                    self.stack.clear();
                }
                7 => {
                    // vlineto: alternating V, H, V, H...
                    let mut vertical = true;
                    for i in 0..self.stack.len() {
                        let d = self.stack[i];
                        if vertical {
                            self.emit_line(0.0, d);
                        } else {
                            self.emit_line(d, 0.0);
                        }
                        vertical = !vertical;
                    }
                    self.stack.clear();
                }

                // Cubic Bezier curve operators
                8 => {
                    // rrcurveto: {dxa dya dxb dyb dxc dyc}+
                    let mut i = 0;
                    while i + 5 < self.stack.len() {
                        self.emit_cubic(
                            self.stack[i],
                            self.stack[i + 1],
                            self.stack[i + 2],
                            self.stack[i + 3],
                            self.stack[i + 4],
                            self.stack[i + 5],
                        );
                        i += 6;
                    }
                    self.stack.clear();
                }
                24 => {
                    // rcurveline: {dxa dya dxb dyb dxc dyc}+ dxd dyd
                    if self.stack.len() < 8 {
                        return Err(CffError::StackUnderflow("rcurveline"));
                    }
                    let line_start = self.stack.len() - 2;
                    let mut i = 0;
                    while i + 5 < line_start {
                        self.emit_cubic(
                            self.stack[i],
                            self.stack[i + 1],
                            self.stack[i + 2],
                            self.stack[i + 3],
                            self.stack[i + 4],
                            self.stack[i + 5],
                        );
                        i += 6;
                    }
                    self.emit_line(self.stack[line_start], self.stack[line_start + 1]);
                    self.stack.clear();
                }
                25 => {
                    // rlinecurve: {dxa dya}+ dxb dyb dxc dyc dxd dyd
                    if self.stack.len() < 8 {
                        return Err(CffError::StackUnderflow("rlinecurve"));
                    }
                    let curve_start = self.stack.len() - 6;
                    let mut i = 0;
                    while i + 1 < curve_start {
                        self.emit_line(self.stack[i], self.stack[i + 1]);
                        i += 2;
                    }
                    self.emit_cubic(
                        self.stack[curve_start],
                        self.stack[curve_start + 1],
                        self.stack[curve_start + 2],
                        self.stack[curve_start + 3],
                        self.stack[curve_start + 4],
                        self.stack[curve_start + 5],
                    );
                    self.stack.clear();
                }
                26 => {
                    // vvcurveto: [dx1] {dya dxb dyb dyc}+
                    let mut i = 0;
                    let mut dx1 = if self.stack.len() % 4 == 1 {
                        let v = self.stack[0];
                        i = 1;
                        v
                    } else {
                        0.0
                    };
                    while i + 3 < self.stack.len() {
                        self.emit_cubic(
                            dx1,
                            self.stack[i],
                            self.stack[i + 1],
                            self.stack[i + 2],
                            0.0,
                            self.stack[i + 3],
                        );
                        dx1 = 0.0;
                        i += 4;
                    }
                    self.stack.clear();
                }
                27 => {
                    // hhcurveto: [dy1] {dxa dxb dyb dxc}+
                    let mut i = 0;
                    let mut dy1 = if self.stack.len() % 4 == 1 {
                        let v = self.stack[0];
                        i = 1;
                        v
                    } else {
                        0.0
                    };
                    while i + 3 < self.stack.len() {
                        self.emit_cubic(
                            self.stack[i],
                            dy1,
                            self.stack[i + 1],
                            self.stack[i + 2],
                            self.stack[i + 3],
                            0.0,
                        );
                        dy1 = 0.0;
                        i += 4;
                    }
                    self.stack.clear();
                }
                30 | 31 => {
                    // vhcurveto (30) / hvcurveto (31)
                    let mut horizontal = b0 == 31;
                    let mut i = 0;
                    let n = self.stack.len();
                    while i + 3 < n {
                        let rem = n - i;
                        if horizontal {
                            let dx1 = self.stack[i];
                            let dx2 = self.stack[i + 1];
                            let dy2 = self.stack[i + 2];
                            let dy3 = self.stack[i + 3];
                            let dx3 = if rem == 5 { self.stack[i + 4] } else { 0.0 };
                            self.emit_cubic(dx1, 0.0, dx2, dy2, dx3, dy3);
                            i += if rem == 5 { 5 } else { 4 };
                        } else {
                            let dy1 = self.stack[i];
                            let dx2 = self.stack[i + 1];
                            let dy2 = self.stack[i + 2];
                            let dx3 = self.stack[i + 3];
                            let dy3 = if rem == 5 { self.stack[i + 4] } else { 0.0 };
                            self.emit_cubic(0.0, dy1, dx2, dy2, dx3, dy3);
                            i += if rem == 5 { 5 } else { 4 };
                        }
                        horizontal = !horizontal;
                    }
                    self.stack.clear();
                }

                // Subroutine call & return
                10 => {
                    // callsubr (local)
                    let local_subrs = self.local_subrs.ok_or(CffError::InvalidSubrIndex(-1))?;
                    let raw_idx = self.pop("callsubr")? as i32;
                    let biased = raw_idx + subr_bias(local_subrs.len());
                    if biased < 0 || (biased as usize) >= local_subrs.len() {
                        return Err(CffError::InvalidSubrIndex(biased));
                    }
                    if frames.len() >= MAX_SUBR_CALL_DEPTH {
                        return Err(CffError::SubrDepthExceeded);
                    }
                    let subr_code = local_subrs.get(biased as usize)?;
                    frames.push(CallFrame {
                        code: subr_code,
                        pc: 0,
                    });
                }
                29 => {
                    // callgsubr (global)
                    let raw_idx = self.pop("callgsubr")? as i32;
                    let biased = raw_idx + subr_bias(self.global_subrs.len());
                    if biased < 0 || (biased as usize) >= self.global_subrs.len() {
                        return Err(CffError::InvalidSubrIndex(biased));
                    }
                    if frames.len() >= MAX_SUBR_CALL_DEPTH {
                        return Err(CffError::SubrDepthExceeded);
                    }
                    let subr_code = self.global_subrs.get(biased as usize)?;
                    frames.push(CallFrame {
                        code: subr_code,
                        pc: 0,
                    });
                }
                11 => {
                    // return
                    frames.pop();
                }
                14 => {
                    // endchar
                    let has_width = self.stack.len() == 1 || self.stack.len() == 5;
                    self.consume_optional_width(has_width);
                    self.stack.clear();
                    self.close_subpath_if_open();
                    break;
                }

                // 2-byte escape operators (12 xx)
                12 => {
                    let b1 = *frame
                        .code
                        .get(frame.pc)
                        .ok_or(CffError::UnexpectedEof(frame.pc))?;
                    frame.pc += 1;
                    self.exec_escape_op(b1)?;
                }

                other => {
                    return Err(CffError::UnsupportedOperator(u16::from(other)));
                }
            }
        }

        self.close_subpath_if_open();
        Ok(())
    }

    fn exec_escape_op(&mut self, b1: u8) -> Result<(), CffError> {
        match b1 {
            // Logical & arithmetic operators
            3 => {
                // and
                let b = self.pop("and")?;
                let a = self.pop("and")?;
                self.push(if a != 0.0 && b != 0.0 { 1.0 } else { 0.0 })?;
            }
            4 => {
                // or
                let b = self.pop("or")?;
                let a = self.pop("or")?;
                self.push(if a != 0.0 || b != 0.0 { 1.0 } else { 0.0 })?;
            }
            5 => {
                // not
                let a = self.pop("not")?;
                self.push(if a == 0.0 { 1.0 } else { 0.0 })?;
            }
            9 => {
                // abs
                let a = self.pop("abs")?;
                self.push(a.abs())?;
            }
            10 => {
                // add
                let b = self.pop("add")?;
                let a = self.pop("add")?;
                self.push(a + b)?;
            }
            11 => {
                // sub
                let b = self.pop("sub")?;
                let a = self.pop("sub")?;
                self.push(a - b)?;
            }
            12 => {
                // div
                let b = self.pop("div")?;
                let a = self.pop("div")?;
                self.push(if b == 0.0 { 0.0 } else { a / b })?;
            }
            14 => {
                // neg
                let a = self.pop("neg")?;
                self.push(-a)?;
            }
            15 => {
                // eq
                let b = self.pop("eq")?;
                let a = self.pop("eq")?;
                self.push(if (a - b).abs() <= f64::EPSILON {
                    1.0
                } else {
                    0.0
                })?;
            }
            18 => {
                // drop
                let _ = self.pop("drop")?;
            }
            20 => {
                // put: val i -> storage[i] = val
                let i = self.pop("put")? as i32;
                let val = self.pop("put")?;
                if i < 0 || (i as usize) >= TRANSIENT_STORAGE_LEN {
                    return Err(CffError::InvalidStorageIndex(i));
                }
                self.storage[i as usize] = val;
            }
            21 => {
                // get: i -> storage[i]
                let i = self.pop("get")? as i32;
                if i < 0 || (i as usize) >= TRANSIENT_STORAGE_LEN {
                    return Err(CffError::InvalidStorageIndex(i));
                }
                self.push(self.storage[i as usize])?;
            }
            22 => {
                // ifelse: s1 s2 v1 v2 -> (v1 <= v2 ? s1 : s2)
                let v2 = self.pop("ifelse")?;
                let v1 = self.pop("ifelse")?;
                let s2 = self.pop("ifelse")?;
                let s1 = self.pop("ifelse")?;
                self.push(if v1 <= v2 { s1 } else { s2 })?;
            }
            23 => {
                // random: deterministic xorshift32 in (0, 1]
                let mut x = self.prng_state;
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                self.prng_state = x.max(1);
                let val = f64::from(self.prng_state) / f64::from(u32::MAX);
                self.push(val.clamp(1e-6, 1.0))?;
            }
            24 => {
                // mul
                let b = self.pop("mul")?;
                let a = self.pop("mul")?;
                self.push(a * b)?;
            }
            26 => {
                // sqrt
                let a = self.pop("sqrt")?;
                self.push(if a > 0.0 { a.sqrt() } else { 0.0 })?;
            }
            27 => {
                // dup
                let a = *self.stack.last().ok_or(CffError::StackUnderflow("dup"))?;
                self.push(a)?;
            }
            28 => {
                // exch
                let len = self.stack.len();
                if len < 2 {
                    return Err(CffError::StackUnderflow("exch"));
                }
                self.stack.swap(len - 1, len - 2);
            }
            29 => {
                // index
                let i = (self.pop("index")? as i32).max(0) as usize;
                let len = self.stack.len();
                if len == 0 {
                    return Err(CffError::StackUnderflow("index"));
                }
                let idx = len.saturating_sub(1 + i);
                let val = self.stack[idx];
                self.push(val)?;
            }
            30 => {
                // roll: n j
                let j = self.pop("roll")? as i32;
                let n = self.pop("roll")? as i32;
                if n <= 0 || (n as usize) > self.stack.len() {
                    return Err(CffError::StackUnderflow("roll"));
                }
                let n_usize = n as usize;
                let start = self.stack.len() - n_usize;
                let shift = j.rem_euclid(n) as usize;
                self.stack[start..].rotate_right(shift);
            }

            // Flex curve operators (Adobe TN #5177 §4.1)
            34 => {
                // hflex: dx1 dx2 dy2 dx3 dx4 dx5 dx6
                if self.stack.len() < 7 {
                    return Err(CffError::StackUnderflow("hflex"));
                }
                let dx1 = self.stack[0];
                let dx2 = self.stack[1];
                let dy2 = self.stack[2];
                let dx3 = self.stack[3];
                let dx4 = self.stack[4];
                let dx5 = self.stack[5];
                let dx6 = self.stack[6];
                self.stack.clear();
                self.emit_cubic(dx1, 0.0, dx2, dy2, dx3, 0.0);
                self.emit_cubic(dx4, 0.0, dx5, -dy2, dx6, 0.0);
            }
            35 => {
                // flex: dx1 dy1 dx2 dy2 dx3 dy3 dx4 dy4 dx5 dy5 dx6 dy6 fd
                if self.stack.len() < 13 {
                    return Err(CffError::StackUnderflow("flex"));
                }
                let s = &self.stack;
                let c1 = (s[0], s[1], s[2], s[3], s[4], s[5]);
                let c2 = (s[6], s[7], s[8], s[9], s[10], s[11]);
                self.stack.clear();
                self.emit_cubic(c1.0, c1.1, c1.2, c1.3, c1.4, c1.5);
                self.emit_cubic(c2.0, c2.1, c2.2, c2.3, c2.4, c2.5);
            }
            36 => {
                // hflex1: dx1 dy1 dx2 dy2 dx3 dx4 dx5 dy5 dx6
                if self.stack.len() < 9 {
                    return Err(CffError::StackUnderflow("hflex1"));
                }
                let dx1 = self.stack[0];
                let dy1 = self.stack[1];
                let dx2 = self.stack[2];
                let dy2 = self.stack[3];
                let dx3 = self.stack[4];
                let dx4 = self.stack[5];
                let dx5 = self.stack[6];
                let dy5 = self.stack[7];
                let dx6 = self.stack[8];
                self.stack.clear();
                self.emit_cubic(dx1, dy1, dx2, dy2, dx3, 0.0);
                self.emit_cubic(dx4, 0.0, dx5, dy5, dx6, -(dy1 + dy2 + dy5));
            }
            37 => {
                // flex1: dx1 dy1 dx2 dy2 dx3 dy3 dx4 dy4 dx5 dy5 d6
                if self.stack.len() < 11 {
                    return Err(CffError::StackUnderflow("flex1"));
                }
                let s = &self.stack;
                let (dx1, dy1, dx2, dy2, dx3, dy3) = (s[0], s[1], s[2], s[3], s[4], s[5]);
                let (dx4, dy4, dx5, dy5, d6) = (s[6], s[7], s[8], s[9], s[10]);
                let dx = dx1 + dx2 + dx3 + dx4 + dx5;
                let dy = dy1 + dy2 + dy3 + dy4 + dy5;
                let (dx6, dy6) = if dx.abs() > dy.abs() {
                    (d6, -dy)
                } else {
                    (-dx, d6)
                };
                self.stack.clear();
                self.emit_cubic(dx1, dy1, dx2, dy2, dx3, dy3);
                self.emit_cubic(dx4, dy4, dx5, dy5, dx6, dy6);
            }

            other => {
                return Err(CffError::UnsupportedOperator(0x0C00 | u16::from(other)));
            }
        }
        Ok(())
    }
}

#[inline]
fn read_u16_be(data: &[u8], offset: usize) -> Result<u16, CffError> {
    let slice = data
        .get(offset..offset + 2)
        .ok_or(CffError::UnexpectedEof(offset + 2))?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32_be(data: &[u8], offset: usize) -> Result<u32, CffError> {
    let slice = data
        .get(offset..offset + 4)
        .ok_or(CffError::UnexpectedEof(offset + 4))?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_offset(offsets: &[u8], index: usize, off_size: u8) -> Result<usize, CffError> {
    let pos = index * usize::from(off_size);
    let end = pos + usize::from(off_size);
    let slice = offsets.get(pos..end).ok_or(CffError::UnexpectedEof(end))?;
    let mut val = 0usize;
    for &b in slice {
        val = (val << 8) | usize::from(b);
    }
    Ok(val)
}

/// Subset of Adobe CFF Standard Strings (TN #5176 Appendix A) for common SID metadata queries.
fn standard_string(sid: u16) -> Option<&'static str> {
    match sid {
        0 => Some(".notdef"),
        1 => Some("space"),
        388 => Some("Regular"),
        389 => Some("Roman"),
        390 => Some("Semibold"),
        _ => None,
    }
}
