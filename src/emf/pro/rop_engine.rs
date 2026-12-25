//! Complete 256-Opcode MS-GDI Ternary Raster Operation (`ROP3`) Engine.
//!
//! Implements exact bit-parallel 64-bit SWAR (8 bytes per iteration) evaluation for all 256
//! Windows GDI ternary raster operations defined by the 8-bit truth table over `(P, S, D)`:
//!
//! | Truth-table bit | `P` (Pattern) | `S` (Source) | `D` (Dest) |
//! |-----------------|---------------|--------------|------------|
//! | bit 7 (`0x80`)  | 1             | 1            | 1          |
//! | bit 6 (`0x40`)  | 1             | 1            | 0          |
//! | bit 5 (`0x20`)  | 1             | 0            | 1          |
//! | bit 4 (`0x10`)  | 1             | 0            | 0          |
//! | bit 3 (`0x08`)  | 0             | 1            | 1          |
//! | bit 2 (`0x04`)  | 0             | 1            | 0          |
//! | bit 1 (`0x02`)  | 0             | 0            | 1          |
//! | bit 0 (`0x01`)  | 0             | 0            | 0          |
//!
//! Clean-room implementation from public `[MS-WMF]` / `[MS-EMF]` ROP3 truth tables.
//! 100% safe Rust and WASM-compatible.

/// `0` — Fill destination with 0 bits (`BLACKNESS`, GDI `0x00000042`).
pub const ROP3_BLACKNESS: u8 = 0x00;
/// `!(S | D)` — Invert union of source and destination (`NOTSRCERASE`, GDI `0x001100A6`).
pub const ROP3_NOTSRCERASE: u8 = 0x11;
/// `!S` — Copy inverted source (`NOTSRCCOPY`, GDI `0x00330008`).
pub const ROP3_NOTSRCCOPY: u8 = 0x33;
/// `S & !D` — Source AND inverted destination (`SRCERASE`, GDI `0x00440328`).
pub const ROP3_SRCERASE: u8 = 0x44;
/// `!D` — Invert destination (`DSTINVERT`, GDI `0x00550009`).
pub const ROP3_DSTINVERT: u8 = 0x55;
/// `P ^ D` — Pattern XOR destination (`PATINVERT`, GDI `0x005A0049`).
pub const ROP3_PATINVERT: u8 = 0x5A;
/// `S ^ D` — Source XOR destination (`SRCINVERT`, GDI `0x00660046`).
pub const ROP3_SRCINVERT: u8 = 0x66;
/// `S & D` — Source AND destination (`SRCAND`, GDI `0x008800C6`).
pub const ROP3_SRCAND: u8 = 0x88;
/// `D` — Leave destination unchanged (`DSTCOPY` / NOP, GDI `0x00AA0029`).
pub const ROP3_DSTCOPY: u8 = 0xAA;
/// `(!S) | D` — Inverted source OR destination (`MERGEPAINT`, GDI `0x00BB0226`).
pub const ROP3_MERGEPAINT: u8 = 0xBB;
/// `P & S` — Pattern AND source (`MERGECOPY`, GDI `0x00C000CA`).
pub const ROP3_MERGECOPY: u8 = 0xC0;
/// `S` — Copy source directly (`SRCCOPY`, GDI `0x00CC0020`).
pub const ROP3_SRCCOPY: u8 = 0xCC;
/// `S | D` — Source OR destination (`SRCPAINT`, GDI `0x00EE0086`).
pub const ROP3_SRCPAINT: u8 = 0xEE;
/// `P` — Copy pattern directly (`PATCOPY`, GDI `0x00F00021`).
pub const ROP3_PATCOPY: u8 = 0xF0;
/// `P | (!S) | D` — Pattern OR inverted source OR destination (`PATPAINT`, GDI `0x00FB0A09`).
pub const ROP3_PATPAINT: u8 = 0xFB;
/// `1` — Fill destination with 1 bits (`WHITENESS`, GDI `0x00FF0062`).
pub const ROP3_WHITENESS: u8 = 0xFF;

/// Extract the 8-bit ROP3 truth-table index from a 32-bit Windows GDI `TernaryRasterOperation`
/// DWORD (bits `23..=16`, e.g., `0x00CC0020` -> `0xCC`).
#[inline]
pub const fn rop3_index_from_gdi_dword(rop3_dword: u32) -> u8 {
    ((rop3_dword >> 16) & 0xFF) as u8
}

