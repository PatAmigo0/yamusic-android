/*
 * Copyright (c) 2023.
 *
 * This software is free software;
 *
 * You can redistribute it or modify it under terms of the MIT, Apache License or Zlib license
 */

#![cfg(target_arch = "aarch64")]
//! AVX optimised IDCT.
//!
//! Okay not thaat optimised.
//!
//!
//! # The implementation
//! The implementation is neatly broken down into two operations.
//!
//! 1. Test for zeroes
//! > There is a shortcut method for idct  where when all AC values are zero, we can get the answer really quickly.
//!  by scaling the 1/8th of the DCT coefficient of the block to the whole block and level shifting.
//!
//! 2. If above fails, we proceed to carry out IDCT as a two pass one dimensional algorithm.
//! IT does two whole scans where it carries out IDCT on all items
//! After each successive scan, data is transposed in register(thank you x86 SIMD powers). and the second
//! pass is carried out.
//!
//! The code is not super optimized, it produces bit identical results with scalar code hence it's
//! `mm256_add_epi16`
//! and it also has the advantage of making this implementation easy to maintain.

#![cfg(feature = "neon")]

use core::arch::aarch64::*;

use crate::unsafe_utils::{transpose, transpose4, YmmRegister};

const SCALE_BITS: i32 = 512 + 65536 + (128 << 17);

