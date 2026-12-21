// SPDX-License-Identifier: Apache-2.0

//! Apple AMX v2 Hardware 4-bit LUT Dequantization (`MATINT` `INDEXED_LOAD`) and
//! XNOR-Net 1-bit Binary Matrix Multiply (`MATINT` ALU mode 9) Compute Engine.
//!
//! Hardware-verified Apple M2 Ultra AMX v2 quantized microkernels utilizing
//! M2's 4-register 256-byte `LDX`/`LDY` (`LDST_MULTIPLE | LDST_MULTIPLE_MEANS_FOUR`):
//! - `INT4-LUT -> INT32` (`MATINT` indexed 4-bit LUT in `X7`, ALU mode 8, mode 10, `16x64` tile):
//!   0.5 bytes/weight (`2x` lower weight bandwidth than INT8), 1 quad `LDX` + 1 pair `LDY`
//!   per 8 `k`-steps (`16,384` OPS), bit-exact `i32` accumulation (zero overflow up to `K=131,072`).
//! - `INT4-LUT -> INT16` (`MATINT` indexed 4-bit LUT in `X7`, ALU mode 8, mode 0, `32x64` tile):
//!   0.5 bytes/weight, 1 quad `LDX` + 2 pair `LDY` per 8 `k`-steps (`32,768` OPS).
//! - `XNOR 1-bit -> INT16` (`MATINT` ALU mode 9, mode 0, `32x64` tile):
//!   `z += popcnt16(~(x ^ y))`, 1 quad `LDY` + 2 quad `LDX` per 4 `u16` bit-words (`64` binary `K`
//!   dimensions = `262,144` 1-bit OPS per loop iteration; zero overflow up to `K_bits=32,767`).
//! - `XNOR 1-bit -> INT32` (`MATINT` ALU mode 9, mode 3, `32x32` tile):
//!   `z += popcnt16(~(x ^ y))`, 2 quad `LDY` + 2 quad `LDX` per 8 `u16` bit-words (`128` binary `K`
//!   dimensions = `262,144` 1-bit OPS per loop iteration; zero overflow up to `K_bits=2^31-1`).
//!
//! Pure functional core: zero filesystem or wall-clock I/O.

use crate::apple_amx::{AmxBackend, GemmDims, partition_rows, pin_current_thread_to_cpu};

/// Default symmetric signed 4-bit quantization codebook (`[-8, 7]`) loaded into `X7`.
pub const DEFAULT_INT4_LUT: [i8; 16] = [
    -8, -7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7,
];

/// 256-byte aligned 4-register block (`4 x 64B`) for Apple M2 4-register `LDX`/`LDY`.
#[cfg(target_arch = "aarch64")]
#[repr(align(256))]
#[derive(Clone, Copy)]
struct AlignedU8Quad([u8; 256]);

/// 256-byte aligned 4-register `u16` block (`4 x 32` `u16`) for M2 4-register `LDX`/`LDY`.
#[cfg(target_arch = "aarch64")]
#[repr(align(256))]
#[derive(Clone, Copy)]
struct AlignedU16Quad([u16; 128]);

/// 128-byte aligned pair of 64-byte `i8` vectors (for AMX `LDY` pair loads).
#[cfg(target_arch = "aarch64")]
#[repr(align(128))]
#[derive(Clone, Copy)]
struct AlignedI8Pair([i8; 128]);

/// 64-byte aligned LUT register (`X7`, first 16 bytes hold the 16-entry `i8` palette).
#[cfg(target_arch = "aarch64")]
#[repr(align(64))]
#[derive(Clone, Copy)]
struct AlignedLutReg([i8; 64]);

/// 64-byte aligned 16-element `i32` row (for AMX `STZ` stores).
#[cfg(target_arch = "aarch64")]
#[repr(align(64))]
#[derive(Clone, Copy)]
struct AlignedI32Row([i32; 16]);

/// 64-byte aligned 32-element `i16` row (for AMX `STZ` stores).
#[cfg(target_arch = "aarch64")]
#[repr(align(64))]
#[derive(Clone, Copy)]
struct AlignedI16Row([i16; 32]);

/// 128-byte aligned 64-row Z-register dump buffer (enables `PAIR_BIT` `STZ`).
#[cfg(target_arch = "aarch64")]
#[repr(align(128))]
struct AlignedZ64<T>([T; 64]);

/// Deterministic 4-bit weight index matrix (`[k, n]`, values in `0..16`).
pub fn deterministic_u4_indices(rows: usize, cols: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut out = Vec::with_capacity(rows * cols);
    for _ in 0..(rows * cols) {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out.push(((state >> 32) & 0x0F) as u8);
    }
    out
}

/// Deterministic packed 16-bit binary matrix (`[rows, cols]` of `u16` bit-words).
pub fn deterministic_u16_bits(rows: usize, cols: usize, seed: u64) -> Vec<u16> {
    let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut out = Vec::with_capacity(rows * cols);
    for _ in 0..(rows * cols) {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out.push(((state >> 32) & 0xFFFF) as u16);
    }
    out
}

/// Portable scalar reference for `INT8 x INT4-LUT -> INT32`.
pub fn gemm_i8_u4lut_i32_scalar(
    a: &[i8],
    b_idx: &[u8],
    lut: &[i8; 16],
    c: &mut [i32],
    m: usize,
    n: usize,
    k: usize,
) {
    assert_eq!(a.len(), m * k);
    assert_eq!(b_idx.len(), k * n);
    assert_eq!(c.len(), m * n);
    c.fill(0);
    for i in 0..m {
        let a_row = &a[i * k..(i + 1) * k];
        let c_row = &mut c[i * n..(i + 1) * n];
        for (p, &a_ip) in a_row.iter().enumerate() {
            let av = i32::from(a_ip);
            let b_row = &b_idx[p * n..(p + 1) * n];
            for (dst, &idx) in c_row.iter_mut().zip(b_row.iter()) {
                *dst += av * i32::from(lut[(idx & 0x0F) as usize]);
            }
        }
    }
}

/// Portable scalar reference for `INT8 x INT4-LUT -> INT16` (wrapping).
pub fn gemm_i8_u4lut_i16_scalar(
    a: &[i8],
    b_idx: &[u8],
    lut: &[i8; 16],
    c: &mut [i16],
    m: usize,
    n: usize,
    k: usize,
) {
    assert_eq!(a.len(), m * k);
    assert_eq!(b_idx.len(), k * n);
    assert_eq!(c.len(), m * n);
    c.fill(0);
    for i in 0..m {
        let a_row = &a[i * k..(i + 1) * k];
        let c_row = &mut c[i * n..(i + 1) * n];
        for (p, &a_ip) in a_row.iter().enumerate() {
            let av = i16::from(a_ip);
            let b_row = &b_idx[p * n..(p + 1) * n];
            for (dst, &idx) in c_row.iter_mut().zip(b_row.iter()) {
                *dst = dst.wrapping_add(av.wrapping_mul(i16::from(lut[(idx & 0x0F) as usize])));
            }
        }
    }
}

/// Portable scalar reference for XNOR-Net 1-bit binary GEMM (`u16 x u16 -> i16`).
/// `a` is `[m, k_words]` (`u16`), `b` is `[k_words, n]` (`u16`), accumulating
/// `popcnt16(~(a[i, p] ^ b[p, j]))` across `k_words` (`k_bits = 16 * k_words`).
pub fn gemm_xnor1b_i16_scalar(
    a: &[u16],
    b: &[u16],
    c: &mut [i16],
    m: usize,
    n: usize,
    k_words: usize,
) {
    assert_eq!(a.len(), m * k_words);
    assert_eq!(b.len(), k_words * n);
    assert_eq!(c.len(), m * n);
    c.fill(0);
    for i in 0..m {
        let a_row = &a[i * k_words..(i + 1) * k_words];
        let c_row = &mut c[i * n..(i + 1) * n];
        for (p, &aw) in a_row.iter().enumerate() {
            let b_row = &b[p * n..(p + 1) * n];
            for (dst, &bw) in c_row.iter_mut().zip(b_row.iter()) {
                let matches = (!(aw ^ bw)).count_ones() as i16;
                *dst = dst.wrapping_add(matches);
            }
        }
    }
}