/// Returns `true` if `rop` depends on the pattern operand `P`.
#[inline]
pub const fn rop3_uses_pattern(rop: u8) -> bool {
    (rop >> 4) != (rop & 0x0F)
}

/// Returns `true` if `rop` depends on the source operand `S`.
#[inline]
pub const fn rop3_uses_source(rop: u8) -> bool {
    ((rop & 0xCC) >> 2) != (rop & 0x33)
}

/// Returns `true` if `rop` depends on the destination operand `D`.
#[inline]
pub const fn rop3_uses_dest(rop: u8) -> bool {
    ((rop & 0xAA) >> 1) != (rop & 0x55)
}

/// Precomputed bit-parallel 64-bit Shannon-expansion kernel for any of the 256 ROP3 opcodes.
///
/// Evaluates 64 independent bit-lanes (8 bytes) in 14 branchless bitwise instructions with zero
/// lookup tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rop3Kernel {
    rop: u8,
    m0: u64,
    x01: u64,
    m2: u64,
    x23: u64,
    m4: u64,
    x45: u64,
    m6: u64,
    x67: u64,
}

impl Rop3Kernel {
    /// Build a bit-parallel SWAR kernel from an 8-bit ROP3 truth table.
    #[inline]
    pub const fn new(rop: u8) -> Self {
        let m0 = 0u64.wrapping_sub((rop & 1) as u64);
        let m1 = 0u64.wrapping_sub(((rop >> 1) & 1) as u64);
        let m2 = 0u64.wrapping_sub(((rop >> 2) & 1) as u64);
        let m3 = 0u64.wrapping_sub(((rop >> 3) & 1) as u64);
        let m4 = 0u64.wrapping_sub(((rop >> 4) & 1) as u64);
        let m5 = 0u64.wrapping_sub(((rop >> 5) & 1) as u64);
        let m6 = 0u64.wrapping_sub(((rop >> 6) & 1) as u64);
        let m7 = 0u64.wrapping_sub(((rop >> 7) & 1) as u64);
        Self {
            rop,
            m0,
            x01: m0 ^ m1,
            m2,
            x23: m2 ^ m3,
            m4,
            x45: m4 ^ m5,
            m6,
            x67: m6 ^ m7,
        }
    }

    /// Return the underlying 8-bit ROP3 truth-table opcode.
    #[inline]
    pub const fn opcode(self) -> u8 {
        self.rop
    }

    /// Evaluate 64 bit-lanes (8 bytes) simultaneously in constant time.
    #[inline(always)]
    pub const fn eval_u64(self, pat: u64, src: u64, dst: u64) -> u64 {
        let r00 = self.m0 ^ (dst & self.x01);
        let r01 = self.m2 ^ (dst & self.x23);
        let r10 = self.m4 ^ (dst & self.x45);
        let r11 = self.m6 ^ (dst & self.x67);
        let r0 = r00 ^ (src & (r00 ^ r01));
        let r1 = r10 ^ (src & (r10 ^ r11));
        r0 ^ (pat & (r0 ^ r1))
    }

    /// Evaluate 8 bit-lanes (1 byte) simultaneously.
    #[inline(always)]
    pub const fn eval_u8(self, pat: u8, src: u8, dst: u8) -> u8 {
        self.eval_u64(pat as u64, src as u64, dst as u64) as u8
    }
}

/// Evaluate any of the 256 MS-GDI ternary ROP3 opcodes bitwise across a single byte.
#[inline]
pub const fn eval_rop3_u8(rop: u8, pat: u8, src: u8, dst: u8) -> u8 {
    let m0 = 0u8.wrapping_sub(rop & 1);
    let m1 = 0u8.wrapping_sub((rop >> 1) & 1);
    let m2 = 0u8.wrapping_sub((rop >> 2) & 1);
    let m3 = 0u8.wrapping_sub((rop >> 3) & 1);
    let m4 = 0u8.wrapping_sub((rop >> 4) & 1);
    let m5 = 0u8.wrapping_sub((rop >> 5) & 1);
    let m6 = 0u8.wrapping_sub((rop >> 6) & 1);
    let m7 = 0u8.wrapping_sub((rop >> 7) & 1);

    let r00 = m0 ^ (dst & (m0 ^ m1));
    let r01 = m2 ^ (dst & (m2 ^ m3));
    let r10 = m4 ^ (dst & (m4 ^ m5));
    let r11 = m6 ^ (dst & (m6 ^ m7));
    let r0 = r00 ^ (src & (r00 ^ r01));
    let r1 = r10 ^ (src & (r10 ^ r11));
    r0 ^ (pat & (r0 ^ r1))
}