#[inline]
#[target_feature(enable = "neon")]
unsafe fn pack_16(a: int32x4x2_t) -> int16x8_t {
    vcombine_s16(vqmovn_s32(a.0), vqmovn_s32(a.1))
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn condense_bottom_16(a: int32x4x2_t, b: int32x4x2_t) -> int16x8x2_t {
    unsafe { int16x8x2_t(pack_16(a), pack_16(b)) }
}

/// Eight rows of eight points `stride` apart fit the buffer.
#[inline]
fn block_fits(out_vector: &[i16], stride: usize) -> bool {
    // The shift rules out overflow cheaper than `checked_mul`.
    stride >> 32 == 0 && out_vector.len() >= stride * 7 + 8
}

/// A block with only the DC coefficient: one value for all 64 points.
#[target_feature(enable = "neon")]
pub unsafe fn idct_neon_1x1(in_vector: &mut [i32; 64], out_vector: &mut [i16], stride: usize) {
    if !block_fits(out_vector, stride) {
        return super::scalar::idct_int_1x1(in_vector, out_vector, stride);
    }
    let coeff = (in_vector[0].wrapping_add(4).wrapping_add(1024) >> 3).clamp(0, 255) as i16;
    let row = vdupq_n_s16(coeff);
    for i in 0..8 {
        // SAFETY: `block_fits` checked `7 * stride + 8 <= out_vector.len()`.
        unsafe { vst1q_s16(out_vector.as_mut_ptr().add(i * stride), row) };
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn store_rows_neon(rows: [YmmRegister; 8], out_vector: &mut [i16], stride: usize) {
    let fits = block_fits(out_vector, stride);
    let b01 = unsafe { clamp256_neon(condense_bottom_16(rows[0].mm256, rows[1].mm256)) };
    let b23 = unsafe { clamp256_neon(condense_bottom_16(rows[2].mm256, rows[3].mm256)) };
    let b45 = unsafe { clamp256_neon(condense_bottom_16(rows[4].mm256, rows[5].mm256)) };
    let b67 = unsafe { clamp256_neon(condense_bottom_16(rows[6].mm256, rows[7].mm256)) };

    if fits {
        let out_ptr = out_vector.as_mut_ptr();
        // SAFETY: `block_fits` checked `7 * stride + 8 <= out_vector.len()` without overflow,
        // so each 8-element `i16` store stays inside `out_vector`.
        unsafe {
            vst1q_s16(out_ptr, b01.0);
            vst1q_s16(out_ptr.add(stride), b01.1);
            vst1q_s16(out_ptr.add(stride * 2), b23.0);
            vst1q_s16(out_ptr.add(stride * 3), b23.1);
            vst1q_s16(out_ptr.add(stride * 4), b45.0);
            vst1q_s16(out_ptr.add(stride * 5), b45.1);
            vst1q_s16(out_ptr.add(stride * 6), b67.0);
            vst1q_s16(out_ptr.add(stride * 7), b67.1);
        }
        return;
    }

    let mut pos = 0;
    for v in [b01.0, b01.1, b23.0, b23.1, b45.0, b45.1, b67.0, b67.1] {
        let mut tmp = [0i16; 8];
        // SAFETY: slice has length 8, matching `vst1q_s16`.
        unsafe {
            vst1q_s16(
                out_vector
                    .get_mut(pos..pos + 8)
                    .unwrap_or(&mut tmp)
                    .as_mut_ptr(),
                v,
            );
        }
        pos += stride;
    }
}

#[target_feature(enable = "neon")]
#[allow(
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::similar_names,
    clippy::op_ref,
    unused_assignments,
    clippy::zero_prefixed_literal
)]
pub unsafe fn idct_neon(in_vector: &mut [i32; 64], out_vector: &mut [i16], stride: usize) {
    unsafe {
        // load into registers
        //
        // We sign extend i16's to i32's and calculate them with extended precision and
        // later reduce them to i16's when we are done carrying out IDCT

        let mut row0 = YmmRegister::load(in_vector[00..].as_ptr().cast());
        let mut row1 = YmmRegister::load(in_vector[08..].as_ptr().cast());
        let mut row2 = YmmRegister::load(in_vector[16..].as_ptr().cast());
        let mut row3 = YmmRegister::load(in_vector[24..].as_ptr().cast());
        let mut row4 = YmmRegister::load(in_vector[32..].as_ptr().cast());
        let mut row5 = YmmRegister::load(in_vector[40..].as_ptr().cast());
        let mut row6 = YmmRegister::load(in_vector[48..].as_ptr().cast());
        let mut row7 = YmmRegister::load(in_vector[56..].as_ptr().cast());

        // Forward DCT and quantization may cause all the AC terms to be zero, for such
        // cases we can try to accelerate it

        // Basically the poop is that whenever the array has 63 zeroes, its idct is
        // (arr[0]>>3)or (arr[0]/8) propagated to all the elements.
        // We first test to see if the array contains zero elements and if it does, we go the
        // short way.
        //
        // This reduces IDCT overhead from about 39% to 18 %, almost half

        // Do another load for the first row, we don't want to check DC value, because
        // we only care about AC terms
        // TODO this should be a shift/shuffle, not a likely unaligned load
        let row8 = YmmRegister::load(in_vector[1..].as_ptr().cast());

        let or_tree = (((row1 | row8) | (row2 | row3)) | ((row4 | row5) | (row6 | row7)));

        if or_tree.all_zero() {
            // AC terms all zero, idct of the block is ( coeff[0] * qt[0] )/8 + 128 (bias)
            // (and clamped to 255)
            // Round by adding 0.5 * (1 << 3) and offset by adding (128 << 3) before scaling
            let coeff = ((in_vector[0] + 4 + 1024) >> 3).clamp(0, 255) as i16;
            let idct_value = vdupq_n_s16(coeff);
            let fits = stride
                .checked_mul(7)
                .and_then(|s| s.checked_add(8))
                .is_some_and(|need| out_vector.len() >= need);

            if fits {
                let out_ptr = out_vector.as_mut_ptr();
                // SAFETY: `fits` checked `7 * stride + 8 <= out_vector.len()`.
                vst1q_s16(out_ptr, idct_value);
                vst1q_s16(out_ptr.add(stride), idct_value);
                vst1q_s16(out_ptr.add(stride * 2), idct_value);
                vst1q_s16(out_ptr.add(stride * 3), idct_value);
                vst1q_s16(out_ptr.add(stride * 4), idct_value);
                vst1q_s16(out_ptr.add(stride * 5), idct_value);
                vst1q_s16(out_ptr.add(stride * 6), idct_value);
                vst1q_s16(out_ptr.add(stride * 7), idct_value);
                return;
            }

            let mut pos = 0;
            for _ in 0..8 {
                let mut tmp = [0i16; 8];
                vst1q_s16(
                    out_vector
                        .get_mut(pos..pos + 8)
                        .unwrap_or(&mut tmp)
                        .as_mut_ptr(),
                    idct_value,
                );
                pos += stride;
            }
            return;
        }

        macro_rules! dct_pass {
            ($SCALE_BITS:tt,$scale:tt) => {
                // There are a lot of ways to do this
                // but to keep it simple(and beautiful), ill make a direct translation of the
                // scalar code to also make this code fully transparent(this version and the non
                // avx one should produce identical code.)

                // Compiler does a pretty good job of optimizing add + mul pairs
                // into multiply-acumulate pairs

                // even part
                let p1 = (row2 + row6) * 2217;

                let mut t2 = p1 + row6 * -7567;
                let mut t3 = p1 + row2 * 3135;

                let mut t0 = (row0 + row4).const_shl::<12>();
                let mut t1 = (row0 - row4).const_shl::<12>();

                let x0 = t0 + t3 + $SCALE_BITS;
                let x3 = t0 - t3 + $SCALE_BITS;
                let x1 = t1 + t2 + $SCALE_BITS;
                let x2 = t1 - t2 + $SCALE_BITS;

                let p3 = row7 + row3;
                let p4 = row5 + row1;
                let p1 = row7 + row1;
                let p2 = row5 + row3;
                let p5 = (p3 + p4) * 4816;

                t0 = row7 * 1223;
                t1 = row5 * 8410;
                t2 = row3 * 12586;
                t3 = row1 * 6149;

                let p1 = p5 + p1 * -3685;
                let p2 = p5 + (p2 * -10497);
                let p3 = p3 * -8034;
                let p4 = p4 * -1597;

                t3 += p1 + p4;
                t2 += p2 + p3;
                t1 += p2 + p4;
                t0 += p1 + p3;

                row0 = (x0 + t3).const_shra::<$scale>();
                row1 = (x1 + t2).const_shra::<$scale>();
                row2 = (x2 + t1).const_shra::<$scale>();
                row3 = (x3 + t0).const_shra::<$scale>();

                row4 = (x3 - t0).const_shra::<$scale>();
                row5 = (x2 - t1).const_shra::<$scale>();
                row6 = (x1 - t2).const_shra::<$scale>();
                row7 = (x0 - t3).const_shra::<$scale>();
            };
        }

        // Process rows
        dct_pass!(512, 10);
        transpose(
            &mut row0, &mut row1, &mut row2, &mut row3, &mut row4, &mut row5, &mut row6, &mut row7,
        );

        // process columns
        dct_pass!(SCALE_BITS, 17);
        transpose(
            &mut row0, &mut row1, &mut row2, &mut row3, &mut row4, &mut row5, &mut row6, &mut row7,
        );

        store_rows_neon([row0, row1, row2, row3, row4, row5, row6, row7], out_vector, stride);
    }
}

/// NEON IDCT assuming only the upper-left 4x4 of `in_vector` is non-zero.
/// Leaves `in_vector` untouched, upholding the zeroed-tail contract.
#[target_feature(enable = "neon")]
#[allow(clippy::cast_possible_truncation, clippy::similar_names)]
pub unsafe fn idct_neon_4x4(in_vector: &mut [i32; 64], out_vector: &mut [i16], stride: usize) {
    unsafe {
        // Vertical pass over columns 0..4 (columns 4..8 are zero).
        let r0 = vld1q_s32(in_vector.as_ptr());
        let r1 = vld1q_s32(in_vector.as_ptr().add(8));
        let r2 = vld1q_s32(in_vector.as_ptr().add(16));
        let r3 = vld1q_s32(in_vector.as_ptr().add(24));

        let i0 = vaddq_s32(
            vreinterpretq_s32_u32(vshlq_n_u32::<12>(vreinterpretq_u32_s32(r0))),
            vdupq_n_s32(512),
        );
        let p1 = vmulq_n_s32(r2, 2217);
        let p3 = vmulq_n_s32(r2, 5352);

        let x0 = vaddq_s32(i0, p3);
        let x1 = vaddq_s32(i0, p1);
        let x2 = vsubq_s32(i0, p1);
        let x3 = vsubq_s32(i0, p3);

        let p5 = vmulq_n_s32(vaddq_s32(r3, r1), 4816);
        let p1 = vaddq_s32(p5, vmulq_n_s32(r1, -3685));
        let p2 = vaddq_s32(p5, vmulq_n_s32(r3, -10497));

        let t3 = vaddq_s32(p5, vmulq_n_s32(r1, 867));
        let t2 = vaddq_s32(p5, vmulq_n_s32(r3, -5945));
        let t1 = vaddq_s32(p2, vmulq_n_s32(r1, -1597));
        let t0 = vaddq_s32(p1, vmulq_n_s32(r3, -8034));

        let mut v0 = vshrq_n_s32::<10>(vaddq_s32(x0, t3));
        let mut v1 = vshrq_n_s32::<10>(vaddq_s32(x1, t2));
        let mut v2 = vshrq_n_s32::<10>(vaddq_s32(x2, t1));
        let mut v3 = vshrq_n_s32::<10>(vaddq_s32(x3, t0));
        let mut v4 = vshrq_n_s32::<10>(vsubq_s32(x3, t0));
        let mut v5 = vshrq_n_s32::<10>(vsubq_s32(x2, t1));
        let mut v6 = vshrq_n_s32::<10>(vsubq_s32(x1, t2));
        let mut v7 = vshrq_n_s32::<10>(vsubq_s32(x0, t3));

        transpose4(&mut v0, &mut v1, &mut v2, &mut v3);
        transpose4(&mut v4, &mut v5, &mut v6, &mut v7);

        let col0 = YmmRegister { mm256: int32x4x2_t(v0, v4) };
        let col1 = YmmRegister { mm256: int32x4x2_t(v1, v5) };
        let col2 = YmmRegister { mm256: int32x4x2_t(v2, v6) };
        let col3 = YmmRegister { mm256: int32x4x2_t(v3, v7) };

        // Horizontal pass over all 8 rows in parallel.
        let t0 = col0.const_shl::<12>() + SCALE_BITS;
        let t2 = col2 * 2217;
        let t3 = col2 * 5352;

        let x0 = t0 + t3;
        let x3 = t0 - t3;
        let x1 = t0 + t2;
        let x2 = t0 - t2;

        let p5 = (col3 + col1) * 4816;
        let p1 = p5 + col1 * -3685;
        let p2 = p5 + col3 * -10497;

        let t3 = p5 + col1 * 867;
        let t2 = p5 + col3 * -5945;
        let t1 = p2 + col1 * -1597;
        let t0 = p1 + col3 * -8034;

        let mut row0 = (x0 + t3).const_shra::<17>();
        let mut row1 = (x1 + t2).const_shra::<17>();
        let mut row2 = (x2 + t1).const_shra::<17>();
        let mut row3 = (x3 + t0).const_shra::<17>();
        let mut row4 = (x3 - t0).const_shra::<17>();
        let mut row5 = (x2 - t1).const_shra::<17>();
        let mut row6 = (x1 - t2).const_shra::<17>();
        let mut row7 = (x0 - t3).const_shra::<17>();

        transpose(
            &mut row0, &mut row1, &mut row2, &mut row3, &mut row4, &mut row5, &mut row6, &mut row7,
        );

        store_rows_neon([row0, row1, row2, row3, row4, row5, row6, row7], out_vector, stride);
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn clamp_neon(reg: int16x8_t) -> int16x8_t {
    let min_s = vdupq_n_s16(0);
    let max_s = vdupq_n_s16(255);

    let max_v = vmaxq_s16(reg, min_s); //max(a,0)
    vminq_s16(max_v, max_s) //min(max(a,0),255)
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn clamp256_neon(reg: int16x8x2_t) -> int16x8x2_t {
    unsafe { int16x8x2_t(clamp_neon(reg.0), clamp_neon(reg.1)) }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_neon_clamp_256() {
        unsafe {
            let vals: [i16; 16] = [-1, -2, -3, 4, 256, 257, 258, 240, -1, 290, 2, 3, 4, 5, 6, 7];
            let loaded = vld1q_s16_x2(vals.as_ptr().cast());
            let shuffled = clamp256_neon(loaded);

            let mut result: [i16; 16] = [0; 16];

            vst1q_s16_x2(result.as_mut_ptr().cast(), shuffled);

            assert_eq!(
                result,
                [0, 0, 0, 4, 255, 255, 255, 240, 0, 255, 2, 3, 4, 5, 6, 7]
            )
        }
    }

    #[test]
    fn test_idct_neon_4x4_matches_scalar() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next = || -> i32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 48) as i16) as i32
        };
        for case in 0..200 {
            let mut coeff = [0i32; 64];
            for r in 0..4 {
                for c in 0..4 {
                    coeff[r * 8 + c] = match case {
                        0 => 0,
                        1 => if r == 0 && c == 0 { 1024 } else { 0 },
                        2 => if r == 0 && c == 1 { 2000 } else { 0 },
                        3 => if r == 1 && c == 0 { -2000 } else { 0 },
                        _ => next() / 8,
                    };
                }
            }
            let mut scalar_in = coeff;
            let mut neon_in = coeff;
            let mut scalar_out = [0i16; 96];
            let mut neon_out = [0i16; 96];
            crate::idct::scalar::idct4x4(&mut scalar_in, &mut scalar_out, 12);
            // SAFETY: NEON is mandatory on AArch64.
            unsafe { idct_neon_4x4(&mut neon_in, &mut neon_out, 12) };
            assert_eq!(neon_out, scalar_out, "mismatch on case {case}");
            assert_eq!(neon_in, coeff, "idct_neon_4x4 must not dirty zero tail");
        }
    }
}