/// Portable scalar reference for XNOR-Net 1-bit binary GEMM (`u16 x u16 -> i32`).
pub fn gemm_xnor1b_i32_scalar(
    a: &[u16],
    b: &[u16],
    c: &mut [i32],
    m: usize,
    n: usize,
    k_words: usize,
) {
    assert_eq!(a.len(), m * k_words);
    assert_eq!(b.len(), k_words * n);
    assert_eq!(c.len(), m * n);
    c.fill(0);
    for i in 0..m {
        let a_row = &a[i * k_words..(i + 1) * k_words];
        let c_row = &mut c[i * n..(i + 1) * n];
        for (p, &aw) in a_row.iter().enumerate() {
            let b_row = &b[p * n..(p + 1) * n];
            for (dst, &bw) in c_row.iter_mut().zip(b_row.iter()) {
                let matches = (!(aw ^ bw)).count_ones() as i32;
                *dst += matches;
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
fn pack_all_a_i8_16x8(a: &[i8], m: usize, k: usize) -> Vec<AlignedI8Pair> {
    let m_tiles = m.div_ceil(16);
    let k_octs = k.div_ceil(8);
    let mut out = vec![AlignedI8Pair([0i8; 128]); m_tiles * k_octs];
    const OCT_BLOCK: usize = 32;
    for mt in 0..m_tiles {
        let m0 = mt * 16;
        let rows = (m - m0).min(16);
        let panel = &mut out[mt * k_octs..(mt + 1) * k_octs];
        let mut o0 = 0usize;
        while o0 < k_octs {
            let o_end = (o0 + OCT_BLOCK).min(k_octs);
            for r in 0..rows {
                let src = &a[(m0 + r) * k..(m0 + r + 1) * k];
                for (o, slot) in panel[o0..o_end].iter_mut().enumerate() {
                    let p0 = (o0 + o) * 8;
                    let dst = &mut slot.0;
                    let rem = k.saturating_sub(p0);
                    if rem >= 8 {
                        let lo = 4 * r;
                        dst[lo] = src[p0];
                        dst[lo + 1] = src[p0 + 1];
                        dst[lo + 2] = src[p0 + 2];
                        dst[lo + 3] = src[p0 + 3];
                        let hi = 64 + 4 * r;
                        dst[hi] = src[p0 + 4];
                        dst[hi + 1] = src[p0 + 5];
                        dst[hi + 2] = src[p0 + 6];
                        dst[hi + 3] = src[p0 + 7];
                    } else {
                        for s in 0..rem {
                            let idx = if s < 4 { 4 * r + s } else { 64 + 4 * r + (s - 4) };
                            dst[idx] = src[p0 + s];
                        }
                    }
                }
            }
            o0 = o_end;
        }
    }
    out
}

#[cfg(target_arch = "aarch64")]
fn pack_all_a_i8_32x4(a: &[i8], m: usize, k: usize) -> Vec<AlignedI8Pair> {
    let m_tiles = m.div_ceil(32);
    let k_quads = k.div_ceil(4);
    let mut out = vec![AlignedI8Pair([0i8; 128]); m_tiles * k_quads];
    const QUAD_BLOCK: usize = 32;
    for mt in 0..m_tiles {
        let m0 = mt * 32;
        let rows = (m - m0).min(32);
        let panel = &mut out[mt * k_quads..(mt + 1) * k_quads];
        let mut q0 = 0usize;
        while q0 < k_quads {
            let q_end = (q0 + QUAD_BLOCK).min(k_quads);
            for r in 0..rows {
                let src = &a[(m0 + r) * k..(m0 + r + 1) * k];
                for (q, slot) in panel[q0..q_end].iter_mut().enumerate() {
                    let p0 = (q0 + q) * 4;
                    let dst = &mut slot.0;
                    let rem = k.saturating_sub(p0);
                    if rem >= 4 {
                        let lo = 2 * r;
                        dst[lo] = src[p0];
                        dst[lo + 1] = src[p0 + 1];
                        let hi = 64 + 2 * r;
                        dst[hi] = src[p0 + 2];
                        dst[hi + 1] = src[p0 + 3];
                    } else {
                        for s in 0..rem {
                            let idx = if s < 2 { 2 * r + s } else { 64 + 2 * r + (s - 2) };
                            dst[idx] = src[p0 + s];
                        }
                    }
                }
            }
            q0 = q_end;
        }
    }
    out
}

/// Pack 4-bit weight indices `B_idx[k, n]` into 256-byte `AlignedU8Quad` blocks:
/// each 256B block holds **8 consecutive `k`-steps × 64 columns** (32 bytes/k-step,
/// 2 nibbles/byte: low nibble = even col, high nibble = odd col) for single-instruction
/// Apple M2 4-register `LDX` (`X0..X3`)!
#[cfg(target_arch = "aarch64")]
fn pack_b_u4_64_octs_slice(b_idx: &[u8], n: usize, k: usize, nt_start: usize, chunk: &mut [AlignedU8Quad]) {
    let k_octs = k.div_ceil(8);
    let nt_count = chunk.len() / k_octs;
    for local_nt in 0..nt_count {
        let nt = nt_start + local_nt;
        let n0 = nt * 64;
        let cols = (n - n0).min(64);
        let dst_panel = &mut chunk[local_nt * k_octs..(local_nt + 1) * k_octs];
        for (o, slot) in dst_panel.iter_mut().enumerate() {
            let p0 = o * 8;
            let k_rem = k.saturating_sub(p0).min(8);
            for s in 0..k_rem {
                let src = &b_idx[(p0 + s) * n + n0..(p0 + s) * n + n0 + cols];
                let out_slice = &mut slot.0[s * 32..s * 32 + 32];
                let pairs = cols / 2;
                for (g, dst_b) in out_slice[..pairs].iter_mut().enumerate() {
                    let lo = src[2 * g] & 0x0F;
                    let hi = src[2 * g + 1] & 0x0F;
                    *dst_b = lo | (hi << 4);
                }
                if (cols & 1) == 1 {
                    out_slice[pairs] = src[cols - 1] & 0x0F;
                }
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
fn pack_all_b_u4_64_octs_parallel(
    b_idx: &[u8],
    n: usize,
    k: usize,
    cluster_cpus: &[usize],
) -> Vec<AlignedU8Quad> {
    let n_tiles = n.div_ceil(64);
    let k_octs = k.div_ceil(8);
    let mut out = vec![AlignedU8Quad([0u8; 256]); n_tiles * k_octs];
    let workers = cluster_cpus.len().max(1).min(n_tiles.max(1));
    if workers <= 1 {
        pack_b_u4_64_octs_slice(b_idx, n, k, 0, &mut out);
        return out;
    }
    let tiles_per = n_tiles.div_ceil(workers);
    std::thread::scope(|scope| {
        for (idx, chunk) in out.chunks_mut(tiles_per * k_octs).enumerate() {
            let nt_start = idx * tiles_per;
            let cpu = cluster_cpus[idx % cluster_cpus.len()];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                pack_b_u4_64_octs_slice(b_idx, n, k, nt_start, chunk);
            });
        }
    });
    out
}

/// Pre-packed 4-bit LUT weight matrix `B` (`0.5` bytes/weight!) + 16-entry `i8` palette.
pub struct PackedU4LutB {
    n: usize,
    k: usize,
    lut: [i8; 16],
    #[cfg(target_arch = "aarch64")]
    panels: Vec<AlignedU8Quad>,
    #[cfg(not(target_arch = "aarch64"))]
    raw_idx: Vec<u8>,
}

impl PackedU4LutB {
    pub fn pack(b_idx: &[u8], lut: [i8; 16], n: usize, k: usize, cluster_cpus: &[usize]) -> Self {
        assert_eq!(b_idx.len(), k * n);
        #[cfg(target_arch = "aarch64")]
        {
            Self {
                n,
                k,
                lut,
                panels: pack_all_b_u4_64_octs_parallel(b_idx, n, k, cluster_cpus),
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = cluster_cpus;
            Self {
                n,
                k,
                lut,
                raw_idx: b_idx.to_vec(),
            }
        }
    }
}

/// Pack `A[m, k_words]` (`u16` XNOR bit-words) into 256B `AlignedU16Quad` blocks
/// (4 consecutive `k_words` × 32 rows per 256B block) for M2 4-register `LDY`.
#[cfg(target_arch = "aarch64")]
fn pack_all_a_u16_32_quads(a: &[u16], m: usize, k_words: usize) -> Vec<AlignedU16Quad> {
    let m_tiles = m.div_ceil(32);
    let k_quads = k_words.div_ceil(4);
    let mut out = vec![AlignedU16Quad([0u16; 128]); m_tiles * k_quads];
    const Q_BLOCK: usize = 32;
    for mt in 0..m_tiles {
        let m0 = mt * 32;
        let rows = (m - m0).min(32);
        let panel = &mut out[mt * k_quads..(mt + 1) * k_quads];
        let mut q0 = 0usize;
        while q0 < k_quads {
            let q_end = (q0 + Q_BLOCK).min(k_quads);
            for r in 0..rows {
                let src = &a[(m0 + r) * k_words..(m0 + r + 1) * k_words];
                for (q, slot) in panel[q0..q_end].iter_mut().enumerate() {
                    let p0 = (q0 + q) * 4;
                    let rem = k_words.saturating_sub(p0).min(4);
                    for s in 0..rem {
                        slot.0[s * 32 + r] = src[p0 + s];
                    }
                }
            }
            q0 = q_end;
        }
    }
    out
}

/// Pack `B[k_words, n]` (`u16`) into 64-col panels of 256B `AlignedU16Quad` blocks
/// (2 `k_words` × 64 cols = 256 bytes per block) for M2 4-register `LDX` (`32x64` XNOR `i16`).
#[cfg(target_arch = "aarch64")]
fn pack_all_b_u16_64_quads_parallel(
    b: &[u16],
    n: usize,
    k_words: usize,
    cluster_cpus: &[usize],
) -> Vec<AlignedU16Quad> {
    let n_tiles = n.div_ceil(64);
    let k_pairs = k_words.div_ceil(2);
    let mut out = vec![AlignedU16Quad([0u16; 128]); n_tiles * k_pairs];
    let workers = cluster_cpus.len().max(1).min(n_tiles.max(1));
    let tiles_per = n_tiles.div_ceil(workers);
    std::thread::scope(|scope| {
        for (idx, chunk) in out.chunks_mut(tiles_per * k_pairs).enumerate() {
            let nt_start = idx * tiles_per;
            let nt_count = chunk.len() / k_pairs;
            let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                for local_nt in 0..nt_count {
                    let nt = nt_start + local_nt;
                    let n0 = nt * 64;
                    let cols = (n - n0).min(64);
                    let dst_panel = &mut chunk[local_nt * k_pairs..(local_nt + 1) * k_pairs];
                    for (kp, slot) in dst_panel.iter_mut().enumerate() {
                        let p0 = kp * 2;
                        slot.0[..cols]
                            .copy_from_slice(&b[p0 * n + n0..p0 * n + n0 + cols]);
                        if p0 + 1 < k_words {
                            slot.0[64..64 + cols]
                                .copy_from_slice(&b[(p0 + 1) * n + n0..(p0 + 1) * n + n0 + cols]);
                        }
                    }
                }
            });
        }
    });
    out
}

/// Pack `B[k_words, n]` (`u16`) into 32-col panels of 256B `AlignedU16Quad` blocks
/// (4 `k_words` × 32 cols = 256 bytes per block) for M2 4-register `LDX` (`32x32` XNOR `i32`).
#[cfg(target_arch = "aarch64")]
fn pack_all_b_u16_32_quads_parallel(
    b: &[u16],
    n: usize,
    k_words: usize,
    cluster_cpus: &[usize],
) -> Vec<AlignedU16Quad> {
    let n_tiles = n.div_ceil(32);
    let k_quads = k_words.div_ceil(4);
    let mut out = vec![AlignedU16Quad([0u16; 128]); n_tiles * k_quads];
    let workers = cluster_cpus.len().max(1).min(n_tiles.max(1));
    let tiles_per = n_tiles.div_ceil(workers);
    std::thread::scope(|scope| {
        for (idx, chunk) in out.chunks_mut(tiles_per * k_quads).enumerate() {
            let nt_start = idx * tiles_per;
            let nt_count = chunk.len() / k_quads;
            let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                for local_nt in 0..nt_count {
                    let nt = nt_start + local_nt;
                    let n0 = nt * 32;
                    let cols = (n - n0).min(32);
                    let dst_panel = &mut chunk[local_nt * k_quads..(local_nt + 1) * k_quads];
                    for (q, slot) in dst_panel.iter_mut().enumerate() {
                        let p0 = q * 4;
                        let rem = k_words.saturating_sub(p0).min(4);
                        for s in 0..rem {
                            slot.0[s * 32..s * 32 + cols]
                                .copy_from_slice(&b[(p0 + s) * n + n0..(p0 + s) * n + n0 + cols]);
                        }
                    }
                }
            });
        }
    });
    out
}

/// Pre-packed 64-col XNOR-Net 1-bit binary weight matrix `B` (`32x64` `i16` kernel).
pub struct PackedXnor64B {
    n: usize,
    k_words: usize,
    #[cfg(target_arch = "aarch64")]
    panels: Vec<AlignedU16Quad>,
    #[cfg(not(target_arch = "aarch64"))]
    raw: Vec<u16>,
}

impl PackedXnor64B {
    pub fn pack(b: &[u16], n: usize, k_words: usize, cluster_cpus: &[usize]) -> Self {
        assert_eq!(b.len(), k_words * n);
        #[cfg(target_arch = "aarch64")]
        {
            Self {
                n,
                k_words,
                panels: pack_all_b_u16_64_quads_parallel(b, n, k_words, cluster_cpus),
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = cluster_cpus;
            Self {
                n,
                k_words,
                raw: b.to_vec(),
            }
        }
    }
}

/// Pre-packed 32-col XNOR-Net 1-bit binary weight matrix `B` (`32x32` `i32` kernel).
pub struct PackedXnor32B {
    n: usize,
    k_words: usize,
    #[cfg(target_arch = "aarch64")]
    panels: Vec<AlignedU16Quad>,
    #[cfg(not(target_arch = "aarch64"))]
    raw: Vec<u16>,
}

impl PackedXnor32B {
    pub fn pack(b: &[u16], n: usize, k_words: usize, cluster_cpus: &[usize]) -> Self {
        assert_eq!(b.len(), k_words * n);
        #[cfg(target_arch = "aarch64")]
        {
            Self {
                n,
                k_words,
                panels: pack_all_b_u16_32_quads_parallel(b, n, k_words, cluster_cpus),
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = cluster_cpus;
            Self {
                n,
                k_words,
                raw: b.to_vec(),
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
mod hw {
    use super::{
        AlignedI8Pair, AlignedI16Row, AlignedI32Row, AlignedLutReg, AlignedU8Quad, AlignedU16Quad,
        AlignedZ64,
    };
    use core::arch::asm;

    const PAIR_BIT: u64 = 1u64 << 62;
    const QUAD_BIT: u64 = (1u64 << 62) | (1u64 << 60);
    const ZERO_Z_FMA32: u64 = (1u64 << 27) | (1u64 << 28) | (1u64 << 29);

    // MATINT (op=20): 0x00201280 | gpr
    // Hardware 4-bit LUT dequantization (INDEXED_LOAD=bit 53, ALU8=bit 54, 4BIT=bit 48, LUT=X7=7<<49):
    const MATINT_U4LUT_I32_BASE: u64 = (1u64 << 63)
        | (1u64 << 54)
        | (1u64 << 53)
        | (7u64 << 49)
        | (1u64 << 48)
        | (10u64 << 42)
        | (1u64 << 26);

    const MATINT_U4LUT_I16_BASE: u64 = (1u64 << 63)
        | (1u64 << 54)
        | (1u64 << 53)
        | (7u64 << 49)
        | (1u64 << 48)
        | (1u64 << 26);

    // XNOR-Net 1-bit binary GEMM (ALU mode 9 = 9<<47):
    //   mode 0 (bits 45:42 = 0): u16 x u16 -> i16 (32x32 per op, z_row in bit 20 -> 32x64 tile)
    //   mode 3 (bits 45:42 = 3): u16 x u16 -> i32 (32x32 interleaved pairs, all 64 Z-rows)
    const MATINT_XNOR_I16_BASE: u64 = 9u64 << 47;
    const MATINT_XNOR_I32_BASE: u64 = (9u64 << 47) | (3u64 << 42);

    const fn matint_op(base: u64, z_row: u64, y_off: u64, x_off: u64) -> u64 {
        base | ((z_row & 3) << 20) | ((x_off & 0x1FF) << 10) | (y_off & 0x1FF)
    }

    #[inline(always)]
    unsafe fn amx_zero_z() {
        const Z0: u64 = ZERO_Z_FMA32;
        const Z1: u64 = ZERO_Z_FMA32 | (1u64 << 20);
        const Z2: u64 = ZERO_Z_FMA32 | (2u64 << 20);
        const Z3: u64 = ZERO_Z_FMA32 | (3u64 << 20);
        // SAFETY: Caller has active AMX state (`AMX_SET`).
        unsafe {
            asm!(
                ".inst 0x00201184",
                ".inst 0x00201185",
                ".inst 0x00201186",
                ".inst 0x00201187",
                in("x4") Z0,
                in("x5") Z1,
                in("x6") Z2,
                in("x7") Z3,
                options(nostack)
            );
        }
    }

    /// Hardware 4-bit LUT dequantization `INT8 x INT4-LUT -> INT32` (`16x64` tile).
    /// Only **1 M2 quad `LDX` (256B) + 1 pair `LDY` (128B)** per 8 `k`-steps (`16,384` OPS)!
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_i8_u4lut_i32_packed(
        a_packed: &[AlignedI8Pair],
        b_packed: &[AlignedU8Quad],
        lut: &[i8; 16],
        c: &mut [i32],
        m: usize,
        n: usize,
        k: usize,
    ) {
        let m_tiles = m.div_ceil(16);
        let n_tiles = n.div_ceil(64);
        let k_octs = k.div_ceil(8);
        let mut out_z = AlignedZ64([AlignedI32Row([0i32; 16]); 64]);
        let mut lut_reg = AlignedLutReg([0i8; 64]);
        lut_reg.0[..16].copy_from_slice(lut);

        const OP0: u64 = matint_op(MATINT_U4LUT_I32_BASE, 0, 0, 0);
        const OP1: u64 = matint_op(MATINT_U4LUT_I32_BASE, 0, 1, 32);
        const OP2: u64 = matint_op(MATINT_U4LUT_I32_BASE, 0, 2, 64);
        const OP3: u64 = matint_op(MATINT_U4LUT_I32_BASE, 0, 3, 96);
        const OP4: u64 = matint_op(MATINT_U4LUT_I32_BASE, 0, 64, 128);
        const OP5: u64 = matint_op(MATINT_U4LUT_I32_BASE, 0, 65, 160);
        const OP6: u64 = matint_op(MATINT_U4LUT_I32_BASE, 0, 66, 192);
        const OP7: u64 = matint_op(MATINT_U4LUT_I32_BASE, 0, 67, 224);

        // SAFETY: Caller verified `apple_amx`; all buffers are 256/128/64-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once
            // Load 16-entry i8 palette into X7 once for the entire GEMM.
            let x7_lut = (7u64 << 56) | (lut_reg.0.as_ptr() as u64);
            asm!(".inst 0x00201007", in("x7") x7_lut, options(nostack));

            const NT_BLOCK: usize = 16; // 16 * 64 * 8192 * 0.5B = 4 MiB in L2!
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 16;
                    let rows = (m - m0).min(16);
                    let a_base = a_packed.as_ptr().add(mt * k_octs) as u64;

                    for nt in nt0..nt_end {
                        let n0 = nt * 64;
                        let cols = (n - n0).min(64);
                        let b_base = b_packed.as_ptr().add(nt * k_octs) as u64;

                        amx_zero_z();

                        let octs = k / 8;
                        if octs > 0 {
                            let y0 = PAIR_BIT | a_base;
                            let x0 = QUAD_BIT | b_base; // loads X0, X1, X2, X3 (256B = 8 k-steps!)
                            asm!(
                                "2:",
                                ".inst 0x00201020", // LDY x0 (Y0,Y1 = 8 k-steps)
                                ".inst 0x00201001", // LDX x1 (X0..X3 = 8 k-steps 4-bit)
                                "add x0, x0, #128",
                                "add x1, x1, #256",
                                ".inst 0x00201289", // MATINT x9  (k+0)
                                ".inst 0x0020128A", // MATINT x10 (k+1)
                                ".inst 0x0020128B", // MATINT x11 (k+2)
                                ".inst 0x0020128C", // MATINT x12 (k+3)
                                ".inst 0x0020128D", // MATINT x13 (k+4)
                                ".inst 0x0020128E", // MATINT x14 (k+5)
                                ".inst 0x0020128F", // MATINT x15 (k+6)
                                ".inst 0x00201290", // MATINT x16 (k+7)
                                "subs x17, x17, #1",
                                "b.ne 2b",
                                inout("x0") y0 => _,
                                inout("x1") x0 => _,
                                in("x9") OP0,
                                in("x10") OP1,
                                in("x11") OP2,
                                in("x12") OP3,
                                in("x13") OP4,
                                in("x14") OP5,
                                in("x15") OP6,
                                in("x16") OP7,
                                inout("x17") octs => _,
                                options(nostack)
                            );
                        }

                        let tail_start = octs * 8;
                        if tail_start < k {
                            let y_tail = PAIR_BIT | (a_base + (octs as u64) * 128);
                            let x_tail = QUAD_BIT | (b_base + (octs as u64) * 256);
                            asm!(
                                ".inst 0x00201020",
                                ".inst 0x00201001",
                                in("x0") y_tail,
                                in("x1") x_tail,
                                options(nostack)
                            );
                            for p in tail_start..k {
                                let s = (p - tail_start) as u64;
                                let y_off = if s < 4 { s } else { 64 + (s - 4) };
                                let x_off = s * 32;
                                let op = matint_op(MATINT_U4LUT_I32_BASE, 0, y_off, x_off);
                                asm!(".inst 0x00201289", in("x9") op, options(nostack));
                            }
                        }

                        for pair in 0..32usize {
                            let row = pair * 2;
                            let stz_op = PAIR_BIT
                                | ((row as u64) << 56)
                                | (out_z.0[row].0.as_mut_ptr() as u64);
                            asm!(".inst 0x002010A9", in("x9") stz_op, options(nostack));
                        }

                        for r in 0..rows {
                            let dst = &mut c[(m0 + r) * n + n0..(m0 + r) * n + n0 + cols];
                            let z0 = &out_z.0[4 * r].0;
                            let z1 = &out_z.0[4 * r + 1].0;
                            let z2 = &out_z.0[4 * r + 2].0;
                            let z3 = &out_z.0[4 * r + 3].0;
                            let groups = cols / 4;
                            for g in 0..groups {
                                let base = g * 4;
                                dst[base] = z0[g];
                                dst[base + 1] = z1[g];
                                dst[base + 2] = z2[g];
                                dst[base + 3] = z3[g];
                            }
                            for (idx, dst_val) in dst[(groups * 4)..cols].iter_mut().enumerate() {
                                let col = groups * 4 + idx;
                                *dst_val = out_z.0[4 * r + (col & 3)].0[col >> 2];
                            }
                        }
                    }
                }
                nt0 = nt_end;
            }

            asm!(".inst 0x00201221", options(nostack)); // AMX_CLR once
        }
    }

    /// Hardware 4-bit LUT dequantization `INT8 x INT4-LUT -> INT16` (`32x64` tile).
    /// Only **1 M2 quad `LDX` (256B) + 2 pair `LDY` (256B)** per 8 `k`-steps (`32,768` OPS)!
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_i8_u4lut_i16_packed(
        a_packed: &[AlignedI8Pair],
        b_packed: &[AlignedU8Quad],
        lut: &[i8; 16],
        c: &mut [i16],
        m: usize,
        n: usize,
        k: usize,
    ) {
        let m_tiles = m.div_ceil(32);
        let n_tiles = n.div_ceil(64);
        let k_quads = k.div_ceil(4);
        let k_octs = k.div_ceil(8);
        let mut out_z = AlignedZ64([AlignedI16Row([0i16; 32]); 64]);
        let mut lut_reg = AlignedLutReg([0i8; 64]);
        lut_reg.0[..16].copy_from_slice(lut);

        const OP0: u64 = matint_op(MATINT_U4LUT_I16_BASE, 0, 0, 0);
        const OP1: u64 = matint_op(MATINT_U4LUT_I16_BASE, 0, 1, 32);
        const OP2: u64 = matint_op(MATINT_U4LUT_I16_BASE, 0, 64, 64);
        const OP3: u64 = matint_op(MATINT_U4LUT_I16_BASE, 0, 65, 96);
        const OP4: u64 = matint_op(MATINT_U4LUT_I16_BASE, 0, 128, 128);
        const OP5: u64 = matint_op(MATINT_U4LUT_I16_BASE, 0, 129, 160);
        const OP6: u64 = matint_op(MATINT_U4LUT_I16_BASE, 0, 192, 192);
        const OP7: u64 = matint_op(MATINT_U4LUT_I16_BASE, 0, 193, 224);

        // SAFETY: Caller verified `apple_amx`; all buffers are 256/128/64-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once
            let x7_lut = (7u64 << 56) | (lut_reg.0.as_ptr() as u64);
            asm!(".inst 0x00201007", in("x7") x7_lut, options(nostack));

            const NT_BLOCK: usize = 16; // 4 MiB in L2!
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 32;
                    let rows = (m - m0).min(32);
                    let a_base = a_packed.as_ptr().add(mt * k_quads) as u64;

                    for nt in nt0..nt_end {
                        let n0 = nt * 64;
                        let cols = (n - n0).min(64);
                        let b_base = b_packed.as_ptr().add(nt * k_octs) as u64;

                        amx_zero_z();

                        let octs = k / 8;
                        if octs > 0 {
                            let y0 = PAIR_BIT | a_base;
                            let y1 = PAIR_BIT | (2u64 << 56) | (a_base + 128);
                            let x0 = QUAD_BIT | b_base;
                            asm!(
                                "2:",
                                ".inst 0x00201020", // LDY x0 (Y0,Y1 = k+0..3)
                                ".inst 0x00201001", // LDX x1 (X0..X3 = k+0..7 4-bit)
                                ".inst 0x00201022", // LDY x2 (Y2,Y3 = k+4..7)
                                "add x0, x0, #256",
                                "add x1, x1, #256",
                                "add x2, x2, #256",
                                ".inst 0x00201289", // MATINT x9  (k+0)
                                ".inst 0x0020128A", // MATINT x10 (k+1)
                                ".inst 0x0020128B", // MATINT x11 (k+2)
                                ".inst 0x0020128C", // MATINT x12 (k+3)
                                ".inst 0x0020128D", // MATINT x13 (k+4)
                                ".inst 0x0020128E", // MATINT x14 (k+5)
                                ".inst 0x0020128F", // MATINT x15 (k+6)
                                ".inst 0x00201290", // MATINT x16 (k+7)
                                "subs x17, x17, #1",
                                "b.ne 2b",
                                inout("x0") y0 => _,
                                inout("x1") x0 => _,
                                inout("x2") y1 => _,
                                in("x9") OP0,
                                in("x10") OP1,
                                in("x11") OP2,
                                in("x12") OP3,
                                in("x13") OP4,
                                in("x14") OP5,
                                in("x15") OP6,
                                in("x16") OP7,
                                inout("x17") octs => _,
                                options(nostack)
                            );
                        }

                        let tail_start = octs * 8;
                        if tail_start < k {
                            let x_tail = QUAD_BIT | (b_base + (octs as u64) * 256);
                            asm!(".inst 0x00201001", in("x1") x_tail, options(nostack));
                            for p in tail_start..k {
                                let q = p / 4;
                                let s_a = (p % 4) as u64;
                                let y_ptr = (a_base + (q as u64) * 128) + if s_a >= 2 { 64 } else { 0 };
                                let y_off = s_a & 1;
                                let x_off = ((p - tail_start) as u64) * 32;
                                let op = matint_op(MATINT_U4LUT_I16_BASE, 0, y_off, x_off);
                                asm!(
                                    ".inst 0x00201020",
                                    ".inst 0x00201289",
                                    in("x0") y_ptr,
                                    in("x9") op,
                                    options(nostack)
                                );
                            }
                        }

                        for pair in 0..32usize {
                            let row = pair * 2;
                            let stz_op = PAIR_BIT
                                | ((row as u64) << 56)
                                | (out_z.0[row].0.as_mut_ptr() as u64);
                            asm!(".inst 0x002010A9", in("x9") stz_op, options(nostack));
                        }

                        for r in 0..rows {
                            let dst = &mut c[(m0 + r) * n + n0..(m0 + r) * n + n0 + cols];
                            let even = &out_z.0[2 * r].0;
                            let odd = &out_z.0[2 * r + 1].0;
                            let pairs = cols / 2;
                            for g in 0..pairs {
                                dst[2 * g] = even[g];
                                dst[2 * g + 1] = odd[g];
                            }
                            if (cols & 1) == 1 {
                                dst[cols - 1] = even[pairs];
                            }
                        }
                    }
                }
                nt0 = nt_end;
            }

            asm!(".inst 0x00201221", options(nostack)); // AMX_CLR once
        }
    }

    /// Hardware XNOR-Net 1-bit Binary GEMM `u16 x u16 -> i16` (`32x64` tile, ALU mode 9, mode 0).
    /// Only **1 M2 quad `LDY` + 2 M2 quad `LDX`** per 4 `u16` words (`64` binary `K`-bits = **262,144 1-bit OPS**)!
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_xnor1b_i16_packed(
        a_packed: &[AlignedU16Quad],
        b_packed: &[AlignedU16Quad],
        c: &mut [i16],
        m: usize,
        n: usize,
        k_words: usize,
    ) {
        let m_tiles = m.div_ceil(32);
        let n_tiles = n.div_ceil(64);
        let k_quads = k_words.div_ceil(4);
        let k_pairs = k_words.div_ceil(2);
        let mut out_z = AlignedZ64([AlignedI16Row([0i16; 32]); 64]);

        const S0_L: u64 = matint_op(MATINT_XNOR_I16_BASE, 0, 0, 0);
        const S0_R: u64 = matint_op(MATINT_XNOR_I16_BASE, 1, 0, 64);
        const S1_L: u64 = matint_op(MATINT_XNOR_I16_BASE, 0, 64, 128);
        const S1_R: u64 = matint_op(MATINT_XNOR_I16_BASE, 1, 64, 192);
        const S2_L: u64 = matint_op(MATINT_XNOR_I16_BASE, 0, 128, 256);
        const S2_R: u64 = matint_op(MATINT_XNOR_I16_BASE, 1, 128, 320);
        const S3_L: u64 = matint_op(MATINT_XNOR_I16_BASE, 0, 192, 384);
        const S3_R: u64 = matint_op(MATINT_XNOR_I16_BASE, 1, 192, 448);

        // SAFETY: Caller verified `apple_amx`; all buffers are 256/128-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once

            const NT_BLOCK: usize = 8;
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 32;
                    let rows = (m - m0).min(32);
                    let a_base = a_packed.as_ptr().add(mt * k_quads) as u64;

                    for nt in nt0..nt_end {
                        let n0 = nt * 64;
                        let cols = (n - n0).min(64);
                        let b_base = b_packed.as_ptr().add(nt * k_pairs) as u64;

                        amx_zero_z();

                        let quads = k_words / 4;
                        if quads > 0 {
                            let y0 = QUAD_BIT | a_base; // Y0..Y3 = 4 k_words!
                            let x0 = QUAD_BIT | b_base; // X0..X3 = k+0, k+1
                            let x1 = QUAD_BIT | (4u64 << 56) | (b_base + 256); // X4..X7 = k+2, k+3
                            asm!(
                                "2:",
                                ".inst 0x00201020", // LDY x0 (Y0..Y3)
                                ".inst 0x00201001", // LDX x1 (X0..X3)
                                ".inst 0x00201002", // LDX x2 (X4..X7)
                                "add x0, x0, #256",
                                "add x1, x1, #512",
                                "add x2, x2, #512",
                                ".inst 0x00201289", // MATINT x9  (S0 L)
                                ".inst 0x0020128A", // MATINT x10 (S0 R)
                                ".inst 0x0020128B", // MATINT x11 (S1 L)
                                ".inst 0x0020128C", // MATINT x12 (S1 R)
                                ".inst 0x0020128D", // MATINT x13 (S2 L)
                                ".inst 0x0020128E", // MATINT x14 (S2 R)
                                ".inst 0x0020128F", // MATINT x15 (S3 L)
                                ".inst 0x00201290", // MATINT x16 (S3 R)
                                "subs x17, x17, #1",
                                "b.ne 2b",
                                inout("x0") y0 => _,
                                inout("x1") x0 => _,
                                inout("x2") x1 => _,
                                in("x9") S0_L, in("x10") S0_R,
                                in("x11") S1_L, in("x12") S1_R,
                                in("x13") S2_L, in("x14") S2_R,
                                in("x15") S3_L, in("x16") S3_R,
                                inout("x17") quads => _,
                                options(nostack)
                            );
                        }

                        let tail_start = quads * 4;
                        for p in tail_start..k_words {
                            let y_ptr = (a_base + ((p / 4) as u64) * 256) + ((p % 4) as u64) * 64;
                            let x_ptr = PAIR_BIT
                                | ((b_base + ((p / 2) as u64) * 256) + ((p & 1) as u64) * 128);
                            asm!(
                                ".inst 0x00201020",
                                ".inst 0x00201001",
                                ".inst 0x00201289",
                                ".inst 0x0020128A",
                                in("x0") y_ptr,
                                in("x1") x_ptr,
                                in("x9") S0_L,
                                in("x10") S0_R,
                                options(nostack)
                            );
                        }

                        for pair in 0..32usize {
                            let row = pair * 2;
                            let stz_op = PAIR_BIT
                                | ((row as u64) << 56)
                                | (out_z.0[row].0.as_mut_ptr() as u64);
                            asm!(".inst 0x002010A9", in("x9") stz_op, options(nostack));
                        }

                        let lo_cols = cols.min(32);
                        for j in 0..rows {
                            let dst = &mut c[(m0 + j) * n + n0..(m0 + j) * n + n0 + cols];
                            dst[..lo_cols].copy_from_slice(&out_z.0[2 * j].0[..lo_cols]);
                            if cols > 32 {
                                dst[32..cols]
                                    .copy_from_slice(&out_z.0[2 * j + 1].0[..(cols - 32)]);
                            }
                        }
                    }
                }
                nt0 = nt_end;
            }

            asm!(".inst 0x00201221", options(nostack)); // AMX_CLR once
        }
    }

    /// Hardware XNOR-Net 1-bit Binary GEMM `u16 x u16 -> i32` (`32x32` tile, ALU mode 9, mode 3).
    /// Only **2 M2 quad `LDY` + 2 M2 quad `LDX`** per 8 `u16` words (`128` binary `K`-bits = **262,144 1-bit OPS**)!
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_xnor1b_i32_packed(
        a_packed: &[AlignedU16Quad],
        b_packed: &[AlignedU16Quad],
        c: &mut [i32],
        m: usize,
        n: usize,
        k_words: usize,
    ) {
        let m_tiles = m.div_ceil(32);
        let n_tiles = n.div_ceil(32);
        let k_quads = k_words.div_ceil(4);
        let mut out_z = AlignedZ64([AlignedI32Row([0i32; 16]); 64]);

        const S0: u64 = matint_op(MATINT_XNOR_I32_BASE, 0, 0, 0);
        const S1: u64 = matint_op(MATINT_XNOR_I32_BASE, 0, 64, 64);
        const S2: u64 = matint_op(MATINT_XNOR_I32_BASE, 0, 128, 128);
        const S3: u64 = matint_op(MATINT_XNOR_I32_BASE, 0, 192, 192);
        const S4: u64 = matint_op(MATINT_XNOR_I32_BASE, 0, 256, 256);
        const S5: u64 = matint_op(MATINT_XNOR_I32_BASE, 0, 320, 320);
        const S6: u64 = matint_op(MATINT_XNOR_I32_BASE, 0, 384, 384);
        const S7: u64 = matint_op(MATINT_XNOR_I32_BASE, 0, 448, 448);

        // SAFETY: Caller verified `apple_amx`; all buffers are 256/128-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once

            const NT_BLOCK: usize = 16;
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 32;
                    let rows = (m - m0).min(32);
                    let a_base = a_packed.as_ptr().add(mt * k_quads) as u64;

                    for nt in nt0..nt_end {
                        let n0 = nt * 32;
                        let cols = (n - n0).min(32);
                        let b_base = b_packed.as_ptr().add(nt * k_quads) as u64;

                        amx_zero_z();

                        let octs = k_words / 8;
                        if octs > 0 {
                            let y0 = QUAD_BIT | a_base;
                            let x0 = QUAD_BIT | b_base;
                            let y1 = QUAD_BIT | (4u64 << 56) | (a_base + 256);
                            let x1 = QUAD_BIT | (4u64 << 56) | (b_base + 256);
                            asm!(
                                "2:",
                                ".inst 0x00201020", // LDY x0 (Y0..Y3)
                                ".inst 0x00201001", // LDX x1 (X0..X3)
                                ".inst 0x00201022", // LDY x2 (Y4..Y7)
                                ".inst 0x00201003", // LDX x3 (X4..X7)
                                "add x0, x0, #512",
                                "add x1, x1, #512",
                                "add x2, x2, #512",
                                "add x3, x3, #512",
                                ".inst 0x00201289", // MATINT x9  (S0)
                                ".inst 0x0020128A", // MATINT x10 (S1)
                                ".inst 0x0020128B", // MATINT x11 (S2)
                                ".inst 0x0020128C", // MATINT x12 (S3)
                                ".inst 0x0020128D", // MATINT x13 (S4)
                                ".inst 0x0020128E", // MATINT x14 (S5)
                                ".inst 0x0020128F", // MATINT x15 (S6)
                                ".inst 0x00201290", // MATINT x16 (S7)
                                "subs x17, x17, #1",
                                "b.ne 2b",
                                inout("x0") y0 => _,
                                inout("x1") x0 => _,
                                inout("x2") y1 => _,
                                inout("x3") x1 => _,
                                in("x9") S0, in("x10") S1,
                                in("x11") S2, in("x12") S3,
                                in("x13") S4, in("x14") S5,
                                in("x15") S6, in("x16") S7,
                                inout("x17") octs => _,
                                options(nostack)
                            );
                        }

                        let tail_start = octs * 8;
                        for p in tail_start..k_words {
                            let y_ptr = (a_base + ((p / 4) as u64) * 256) + ((p % 4) as u64) * 64;
                            let x_ptr = (b_base + ((p / 4) as u64) * 256) + ((p % 4) as u64) * 64;
                            asm!(
                                ".inst 0x00201020",
                                ".inst 0x00201001",
                                ".inst 0x00201289",
                                in("x0") y_ptr,
                                in("x1") x_ptr,
                                in("x9") S0,
                                options(nostack)
                            );
                        }

                        for pair in 0..32usize {
                            let row = pair * 2;
                            let stz_op = PAIR_BIT
                                | ((row as u64) << 56)
                                | (out_z.0[row].0.as_mut_ptr() as u64);
                            asm!(".inst 0x002010A9", in("x9") stz_op, options(nostack));
                        }

                        for j in 0..rows {
                            let dst = &mut c[(m0 + j) * n + n0..(m0 + j) * n + n0 + cols];
                            let even = &out_z.0[2 * j].0;
                            let odd = &out_z.0[2 * j + 1].0;
                            let pairs = cols / 2;
                            for g in 0..pairs {
                                dst[2 * g] = even[g];
                                dst[2 * g + 1] = odd[g];
                            }
                            if (cols & 1) == 1 {
                                dst[cols - 1] = even[pairs];
                            }
                        }
                    }
                }
                nt0 = nt_end;
            }

            asm!(".inst 0x00201221", options(nostack)); // AMX_CLR once
        }
    }
}