/// Evaluate any of the 256 MS-GDI ternary ROP3 opcodes bit-parallel across 64 bits (8 bytes).
#[inline]
pub const fn eval_rop3_u64(rop: u8, pat: u64, src: u64, dst: u64) -> u64 {
    Rop3Kernel::new(rop).eval_u64(pat, src, dst)
}

/// Apply any of the 256 MS-GDI ternary ROP3 opcodes across byte buffers using 8-byte-at-a-time
/// `u64` SWAR processing.
///
/// Unused input buffers (per [`rop3_uses_pattern`] / [`rop3_uses_source`]) may be empty without
/// restricting the processed length. When a required buffer is shorter than `dst`, processing
/// safely clamps to the minimum available length.
pub fn apply_rop3_buffer(rop: u8, pat: &[u8], src: &[u8], dst: &mut [u8]) {
    let uses_p = rop3_uses_pattern(rop);
    let uses_s = rop3_uses_source(rop);

    let mut len = dst.len();
    if uses_p {
        len = len.min(pat.len());
    }
    if uses_s {
        len = len.min(src.len());
    }
    if len == 0 {
        return;
    }

    let dst = &mut dst[..len];

    // Fast-path specializations for the highest-frequency GDI raster opcodes.
    match rop {
        ROP3_BLACKNESS => {
            dst.fill(0x00);
            return;
        }
        ROP3_WHITENESS => {
            dst.fill(0xFF);
            return;
        }
        ROP3_DSTCOPY => {
            return;
        }
        ROP3_SRCCOPY => {
            dst.copy_from_slice(&src[..len]);
            return;
        }
        ROP3_PATCOPY => {
            dst.copy_from_slice(&pat[..len]);
            return;
        }
        ROP3_DSTINVERT => {
            apply_unary_dst(dst, |d| !d);
            return;
        }
        ROP3_NOTSRCCOPY => {
            apply_binary_src_dst(&src[..len], dst, |s, _| !s);
            return;
        }
        ROP3_SRCPAINT => {
            apply_binary_src_dst(&src[..len], dst, |s, d| s | d);
            return;
        }
        ROP3_SRCAND => {
            apply_binary_src_dst(&src[..len], dst, |s, d| s & d);
            return;
        }
        ROP3_SRCINVERT => {
            apply_binary_src_dst(&src[..len], dst, |s, d| s ^ d);
            return;
        }
        ROP3_SRCERASE => {
            apply_binary_src_dst(&src[..len], dst, |s, d| s & !d);
            return;
        }
        ROP3_NOTSRCERASE => {
            apply_binary_src_dst(&src[..len], dst, |s, d| !(s | d));
            return;
        }
        ROP3_MERGEPAINT => {
            apply_binary_src_dst(&src[..len], dst, |s, d| (!s) | d);
            return;
        }
        ROP3_PATINVERT => {
            apply_binary_src_dst(&pat[..len], dst, |p, d| p ^ d);
            return;
        }
        _ => {}
    }

    // General bit-parallel 64-bit SWAR path covering all remaining ROP3 opcodes.
    let kernel = Rop3Kernel::new(rop);
    let pat_slice = if uses_p { &pat[..len] } else { &[] };
    let src_slice = if uses_s { &src[..len] } else { &[] };

    match (uses_p, uses_s) {
        (true, true) => {
            let (p_chunks, p_rem) = pat_slice.as_chunks::<8>();
            let (s_chunks, s_rem) = src_slice.as_chunks::<8>();
            let (d_chunks, d_rem) = dst.as_chunks_mut::<8>();
            for ((&pc, &sc), dc) in p_chunks
                .iter()
                .zip(s_chunks.iter())
                .zip(d_chunks.iter_mut())
            {
                let out = kernel.eval_u64(
                    u64::from_ne_bytes(pc),
                    u64::from_ne_bytes(sc),
                    u64::from_ne_bytes(*dc),
                );
                *dc = out.to_ne_bytes();
            }
            for ((&p, &s), d) in p_rem.iter().zip(s_rem.iter()).zip(d_rem.iter_mut()) {
                *d = kernel.eval_u8(p, s, *d);
            }
        }
        (true, false) => {
            let (p_chunks, p_rem) = pat_slice.as_chunks::<8>();
            let (d_chunks, d_rem) = dst.as_chunks_mut::<8>();
            for (&pc, dc) in p_chunks.iter().zip(d_chunks.iter_mut()) {
                let out = kernel.eval_u64(u64::from_ne_bytes(pc), 0, u64::from_ne_bytes(*dc));
                *dc = out.to_ne_bytes();
            }
            for (&p, d) in p_rem.iter().zip(d_rem.iter_mut()) {
                *d = kernel.eval_u8(p, 0, *d);
            }
        }
        (false, true) => {
            let (s_chunks, s_rem) = src_slice.as_chunks::<8>();
            let (d_chunks, d_rem) = dst.as_chunks_mut::<8>();
            for (&sc, dc) in s_chunks.iter().zip(d_chunks.iter_mut()) {
                let out = kernel.eval_u64(0, u64::from_ne_bytes(sc), u64::from_ne_bytes(*dc));
                *dc = out.to_ne_bytes();
            }
            for (&s, d) in s_rem.iter().zip(d_rem.iter_mut()) {
                *d = kernel.eval_u8(0, s, *d);
            }
        }
        (false, false) => {
            let (d_chunks, d_rem) = dst.as_chunks_mut::<8>();
            for dc in d_chunks {
                let out = kernel.eval_u64(0, 0, u64::from_ne_bytes(*dc));
                *dc = out.to_ne_bytes();
            }
            for byte in d_rem {
                *byte = kernel.eval_u8(0, 0, *byte);
            }
        }
    }
}

/// Apply any ROP3 opcode to RGBA8 buffers using a constant 4-byte pattern pixel (`[R, G, B, A]`),
/// processing 2 pixels (8 bytes) per `u64` SWAR step without allocating a pattern buffer.
pub fn apply_rop3_solid_pattern_rgba(rop: u8, pat_rgba: [u8; 4], src: &[u8], dst: &mut [u8]) {
    let uses_s = rop3_uses_source(rop);
    let len = if uses_s {
        dst.len().min(src.len())
    } else {
        dst.len()
    };
    if len == 0 {
        return;
    }

    let pat8 = [
        pat_rgba[0],
        pat_rgba[1],
        pat_rgba[2],
        pat_rgba[3],
        pat_rgba[0],
        pat_rgba[1],
        pat_rgba[2],
        pat_rgba[3],
    ];
    let pat64 = u64::from_ne_bytes(pat8);
    let kernel = Rop3Kernel::new(rop);
    let dst = &mut dst[..len];
    let swar_end = (len / 8) * 8;

    if uses_s {
        let src = &src[..len];
        let (s_chunks, s_rem) = src.as_chunks::<8>();
        let (d_chunks, d_rem) = dst.as_chunks_mut::<8>();
        for (&sc, dc) in s_chunks.iter().zip(d_chunks.iter_mut()) {
            *dc = kernel
                .eval_u64(pat64, u64::from_ne_bytes(sc), u64::from_ne_bytes(*dc))
                .to_ne_bytes();
        }
        for (i, (&s, d)) in s_rem.iter().zip(d_rem.iter_mut()).enumerate() {
            *d = kernel.eval_u8(pat_rgba[(swar_end + i) & 3], s, *d);
        }
    } else {
        let (d_chunks, d_rem) = dst.as_chunks_mut::<8>();
        for dc in d_chunks {
            *dc = kernel
                .eval_u64(pat64, 0, u64::from_ne_bytes(*dc))
                .to_ne_bytes();
        }
        for (i, byte) in d_rem.iter_mut().enumerate() {
            *byte = kernel.eval_u8(pat_rgba[(swar_end + i) & 3], 0, *byte);
        }
    }
}

#[inline]
fn apply_unary_dst(dst: &mut [u8], f: impl Fn(u64) -> u64) {
    let (d_chunks, d_rem) = dst.as_chunks_mut::<8>();
    for dc in d_chunks {
        *dc = f(u64::from_ne_bytes(*dc)).to_ne_bytes();
    }
    for byte in d_rem {
        *byte = f(*byte as u64) as u8;
    }
}

#[inline]
fn apply_binary_src_dst(src: &[u8], dst: &mut [u8], f: impl Fn(u64, u64) -> u64) {
    let (s_chunks, s_rem) = src.as_chunks::<8>();
    let (d_chunks, d_rem) = dst.as_chunks_mut::<8>();
    for (&sc, dc) in s_chunks.iter().zip(d_chunks.iter_mut()) {
        *dc = f(u64::from_ne_bytes(sc), u64::from_ne_bytes(*dc)).to_ne_bytes();
    }
    for (&s, d) in s_rem.iter().zip(d_rem.iter_mut()) {
        *d = f(s as u64, *d as u64) as u8;
    }
}