/// Multi-cluster parallel `INT8 x INT4-LUT -> INT32` GEMM using a pre-packed `PackedU4LutB`.
pub fn gemm_i8_u4lut_i32_prepacked_b(
    a: &[i8],
    b_packed: &PackedU4LutB,
    c: &mut [i32],
    m: usize,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let (n, k) = (b_packed.n, b_packed.k);
    assert_eq!(a.len(), m * k);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let ranges = partition_rows(m, cluster_cpus.len().max(1), 16);
        let lut = b_packed.lut;
        std::thread::scope(|scope| {
            let mut rem_c = c;
            let mut cursor = 0usize;
            for (idx, &(r0, r1)) in ranges.iter().enumerate() {
                let skip = (r0 - cursor) * n;
                let (_, after_skip) = rem_c.split_at_mut(skip);
                let rows = r1 - r0;
                let (c_slice, tail) = after_skip.split_at_mut(rows * n);
                rem_c = tail;
                cursor = r1;

                let a_slice = &a[r0 * k..r1 * k];
                let b_ref = &b_packed.panels;
                let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
                scope.spawn(move || {
                    pin_current_thread_to_cpu(cpu);
                    let a_packed = pack_all_a_i8_16x8(a_slice, rows, k);
                    // SAFETY: Caller verified `apple_amx` support.
                    unsafe {
                        hw::amx_gemm_i8_u4lut_i32_packed(&a_packed, b_ref, &lut, c_slice, rows, n, k);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_i8_u4lut_i32_parallel(
            a,
            &b_packed.raw_idx,
            &b_packed.lut,
            c,
            GemmDims::new(m, n, k),
            cluster_cpus,
            backend,
        );
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_i8_u4lut_i32_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
    }
}

/// Multi-cluster parallel `INT8 x INT4-LUT -> INT16` GEMM using a pre-packed `PackedU4LutB`.
pub fn gemm_i8_u4lut_i16_prepacked_b(
    a: &[i8],
    b_packed: &PackedU4LutB,
    c: &mut [i16],
    m: usize,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let (n, k) = (b_packed.n, b_packed.k);
    assert_eq!(a.len(), m * k);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let ranges = partition_rows(m, cluster_cpus.len().max(1), 32);
        let lut = b_packed.lut;
        std::thread::scope(|scope| {
            let mut rem_c = c;
            let mut cursor = 0usize;
            for (idx, &(r0, r1)) in ranges.iter().enumerate() {
                let skip = (r0 - cursor) * n;
                let (_, after_skip) = rem_c.split_at_mut(skip);
                let rows = r1 - r0;
                let (c_slice, tail) = after_skip.split_at_mut(rows * n);
                rem_c = tail;
                cursor = r1;

                let a_slice = &a[r0 * k..r1 * k];
                let b_ref = &b_packed.panels;
                let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
                scope.spawn(move || {
                    pin_current_thread_to_cpu(cpu);
                    let a_packed = pack_all_a_i8_32x4(a_slice, rows, k);
                    // SAFETY: Caller verified `apple_amx` support.
                    unsafe {
                        hw::amx_gemm_i8_u4lut_i16_packed(&a_packed, b_ref, &lut, c_slice, rows, n, k);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_i8_u4lut_i16_parallel(
            a,
            &b_packed.raw_idx,
            &b_packed.lut,
            c,
            GemmDims::new(m, n, k),
            cluster_cpus,
            backend,
        );
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_i8_u4lut_i16_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
    }
}

/// Multi-cluster parallel `INT8 x INT4-LUT -> INT32` GEMM.
pub fn gemm_i8_u4lut_i32_parallel(
    a: &[i8],
    b_idx: &[u8],
    lut: &[i8; 16],
    c: &mut [i32],
    dims: GemmDims,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let GemmDims { m, n, k } = dims;
    assert_eq!(a.len(), m * k);
    assert_eq!(b_idx.len(), k * n);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedU4LutB::pack(b_idx, *lut, n, k, cluster_cpus);
        gemm_i8_u4lut_i32_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
        return;
    }

    let _ = backend;
    let ranges = partition_rows(m, cluster_cpus.len().max(1), 16);
    std::thread::scope(|scope| {
        let mut rem_c = c;
        let mut cursor = 0usize;
        for (idx, &(r0, r1)) in ranges.iter().enumerate() {
            let skip = (r0 - cursor) * n;
            let (_, after_skip) = rem_c.split_at_mut(skip);
            let rows = r1 - r0;
            let (c_slice, tail) = after_skip.split_at_mut(rows * n);
            rem_c = tail;
            cursor = r1;

            let a_slice = &a[r0 * k..r1 * k];
            let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                gemm_i8_u4lut_i32_scalar(a_slice, b_idx, lut, c_slice, rows, n, k);
            });
        }
    });
}

/// Multi-cluster parallel `INT8 x INT4-LUT -> INT16` GEMM.
pub fn gemm_i8_u4lut_i16_parallel(
    a: &[i8],
    b_idx: &[u8],
    lut: &[i8; 16],
    c: &mut [i16],
    dims: GemmDims,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let GemmDims { m, n, k } = dims;
    assert_eq!(a.len(), m * k);
    assert_eq!(b_idx.len(), k * n);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedU4LutB::pack(b_idx, *lut, n, k, cluster_cpus);
        gemm_i8_u4lut_i16_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
        return;
    }

    let _ = backend;
    let ranges = partition_rows(m, cluster_cpus.len().max(1), 32);
    std::thread::scope(|scope| {
        let mut rem_c = c;
        let mut cursor = 0usize;
        for (idx, &(r0, r1)) in ranges.iter().enumerate() {
            let skip = (r0 - cursor) * n;
            let (_, after_skip) = rem_c.split_at_mut(skip);
            let rows = r1 - r0;
            let (c_slice, tail) = after_skip.split_at_mut(rows * n);
            rem_c = tail;
            cursor = r1;

            let a_slice = &a[r0 * k..r1 * k];
            let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                gemm_i8_u4lut_i16_scalar(a_slice, b_idx, lut, c_slice, rows, n, k);
            });
        }
    });
}

/// Multi-cluster parallel XNOR-Net 1-bit binary GEMM (`u16 x u16 -> i16`) with pre-packed `B`.
pub fn gemm_xnor1b_i16_prepacked_b(
    a: &[u16],
    b_packed: &PackedXnor64B,
    c: &mut [i16],
    m: usize,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let (n, k_words) = (b_packed.n, b_packed.k_words);
    assert_eq!(a.len(), m * k_words);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let ranges = partition_rows(m, cluster_cpus.len().max(1), 32);
        std::thread::scope(|scope| {
            let mut rem_c = c;
            let mut cursor = 0usize;
            for (idx, &(r0, r1)) in ranges.iter().enumerate() {
                let skip = (r0 - cursor) * n;
                let (_, after_skip) = rem_c.split_at_mut(skip);
                let rows = r1 - r0;
                let (c_slice, tail) = after_skip.split_at_mut(rows * n);
                rem_c = tail;
                cursor = r1;

                let a_slice = &a[r0 * k_words..r1 * k_words];
                let b_ref = &b_packed.panels;
                let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
                scope.spawn(move || {
                    pin_current_thread_to_cpu(cpu);
                    let a_packed = pack_all_a_u16_32_quads(a_slice, rows, k_words);
                    // SAFETY: Caller verified `apple_amx` support.
                    unsafe {
                        hw::amx_gemm_xnor1b_i16_packed(&a_packed, b_ref, c_slice, rows, n, k_words);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_xnor1b_i16_parallel(
            a,
            &b_packed.raw,
            c,
            GemmDims::new(m, n, k_words),
            cluster_cpus,
            backend,
        );
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_xnor1b_i16_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
    }
}

/// Multi-cluster parallel XNOR-Net 1-bit binary GEMM (`u16 x u16 -> i32`) with pre-packed `B`.
pub fn gemm_xnor1b_i32_prepacked_b(
    a: &[u16],
    b_packed: &PackedXnor32B,
    c: &mut [i32],
    m: usize,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let (n, k_words) = (b_packed.n, b_packed.k_words);
    assert_eq!(a.len(), m * k_words);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let ranges = partition_rows(m, cluster_cpus.len().max(1), 32);
        std::thread::scope(|scope| {
            let mut rem_c = c;
            let mut cursor = 0usize;
            for (idx, &(r0, r1)) in ranges.iter().enumerate() {
                let skip = (r0 - cursor) * n;
                let (_, after_skip) = rem_c.split_at_mut(skip);
                let rows = r1 - r0;
                let (c_slice, tail) = after_skip.split_at_mut(rows * n);
                rem_c = tail;
                cursor = r1;

                let a_slice = &a[r0 * k_words..r1 * k_words];
                let b_ref = &b_packed.panels;
                let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
                scope.spawn(move || {
                    pin_current_thread_to_cpu(cpu);
                    let a_packed = pack_all_a_u16_32_quads(a_slice, rows, k_words);
                    // SAFETY: Caller verified `apple_amx` support.
                    unsafe {
                        hw::amx_gemm_xnor1b_i32_packed(&a_packed, b_ref, c_slice, rows, n, k_words);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_xnor1b_i32_parallel(
            a,
            &b_packed.raw,
            c,
            GemmDims::new(m, n, k_words),
            cluster_cpus,
            backend,
        );
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_xnor1b_i32_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
    }
}

/// Multi-cluster parallel XNOR-Net 1-bit binary GEMM (`u16 x u16 -> i16`).
pub fn gemm_xnor1b_i16_parallel(
    a: &[u16],
    b: &[u16],
    c: &mut [i16],
    dims: GemmDims,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let GemmDims { m, n, k: k_words } = dims;
    assert_eq!(a.len(), m * k_words);
    assert_eq!(b.len(), k_words * n);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedXnor64B::pack(b, n, k_words, cluster_cpus);
        gemm_xnor1b_i16_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
        return;
    }

    let _ = backend;
    let ranges = partition_rows(m, cluster_cpus.len().max(1), 32);
    std::thread::scope(|scope| {
        let mut rem_c = c;
        let mut cursor = 0usize;
        for (idx, &(r0, r1)) in ranges.iter().enumerate() {
            let skip = (r0 - cursor) * n;
            let (_, after_skip) = rem_c.split_at_mut(skip);
            let rows = r1 - r0;
            let (c_slice, tail) = after_skip.split_at_mut(rows * n);
            rem_c = tail;
            cursor = r1;

            let a_slice = &a[r0 * k_words..r1 * k_words];
            let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                gemm_xnor1b_i16_scalar(a_slice, b, c_slice, rows, n, k_words);
            });
        }
    });
}

/// Multi-cluster parallel XNOR-Net 1-bit binary GEMM (`u16 x u16 -> i32`).
pub fn gemm_xnor1b_i32_parallel(
    a: &[u16],
    b: &[u16],
    c: &mut [i32],
    dims: GemmDims,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let GemmDims { m, n, k: k_words } = dims;
    assert_eq!(a.len(), m * k_words);
    assert_eq!(b.len(), k_words * n);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedXnor32B::pack(b, n, k_words, cluster_cpus);
        gemm_xnor1b_i32_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
        return;
    }

    let _ = backend;
    let ranges = partition_rows(m, cluster_cpus.len().max(1), 32);
    std::thread::scope(|scope| {
        let mut rem_c = c;
        let mut cursor = 0usize;
        for (idx, &(r0, r1)) in ranges.iter().enumerate() {
            let skip = (r0 - cursor) * n;
            let (_, after_skip) = rem_c.split_at_mut(skip);
            let rows = r1 - r0;
            let (c_slice, tail) = after_skip.split_at_mut(rows * n);
            rem_c = tail;
            cursor = r1;

            let a_slice = &a[r0 * k_words..r1 * k_words];
            let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                gemm_xnor1b_i32_scalar(a_slice, b, c_slice, rows, n, k_words);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_amx::M2_ULTRA_AMX_CLUSTER_CPUS;
    use crate::apple_amx_int8::{deterministic_i8_matrix, max_abs_diff_i16, max_abs_diff_i32};

    #[test]
    fn parallel_int4_lut_and_xnor1b_match_scalar_reference() {
        let (m, n, k) = (96, 80, 53);
        let a_i8 = deterministic_i8_matrix(m, k, 71, 7);
        let b_u4 = deterministic_u4_indices(k, n, 83);

        let mut ref32 = vec![0i32; m * n];
        let mut par32 = vec![0i32; m * n];
        gemm_i8_u4lut_i32_scalar(&a_i8, &b_u4, &DEFAULT_INT4_LUT, &mut ref32, m, n, k);
        gemm_i8_u4lut_i32_parallel(
            &a_i8,
            &b_u4,
            &DEFAULT_INT4_LUT,
            &mut par32,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert_eq!(max_abs_diff_i32(&ref32, &par32), 0);

        let mut ref16 = vec![0i16; m * n];
        let mut par16 = vec![0i16; m * n];
        gemm_i8_u4lut_i16_scalar(&a_i8, &b_u4, &DEFAULT_INT4_LUT, &mut ref16, m, n, k);
        gemm_i8_u4lut_i16_parallel(
            &a_i8,
            &b_u4,
            &DEFAULT_INT4_LUT,
            &mut par16,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert_eq!(max_abs_diff_i16(&ref16, &par16), 0);

        let k_words = 19usize;
        let a_bits = deterministic_u16_bits(m, k_words, 101);
        let b_bits = deterministic_u16_bits(k_words, n, 202);

        let mut ref_x16 = vec![0i16; m * n];
        let mut par_x16 = vec![0i16; m * n];
        gemm_xnor1b_i16_scalar(&a_bits, &b_bits, &mut ref_x16, m, n, k_words);
        gemm_xnor1b_i16_parallel(
            &a_bits,
            &b_bits,
            &mut par_x16,
            GemmDims::new(m, n, k_words),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert_eq!(max_abs_diff_i16(&ref_x16, &par_x16), 0);

        let mut ref_x32 = vec![0i32; m * n];
        let mut par_x32 = vec![0i32; m * n];
        gemm_xnor1b_i32_scalar(&a_bits, &b_bits, &mut ref_x32, m, n, k_words);
        gemm_xnor1b_i32_parallel(
            &a_bits,
            &b_bits,
            &mut par_x32,
            GemmDims::new(m, n, k_words),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert_eq!(max_abs_diff_i32(&ref_x32, &par_x32), 0);
    }
}
