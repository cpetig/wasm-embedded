//! SIMD self-test and benchmark for the native Wasmtime engine (feature `wasmtime-native`):
//! `build/simdtest.thumb.cwasm` is `simdtest/simdtest.wat`, whose v128 code runs as ARMv6 SIMD
//! instructions (`uadd8`, `usub16`) on vectors held in D-register pairs. Every result is checked
//! against a Rust model, and the vector kernel is timed against the same kernel in scalar wasm.

use alloc::sync::Arc;
use core::ptr::NonNull;
use cortex_m::peripheral::DWT;
use defmt::{error, info};
use wasmtime_arm32::{Engine, Instance, Module, Store};

use crate::heap::in_sdram;
use crate::native::FlashCode;
use crate::native_config::config;

#[repr(C, align(4096))]
struct Aligned<T: ?Sized>(T);

static CWASM: &Aligned<[u8]> =
    &Aligned(*include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../build/simdtest.thumb.cwasm")));

const N: usize = 1024;
const A: usize = 0;
const B: usize = 1025;
const C: usize = 4096;
const D: usize = 8192;

/// The kernel: bytewise `a + b`, then 16-bit `(a + b) - a` (little-endian halves).
fn kernel_ref(a: &[u8], b: &[u8]) -> [u8; N] {
    let mut c = [0u8; N];
    for i in 0..N {
        c[i] = a[i].wrapping_add(b[i]);
    }
    for i in (0..N).step_by(2) {
        let x = u16::from_le_bytes([c[i], c[i + 1]]).wrapping_sub(u16::from_le_bytes([a[i], a[i + 1]]));
        c[i..i + 2].copy_from_slice(&x.to_le_bytes());
    }
    c
}

/// The `calls` export: `v = (v -8 k) +16 g` with `g += 3` (bytewise) each round. The global
/// `g` persists across calls, so it is passed in and out.
fn calls_ref(n: u32, g: &mut [u8; 16]) -> u32 {
    let mut v: [u8; 16] = core::array::from_fn(|i| i as u8 + 1);
    let k: [u8; 16] = {
        let h: [i16; 8] = [1, -1, 2, -2, 3, -3, 4, -4];
        let mut k = [0u8; 16];
        for (i, x) in h.iter().enumerate() {
            k[2 * i..2 * i + 2].copy_from_slice(&x.to_le_bytes());
        }
        k
    };
    for _ in 0..n {
        for x in g.iter_mut() {
            *x = x.wrapping_add(3);
        }
        let mut d = [0u8; 16];
        for i in 0..16 {
            d[i] = v[i].wrapping_sub(k[i]);
        }
        for i in (0..16).step_by(2) {
            let x = u16::from_le_bytes([d[i], d[i + 1]]).wrapping_add(u16::from_le_bytes([g[i], g[i + 1]]));
            v[i..i + 2].copy_from_slice(&x.to_le_bytes());
        }
    }
    u32::from_le_bytes([v[0], v[1], v[2], v[3]])
}

/// The `lanes` export, on a little-endian byte image of the vector.
fn lanes_ref(x: u32) -> u32 {
    let w = |v: &[u8; 16], i: usize| u32::from_le_bytes([v[4 * i], v[4 * i + 1], v[4 * i + 2], v[4 * i + 3]]);
    let h = |v: &[u8; 16], i: usize| u16::from_le_bytes([v[2 * i], v[2 * i + 1]]);
    let mut v = [x as u8; 16];
    v[5] = 0x81;
    v[14..16].copy_from_slice(&(x.wrapping_add(0x1234) as u16).to_le_bytes());
    v[4..8].copy_from_slice(&x.wrapping_mul(3).to_le_bytes());
    for i in 0..4 {
        let n = w(&v, i).wrapping_add(0x0100_0001);
        v[4 * i..4 * i + 4].copy_from_slice(&n.to_le_bytes());
    }
    for i in 0..8 {
        let n = h(&v, i).wrapping_add(x as u16);
        v[2 * i..2 * i + 2].copy_from_slice(&n.to_le_bytes());
    }
    let mut s = v[5] as i8 as i32 as u32;
    s = s.wrapping_add(v[15] as u32);
    s = s.wrapping_add(h(&v, 7) as i16 as i32 as u32);
    s = s.wrapping_add(h(&v, 2) as u32);
    s = s.wrapping_add(w(&v, 1));
    s = s.wrapping_add(w(&v, 2));
    // f32 lane 3, f64 lane 1, f32 splat (2.0), i64 lanes 0 and 1 (high word 1).
    s = s.wrapping_add(x).wrapping_add(x).wrapping_add(2).wrapping_add(x).wrapping_add(1);
    s
}

/// The shuffle masks of the `perm` export, in order.
const PERM_MASKS: [[u8; 16]; 4] = [
    [24, 25, 26, 27, 28, 29, 30, 31, 0, 1, 2, 3, 4, 5, 6, 7],
    [12, 13, 14, 15, 20, 21, 22, 23, 4, 5, 6, 7, 4, 5, 6, 7],
    [16, 17, 18, 19, 20, 21, 22, 23, 28, 29, 30, 31, 0, 1, 2, 3],
    [31, 0, 30, 1, 29, 2, 28, 3, 5, 5, 5, 5, 16, 8, 24, 15],
];

/// The binary operations of the `cmp` export, in order: (lane bits, operation).
const CMP_OPS: [(u32, &str); 56] = [
    (8, "eq"),
    (8, "ne"),
    (8, "lt_s"),
    (8, "lt_u"),
    (8, "gt_s"),
    (8, "gt_u"),
    (8, "le_s"),
    (8, "le_u"),
    (8, "ge_s"),
    (8, "ge_u"),
    (8, "min_s"),
    (8, "min_u"),
    (8, "max_s"),
    (8, "max_u"),
    (8, "add_sat_s"),
    (8, "add_sat_u"),
    (8, "sub_sat_s"),
    (8, "sub_sat_u"),
    (16, "eq"),
    (16, "ne"),
    (16, "lt_s"),
    (16, "lt_u"),
    (16, "gt_s"),
    (16, "gt_u"),
    (16, "le_s"),
    (16, "le_u"),
    (16, "ge_s"),
    (16, "ge_u"),
    (16, "min_s"),
    (16, "min_u"),
    (16, "max_s"),
    (16, "max_u"),
    (16, "add_sat_s"),
    (16, "add_sat_u"),
    (16, "sub_sat_s"),
    (16, "sub_sat_u"),
    (32, "eq"),
    (32, "ne"),
    (32, "lt_s"),
    (32, "lt_u"),
    (32, "gt_s"),
    (32, "gt_u"),
    (32, "le_s"),
    (32, "le_u"),
    (32, "ge_s"),
    (32, "ge_u"),
    (32, "min_s"),
    (32, "min_u"),
    (32, "max_s"),
    (32, "max_u"),
    (64, "eq"),
    (64, "ne"),
    (64, "lt_s"),
    (64, "gt_s"),
    (64, "le_s"),
    (64, "ge_s"),
];

/// One lane of a `CMP_OPS` operation (lanes as unsigned `bits`-bit values).
fn cmp_lane(bits: u32, op: &str, a: u64, b: u64) -> u64 {
    let mask = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
    let sx = |v: u64| ((v << (64 - bits)) as i64) >> (64 - bits);
    let (sa, sb) = (sx(a), sx(b));
    let t = |c: bool| if c { mask } else { 0 };
    let smax = (mask >> 1) as i64;
    let smin = if bits == 64 { i64::MIN } else { -(1i64 << (bits - 1)) };
    match op {
        "eq" => t(a == b),
        "ne" => t(a != b),
        "lt_s" => t(sa < sb),
        "lt_u" => t(a < b),
        "gt_s" => t(sa > sb),
        "gt_u" => t(a > b),
        "le_s" => t(sa <= sb),
        "le_u" => t(a <= b),
        "ge_s" => t(sa >= sb),
        "ge_u" => t(a >= b),
        "min_s" => if sa < sb { a } else { b },
        "min_u" => a.min(b),
        "max_s" => if sa > sb { a } else { b },
        "max_u" => a.max(b),
        "add_sat_s" => ((sa + sb).clamp(smin, smax) as u64) & mask,
        "sub_sat_s" => ((sa - sb).clamp(smin, smax) as u64) & mask,
        "add_sat_u" => (a + b).min(mask),
        "sub_sat_u" => a.saturating_sub(b),
        _ => unreachable!(),
    }
}

fn lanes_of(v: &[u8], bits: u32) -> impl Iterator<Item = u64> + '_ {
    let n = (bits / 8) as usize;
    v.chunks(n).map(|c| c.iter().rev().fold(0u64, |acc, &x| (acc << 8) | u64::from(x)))
}

/// The operations of the `float` export, in order.
const FLOAT_OPS: [&str; 21] = [
    "f32x4.add", "f32x4.sub", "f32x4.mul", "f32x4.div", "f32x4.min", "f32x4.max", "f32x4.pmin",
    "f32x4.pmax", "f32x4.neg", "f32x4.abs", "f32x4.sqrt", "f32x4.eq", "f32x4.ne", "f32x4.lt",
    "f32x4.le", "f32x4.gt", "f32x4.ge", "f32x4.convert_i32x4_s", "f32x4.convert_i32x4_u",
    "i32x4.trunc_sat_f32x4_s", "i32x4.trunc_sat_f32x4_u",
];

/// The FPU's square root (correctly rounded; `f32::sqrt` needs std).
fn vsqrt(x: f32) -> f32 {
    let r: f32;
    // SAFETY: a register-only FPU instruction.
    unsafe { core::arch::asm!("vsqrt.f32 {r}, {x}", r = out(sreg) r, x = in(sreg) x, options(pure, nomem, nostack)) };
    r
}

/// Wasm `fmin` / `fmax`: NaN if either input is NaN, -0 < +0.
fn wasm_minmax(a: f32, b: f32, max: bool) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == b {
        let (a_neg, b_neg) = (a.is_sign_negative(), b.is_sign_negative());
        if (a_neg && !max) || (!a_neg && max) || a_neg == b_neg { a } else { b }
    } else if (a < b) != max {
        a
    } else {
        b
    }
}

/// One lane of a `float` op: Ok(bits) for an exact result, Err(()) when any NaN is right.
fn float_lane(op: &str, xb: u32, yb: u32) -> Result<u32, ()> {
    let (x, y) = (f32::from_bits(xb), f32::from_bits(yb));
    let f = |v: f32| if v.is_nan() { Err(()) } else { Ok(v.to_bits()) };
    let m = |c: bool| Ok(if c { u32::MAX } else { 0 });
    match op {
        "f32x4.add" => f(x + y),
        "f32x4.sub" => f(x - y),
        "f32x4.mul" => f(x * y),
        "f32x4.div" => f(x / y),
        "f32x4.min" => f(wasm_minmax(x, y, false)),
        "f32x4.max" => f(wasm_minmax(x, y, true)),
        "f32x4.pmin" => Ok(if y < x { yb } else { xb }),
        "f32x4.pmax" => Ok(if x < y { yb } else { xb }),
        "f32x4.neg" => Ok(xb ^ 0x8000_0000),
        "f32x4.abs" => Ok(xb & 0x7fff_ffff),
        "f32x4.sqrt" => f(vsqrt(x)),
        "f32x4.eq" => m(x == y),
        "f32x4.ne" => m(x != y),
        "f32x4.lt" => m(x < y),
        "f32x4.le" => m(x <= y),
        "f32x4.gt" => m(x > y),
        "f32x4.ge" => m(x >= y),
        "f32x4.convert_i32x4_s" => Ok((xb as i32 as f32).to_bits()),
        "f32x4.convert_i32x4_u" => Ok((xb as f32).to_bits()),
        "i32x4.trunc_sat_f32x4_s" => Ok(x as i32 as u32),
        "i32x4.trunc_sat_f32x4_u" => Ok(x as u32),
        _ => unreachable!(),
    }
}

/// The operations of the `double` export, in order.
const DOUBLE_OPS: [&str; 23] = [
    "f64x2.add", "f64x2.sub", "f64x2.mul", "f64x2.div", "f64x2.min", "f64x2.max", "f64x2.pmin",
    "f64x2.pmax", "f64x2.neg", "f64x2.abs", "f64x2.sqrt", "f64x2.eq", "f64x2.ne", "f64x2.lt",
    "f64x2.le", "f64x2.gt", "f64x2.ge", "f64x2.convert_low_i32x4_s", "f64x2.convert_low_i32x4_u",
    "f64x2.promote_low_f32x4", "f32x4.demote_f64x2_zero", "i32x4.trunc_sat_f64x2_s_zero",
    "i32x4.trunc_sat_f64x2_u_zero",
];

/// Wasm `fmin` / `fmax` on `f64`.
fn wasm_minmax64(a: f64, b: f64, max: bool) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_negative() != max { a } else { b }
    } else if (a < b) != max {
        a
    } else {
        b
    }
}

/// Whether `got` is the correctly rounded square root of `x`: checked with
/// the neighbouring doubles, as core has no `f64::sqrt`.
fn is_sqrt64(x: f64, got: f64) -> bool {
    if x.is_nan() || x < 0.0 {
        return got.is_nan();
    }
    if x == 0.0 || x.is_infinite() {
        return got.to_bits() == x.to_bits();
    }
    // r is right iff r^2 is the closest of r^2, prev(r)^2, next(r)^2 to x,
    // judged with an exact two-product (Dekker) error term.
    let err = |r: f64| {
        let p = r * r;
        let e = mul_err(r, r, p); // r*r = p + e exactly
        let d = ((p - x) + e).abs();
        if d.is_nan() { f64::INFINITY } else { d } // r * r overflowed
    };
    let (lo, hi) = (f64::from_bits(got.to_bits() - 1), f64::from_bits(got.to_bits() + 1));
    err(got) <= err(lo) && err(got) <= err(hi)
}

/// The rounding error of `p = a * b` (Dekker, no FMA).
fn mul_err(a: f64, b: f64, p: f64) -> f64 {
    let split = |v: f64| {
        let c = v * 134217729.0;
        let hi = c - (c - v);
        (hi, v - hi)
    };
    let ((ah, al), (bh, bl)) = (split(a), split(b));
    ((ah * bh - p) + ah * bl + al * bh) + al * bl
}

/// The 16 result bytes of a `double` op on the lanes of `x` and `y`,
/// or None for the lanes where any NaN is right (as a bit mask of lanes).
fn double_ref(op: &str, x: &[u8], y: &[u8]) -> ([u8; 16], u8) {
    let d = |b: &[u8], i: usize| f64::from_le_bytes(b[8 * i..8 * i + 8].try_into().unwrap());
    let w = |b: &[u8], i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap());
    let mut out = [0u8; 16];
    let mut nan_ok = 0u8;
    for i in 0..2 {
        let (a, b) = (d(x, i), d(y, i));
        let lane64: Option<u64> = match op {
            "f64x2.add" => Some((a + b).to_bits()),
            "f64x2.sub" => Some((a - b).to_bits()),
            "f64x2.mul" => Some((a * b).to_bits()),
            "f64x2.div" => Some((a / b).to_bits()),
            "f64x2.min" => Some(wasm_minmax64(a, b, false).to_bits()),
            "f64x2.max" => Some(wasm_minmax64(a, b, true).to_bits()),
            "f64x2.pmin" => Some(if b < a { b } else { a }.to_bits()),
            "f64x2.pmax" => Some(if a < b { b } else { a }.to_bits()),
            "f64x2.neg" => Some(a.to_bits() ^ (1 << 63)),
            "f64x2.abs" => Some(a.to_bits() & !(1 << 63)),
            "f64x2.sqrt" => Some(a.to_bits()), // checked separately
            "f64x2.eq" => Some(if a == b { u64::MAX } else { 0 }),
            "f64x2.ne" => Some(if a != b { u64::MAX } else { 0 }),
            "f64x2.lt" => Some(if a < b { u64::MAX } else { 0 }),
            "f64x2.le" => Some(if a <= b { u64::MAX } else { 0 }),
            "f64x2.gt" => Some(if a > b { u64::MAX } else { 0 }),
            "f64x2.ge" => Some(if a >= b { u64::MAX } else { 0 }),
            "f64x2.convert_low_i32x4_s" => Some((w(x, i) as i32 as f64).to_bits()),
            "f64x2.convert_low_i32x4_u" => Some((w(x, i) as f64).to_bits()),
            "f64x2.promote_low_f32x4" => Some((f32::from_bits(w(x, i)) as f64).to_bits()),
            _ => None,
        };
        if let Some(v) = lane64 {
            if f64::from_bits(v).is_nan() && !matches!(op, "f64x2.neg" | "f64x2.abs" | "f64x2.pmin" | "f64x2.pmax") {
                nan_ok |= 1 << i;
            }
            out[8 * i..8 * i + 8].copy_from_slice(&v.to_le_bytes());
            continue;
        }
        let lane32: u32 = match op {
            "f32x4.demote_f64x2_zero" => (a as f32).to_bits(),
            "i32x4.trunc_sat_f64x2_s_zero" => a as i32 as u32,
            "i32x4.trunc_sat_f64x2_u_zero" => a as u32,
            _ => unreachable!(),
        };
        if f32::from_bits(lane32).is_nan() && op.starts_with("f32x4") {
            nan_ok |= 1 << i;
        }
        out[4 * i..4 * i + 4].copy_from_slice(&lane32.to_le_bytes());
    }
    (out, nan_ok)
}

/// The operations of the `arith` export, in order (`#c`: by the constant `c`).
const ARITH_OPS: [&str; 68] = [
    "i16x8.mul",
    "i32x4.mul",
    "i64x2.mul",
    "i8x16.avgr_u",
    "i16x8.avgr_u",
    "i16x8.q15mulr_sat_s",
    "i32x4.dot_i16x8_s",
    "i8x16.narrow_i16x8_s",
    "i8x16.narrow_i16x8_u",
    "i16x8.narrow_i32x4_s",
    "i16x8.narrow_i32x4_u",
    "i16x8.extmul_low_i8x16_s",
    "i16x8.extmul_low_i8x16_u",
    "i16x8.extmul_high_i8x16_s",
    "i16x8.extmul_high_i8x16_u",
    "i32x4.extmul_low_i16x8_s",
    "i32x4.extmul_low_i16x8_u",
    "i32x4.extmul_high_i16x8_s",
    "i32x4.extmul_high_i16x8_u",
    "i64x2.extmul_low_i32x4_s",
    "i64x2.extmul_low_i32x4_u",
    "i64x2.extmul_high_i32x4_s",
    "i64x2.extmul_high_i32x4_u",
    "i8x16.abs",
    "i16x8.abs",
    "i32x4.abs",
    "i64x2.abs",
    "i8x16.popcnt",
    "i16x8.extend_low_i8x16_s",
    "i16x8.extend_low_i8x16_u",
    "i16x8.extend_high_i8x16_s",
    "i16x8.extend_high_i8x16_u",
    "i32x4.extend_low_i16x8_s",
    "i32x4.extend_low_i16x8_u",
    "i32x4.extend_high_i16x8_s",
    "i32x4.extend_high_i16x8_u",
    "i64x2.extend_low_i32x4_s",
    "i64x2.extend_low_i32x4_u",
    "i64x2.extend_high_i32x4_s",
    "i64x2.extend_high_i32x4_u",
    "i16x8.extadd_pairwise_i8x16_s",
    "i16x8.extadd_pairwise_i8x16_u",
    "i32x4.extadd_pairwise_i16x8_s",
    "i32x4.extadd_pairwise_i16x8_u",
    "i8x16.shl",
    "i8x16.shr_s",
    "i8x16.shr_u",
    "i16x8.shl",
    "i16x8.shr_s",
    "i16x8.shr_u",
    "i32x4.shl",
    "i32x4.shr_s",
    "i32x4.shr_u",
    "i64x2.shl",
    "i64x2.shr_s",
    "i64x2.shr_u",
    "i8x16.shl#9",
    "i8x16.shr_s#3",
    "i16x8.shr_s#5",
    "i16x8.shr_u#17",
    "i32x4.shl#7",
    "i64x2.shr_s#40",
    "v128.load8x8_s",
    "v128.load8x8_u",
    "v128.load16x4_s",
    "v128.load16x4_u",
    "v128.load32x2_s",
    "v128.load32x2_u",
];

fn sx(v: u64, bits: u32) -> i64 {
    ((v << (64 - bits)) as i64) >> (64 - bits)
}

fn to_lanes(v: &[u8], bits: u32) -> [u64; 16] {
    let mut out = [0u64; 16];
    for (o, l) in out.iter_mut().zip(lanes_of(v, bits)) {
        *o = l;
    }
    out
}

fn from_lanes(l: &[u64], bits: u32) -> [u8; 16] {
    let n = (bits / 8) as usize;
    let mut out = [0u8; 16];
    for i in 0..16 / n {
        out[i * n..(i + 1) * n].copy_from_slice(&l[i].to_le_bytes()[..n]);
    }
    out
}

/// The result of an `ARITH_OPS` operation on `x`, `y` (shift amount `n`;
/// the extending loads read `ld`).
fn arith_ref(op: &str, x: &[u8], y: &[u8], ld: &[u8], n: u32) -> [u8; 16] {
    let (op, n) = match op.split_once('#') {
        Some((o, c)) => (o, c.parse().unwrap()),
        None => (op, n),
    };
    let (shape, name) = op.split_once('.').unwrap();
    let signed = name.ends_with("_s");
    if let Some(l) = name.strip_prefix("load") {
        // `load8x8_s` etc.: `ld`'s half-width lanes, extended.
        let hb: u32 = l.split('x').next().unwrap().parse().unwrap();
        let src = to_lanes(ld, hb);
        let bits = 2 * hb;
        let m = if bits == 64 { u64::MAX } else { (1 << bits) - 1 };
        let r: [u64; 16] = core::array::from_fn(|i| if signed { sx(src[i], hb) as u64 & m } else { src[i] });
        return from_lanes(&r, bits);
    }
    let bits: u32 = shape[1..].split('x').next().unwrap().parse().unwrap();
    let lanes = (128 / bits) as usize;
    let m = if bits == 64 { u64::MAX } else { (1 << bits) - 1 };
    let (a, b) = (to_lanes(x, bits), to_lanes(y, bits));
    let hb = (bits / 2).max(8);
    let (ha, hy) = (to_lanes(x, hb), to_lanes(y, hb));
    let ext = |v: u64| if signed { sx(v, hb) as u64 & m } else { v };
    let off = if name.contains("high") { lanes } else { 0 };
    let sh = n % bits;
    let mut r = [0u64; 16];
    for i in 0..lanes {
        r[i] = match name {
            "mul" => a[i].wrapping_mul(b[i]) & m,
            "avgr_u" => (a[i] + b[i] + 1) >> 1,
            "q15mulr_sat_s" => ((sx(a[i], 16) * sx(b[i], 16) + 0x4000) >> 15).clamp(-32768, 32767) as u64 & m,
            "dot_i16x8_s" => {
                (sx(ha[2 * i], 16) * sx(hy[2 * i], 16) + sx(ha[2 * i + 1], 16) * sx(hy[2 * i + 1], 16)) as u64 & m
            }
            "abs" => sx(a[i], bits).unsigned_abs() & m,
            "popcnt" => u64::from(a[i].count_ones()),
            "shl" => (a[i] << sh) & m,
            "shr_u" => a[i] >> sh,
            "shr_s" => (sx(a[i], bits) >> sh) as u64 & m,
            _ if name.starts_with("narrow") => {
                let (wa, wb) = (to_lanes(x, 2 * bits), to_lanes(y, 2 * bits));
                let v = sx(if i < lanes / 2 { wa[i] } else { wb[i - lanes / 2] }, 2 * bits);
                let (lo, hi) = if signed { (-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1) } else { (0, (1i64 << bits) - 1) };
                v.clamp(lo, hi) as u64 & m
            }
            _ if name.starts_with("extmul") => ext(ha[off + i]).wrapping_mul(ext(hy[off + i])) & m,
            _ if name.starts_with("extend") => ext(ha[off + i]),
            _ if name.starts_with("extadd") => ext(ha[2 * i]).wrapping_add(ext(ha[2 * i + 1])) & m,
            _ => defmt::panic!("arith_ref: {}", op),
        };
    }
    from_lanes(&r, bits)
}

pub fn run() {
    in_sdram(run_inner)
}

fn run_inner() {
    let engine = match Engine::new(&{
        let mut c = config(None);
        c.with_custom_code_memory(Some(Arc::new(FlashCode)));
        c
    }) {
        Ok(e) => e,
        Err(e) => defmt::panic!("simdtest engine: {}", defmt::Display2Format(&e)),
    };
    // SAFETY: produced by native-precompile with this configuration, in flash, never modified.
    let module = match unsafe { Module::deserialize_raw(&engine, NonNull::from(&CWASM.0)) } {
        Ok(m) => m,
        Err(e) => defmt::panic!("simdtest module: {}", defmt::Display2Format(&e)),
    };
    let mut store = Store::new(&engine, ());
    let inst = match Instance::new(&mut store, &module, &[]) {
        Ok(i) => i,
        Err(e) => defmt::panic!("simdtest instance: {}", defmt::Display2Format(&e)),
    };
    let mem = inst.get_memory(&mut store, "mem").unwrap();
    let vec = inst.get_typed_func::<u32, ()>(&mut store, "vec").unwrap();
    let scalar = inst.get_typed_func::<u32, ()>(&mut store, "scalar").unwrap();
    let calls = inst.get_typed_func::<u32, u32>(&mut store, "calls").unwrap();
    let lanes = inst.get_typed_func::<u32, u32>(&mut store, "lanes").unwrap();
    let perm = inst.get_typed_func::<(), ()>(&mut store, "perm").unwrap();
    let cmp = inst.get_typed_func::<(), ()>(&mut store, "cmp").unwrap();
    let bits = inst.get_typed_func::<u32, ()>(&mut store, "bits").unwrap();
    let arith = inst.get_typed_func::<u32, ()>(&mut store, "arith").unwrap();
    let float = inst.get_typed_func::<(), ()>(&mut store, "float").unwrap();
    let double = inst.get_typed_func::<(), ()>(&mut store, "double").unwrap();

    // Pseudo-random inputs (xorshift32).
    let mut s = 0x1234_5678u32;
    {
        let m = mem.data_mut(&mut store);
        for i in 0..N {
            for base in [A, B] {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                m[base + i] = s as u8;
            }
        }
    }
    let want = {
        let m = mem.data(&store);
        kernel_ref(&m[A..A + N], &m[B..B + N])
    };

    let mut fail = 0u32;
    vec.call(&mut store, 1).unwrap();
    scalar.call(&mut store, 1).unwrap();
    {
        let m = mem.data(&store);
        for (name, base) in [("vec", C), ("scalar", D)] {
            if let Some(i) = (0..N).find(|&i| m[base + i] != want[i]) {
                error!("simdtest FAIL {}: byte {} got {=u8:#x}, want {=u8:#x}", name, i, m[base + i], want[i]);
                fail += 1;
            }
        }
    }
    let mut g = [0u8; 16];
    for n in [1u32, 2, 7, 1000] {
        let got = calls.call(&mut store, n).unwrap();
        let want = calls_ref(n, &mut g);
        if got != want {
            error!("simdtest FAIL calls({}): got {=u32:#x}, want {=u32:#x}", n, got, want);
            fail += 1;
        }
    }
    let mut lane_checks = 0u32;
    for x in [0u32, 1, 2, 7, 100, 127, 0x7f, 0x80, 0xff, 1000, 0x7fff, 0x8000, 0xfffe, 123_456, 0x00ff_ff00] {
        let got = lanes.call(&mut store, x).unwrap();
        let want = lanes_ref(x);
        lane_checks += 1;
        if got != want {
            error!("simdtest FAIL lanes({=u32:#x}): got {=u32:#x}, want {=u32:#x}", x, got, want);
            fail += 1;
        }
    }
    info!("simdtest: {} lane/splat checks done", lane_checks);

    // Shuffles and swizzle on pseudo-random bytes; indices cover 0..=255.
    let mut perm_checks = 0u32;
    for round in 0..64u32 {
        {
            let m = mem.data_mut(&mut store);
            for i in 0..48 {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                m[16384 + i] = s as u8;
            }
            // Mostly in-range indices in even rounds, any byte in odd ones.
            if round % 2 == 0 {
                for i in 0..16 {
                    m[16416 + i] %= 20;
                }
            }
        }
        perm.call(&mut store, ()).unwrap();
        let m = mem.data(&store);
        let xy = &m[16384..16416];
        for (k, mask) in PERM_MASKS.iter().enumerate() {
            for i in 0..16 {
                let (got, want) = (m[16432 + 16 * k + i], xy[usize::from(mask[i])]);
                perm_checks += 1;
                if got != want {
                    error!("simdtest FAIL shuffle {} byte {}: got {=u8:#x}, want {=u8:#x}", k, i, got, want);
                    fail += 1;
                }
            }
        }
        for i in 0..16 {
            let idx = usize::from(m[16416 + i]);
            let want = if idx < 16 { xy[idx] } else { 0 };
            let got = m[16496 + i];
            perm_checks += 1;
            if got != want {
                error!("simdtest FAIL swizzle byte {} (index {}): got {=u8:#x}, want {=u8:#x}", i, idx, got, want);
                fail += 1;
            }
        }
    }
    info!("simdtest: {} shuffle/swizzle byte checks done", perm_checks);

    // Compares, min/max, saturating ops and any/all_true on pseudo-random
    // lanes, with equal and zero lanes mixed in.
    let mut cmp_checks = 0u32;
    for round in 0..200u32 {
        {
            let m = mem.data_mut(&mut store);
            for i in 0..32 {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                m[20000 + i] = s as u8;
            }
            // Some rounds copy x's bytes into y (equal lanes), or zero some
            // of x (for all_true), or use extreme values.
            for i in 0..16 {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                match (round % 4, s % 4) {
                    (1, 0) | (1, 1) => m[20016 + i] = m[20000 + i],
                    (2, 0) => m[20000 + i] = 0,
                    (3, 0) => m[20000 + i] = 0x80,
                    (3, 1) => m[20016 + i] = 0x7f,
                    (3, 2) => m[20000 + i] = 0xff,
                    _ => {}
                }
            }
            if round % 8 == 7 {
                // All lanes non-zero.
                for i in 0..16 {
                    m[20000 + i] |= 1;
                }
            }
        }
        cmp.call(&mut store, ()).unwrap();
        let m = mem.data(&store);
        let (x, y) = (&m[20000..20016], &m[20016..20032]);
        for (k, &(bits, op)) in CMP_OPS.iter().enumerate() {
            let got = &m[20480 + 16 * k..20496 + 16 * k];
            for (lane, ((a, b), g)) in lanes_of(x, bits).zip(lanes_of(y, bits)).zip(lanes_of(got, bits)).enumerate() {
                let want = cmp_lane(bits, op, a, b);
                cmp_checks += 1;
                if g != want {
                    error!("simdtest FAIL i{}x {} lane {}: {=u64:#x}, {=u64:#x} -> got {=u64:#x}, want {=u64:#x}", bits, op, lane, a, b, g, want);
                    fail += 1;
                }
            }
        }
        let any = x.iter().any(|&b| b != 0) as u32;
        let all = |bits: u32| lanes_of(x, bits).all(|l| l != 0) as u32;
        for (k, want) in [any, all(8), all(16), all(32), all(64)].into_iter().enumerate() {
            let got = u32::from_le_bytes(m[24576 + 4 * k..24580 + 4 * k].try_into().unwrap());
            cmp_checks += 1;
            if got != want {
                error!("simdtest FAIL any/all_true {}: got {}, want {}", k, got, want);
                fail += 1;
            }
        }
    }
    info!("simdtest: {} compare/min/max/saturate lane checks done", cmp_checks);

    // Bitwise operations, bitselect, select, neg and bitmask.
    let mut bit_checks = 0u32;
    for round in 0..200u32 {
        {
            let m = mem.data_mut(&mut store);
            for i in 0..48 {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                m[20000 + i] = s as u8;
            }
        }
        let c = [0u32, 1, 0x8000_0000, 7][(round % 4) as usize];
        bits.call(&mut store, c).unwrap();
        let m = mem.data(&store);
        let (x, y, z) = (&m[20000..20016], &m[20016..20032], &m[20032..20048]);
        let mut want = [[0u8; 16]; 11];
        for i in 0..16 {
            want[0][i] = x[i] & y[i];
            want[1][i] = x[i] | y[i];
            want[2][i] = x[i] ^ y[i];
            want[3][i] = x[i] & !y[i];
            want[4][i] = !x[i];
            want[5][i] = (x[i] & z[i]) | (y[i] & !z[i]);
            want[6][i] = if c != 0 { x[i] } else { y[i] };
            want[7][i] = x[i].wrapping_neg();
        }
        for (k, lane_bytes) in [(8usize, 2usize), (9, 4), (10, 8)] {
            for (l, chunk) in x.chunks(lane_bytes).enumerate() {
                let v = chunk.iter().rev().fold(0u64, |a, &b| (a << 8) | u64::from(b)).wrapping_neg();
                want[k][l * lane_bytes..(l + 1) * lane_bytes].copy_from_slice(&v.to_le_bytes()[..lane_bytes]);
            }
        }
        for (k, w) in want.iter().enumerate() {
            let got = &m[28672 + 16 * k..28688 + 16 * k];
            bit_checks += 1;
            if got != w {
                error!("simdtest FAIL bits op {} (c={}): got {=[u8]:x}, want {=[u8]:x}", k, c, got, w[..]);
                fail += 1;
            }
        }
        for (k, lane_bytes) in [1usize, 2, 4, 8].into_iter().enumerate() {
            let want = x
                .chunks(lane_bytes)
                .enumerate()
                .fold(0u32, |acc, (l, chunk)| acc | (u32::from(chunk[lane_bytes - 1] >> 7) << l));
            let got = u32::from_le_bytes(m[29696 + 4 * k..29700 + 4 * k].try_into().unwrap());
            bit_checks += 1;
            if got != want {
                error!("simdtest FAIL bitmask {}-byte lanes: got {=u32:#x}, want {=u32:#x}", lane_bytes, got, want);
                fail += 1;
            }
        }
    }
    info!("simdtest: {} bitwise/select/neg/bitmask checks done", bit_checks);

    // Multiplies, narrowing/widening, pairwise adds, abs, popcnt, shifts and
    // extending loads, with extreme lanes mixed in.
    let mut arith_checks = 0u32;
    for round in 0..200u32 {
        {
            let m = mem.data_mut(&mut store);
            for i in 0..32 {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                m[20000 + i] = s as u8;
                if round % 4 == 3 {
                    m[20000 + i] = [0x80, 0x7f, 0xff, 0x00, 0x80, 0x00][(s >> 8) as usize % 6];
                }
            }
        }
        let n = round.wrapping_mul(7) % 70;
        arith.call(&mut store, n).unwrap();
        let m = mem.data(&store);
        let (x, y, ld) = (&m[20000..20016], &m[20016..20032], &m[20003..20011]);
        for (k, op) in ARITH_OPS.iter().enumerate() {
            let got = &m[32768 + 16 * k..32784 + 16 * k];
            let want = arith_ref(op, x, y, ld, n);
            arith_checks += 1;
            if got != want {
                error!("simdtest FAIL {} (n={}): x {=[u8]:x} y {=[u8]:x} got {=[u8]:x}, want {=[u8]:x}", op, n, x, y, got, want[..]);
                fail += 1;
            }
        }
    }
    info!("simdtest: {} integer arithmetic/shift/extend checks done", arith_checks);

    // f32x4 arithmetic, compares and conversions on a mix of random and special values
    // (zeros, infinities, NaNs, subnormals, integer-conversion limits).
    const SPECIAL: [u32; 16] = [
        0x0000_0000, 0x8000_0000, 0x3f80_0000, 0xbf80_0000, 0x7f80_0000, 0xff80_0000, 0x7fc0_0000,
        0xffc0_0001, 0x0000_0001, 0x807f_ffff, 0x4f00_0000, 0xcf00_0000, 0x4f80_0000, 0x4effffff,
        0x7f7f_ffff, 0x3eaa_aaab,
    ];
    let mut float_checks = 0u32;
    for round in 0..500u32 {
        {
            let m = mem.data_mut(&mut store);
            for i in 0..8 {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                let v = match (round + i as u32) % 3 {
                    0 => SPECIAL[(s >> 4) as usize % 16],
                    1 => s & 0xc7ff_ffff | 0x3800_0000, // moderate exponents
                    _ => s,
                };
                m[20000 + 4 * i..20004 + 4 * i].copy_from_slice(&v.to_le_bytes());
            }
        }
        float.call(&mut store, ()).unwrap();
        let m = mem.data(&store);
        let word = |a: usize| u32::from_le_bytes(m[a..a + 4].try_into().unwrap());
        for (k, op) in FLOAT_OPS.iter().enumerate() {
            for l in 0..4 {
                let (xb, yb) = (word(20000 + 4 * l), word(20016 + 4 * l));
                let got = word(36864 + 16 * k + 4 * l);
                float_checks += 1;
                let ok = match float_lane(op, xb, yb) {
                    Ok(want) => got == want,
                    Err(()) => f32::from_bits(got).is_nan(),
                };
                if !ok {
                    error!("simdtest FAIL {} lane {}: x {=u32:#x} y {=u32:#x} got {=u32:#x}, want {}", op, l, xb, yb, got, float_lane(op, xb, yb).ok());
                    fail += 1;
                }
            }
        }
    }
    info!("simdtest: {} f32x4 lane checks done", float_checks);

    // f64x2 (lane-wise through the Wasmtime f64 builtins on this single-precision FPU).
    const SPECIAL64: [u64; 16] = [
        0, 1 << 63, 0x3ff0_0000_0000_0000, 0xbff0_0000_0000_0000, 0x7ff0_0000_0000_0000,
        0xfff0_0000_0000_0000, 0x7ff8_0000_0000_0000, 0xfff8_0000_0000_0001, 1,
        0x800f_ffff_ffff_ffff, 0x41e0_0000_0000_0000, 0xc1e0_0000_0020_0000, 0x41ef_ffff_ffe0_0000,
        0x41f0_0000_0000_0000, 0x7fef_ffff_ffff_ffff, 0x3fd5_5555_5555_5555,
    ];
    let mut double_checks = 0u32;
    for round in 0..500u32 {
        {
            let m = mem.data_mut(&mut store);
            for i in 0..4 {
                let mut r = || {
                    s ^= s << 13;
                    s ^= s >> 17;
                    s ^= s << 5;
                    s
                };
                let v = match (round + i as u32) % 4 {
                    0 => SPECIAL64[(r() >> 4) as usize % 16],
                    1 => (u64::from(r()) << 32 | u64::from(r())) & 0xc0ff_ffff_ffff_ffff | 0x3800_0000_0000_0000,
                    2 => f64::from(f32::from_bits(r())).to_bits(), // exactly demotable
                    _ => u64::from(r()) << 32 | u64::from(r()),
                };
                m[20000 + 8 * i..20008 + 8 * i].copy_from_slice(&v.to_le_bytes());
            }
        }
        double.call(&mut store, ()).unwrap();
        let m = mem.data(&store);
        let (x, y) = (&m[20000..20016], &m[20016..20032]);
        for (k, op) in DOUBLE_OPS.iter().enumerate() {
            let got = &m[40960 + 16 * k..40976 + 16 * k];
            double_checks += 1;
            let ok = if *op == "f64x2.sqrt" {
                (0..2).all(|i| {
                    let f = |b: &[u8]| f64::from_le_bytes(b[8 * i..8 * i + 8].try_into().unwrap());
                    is_sqrt64(f(x), f(got))
                })
            } else {
                let (want, nan_ok) = double_ref(op, x, y);
                let lane = if op.starts_with("f64x2") { 8 } else { 4 };
                (0..16 / lane).all(|i| {
                    let (g, w) = (&got[lane * i..lane * (i + 1)], &want[lane * i..lane * (i + 1)]);
                    if nan_ok & (1 << i) != 0 {
                        if lane == 8 {
                            f64::from_le_bytes(g.try_into().unwrap()).is_nan()
                        } else {
                            f32::from_le_bytes(g.try_into().unwrap()).is_nan()
                        }
                    } else {
                        g == w
                    }
                })
            };
            if !ok {
                error!("simdtest FAIL {}: x {=[u8]:x} y {=[u8]:x} got {=[u8]:x}, want {=[u8]:x}", op, x, y, got, double_ref(op, x, y).0[..]);
                fail += 1;
            }
        }
    }
    info!("simdtest: {} f64x2 vector checks done", double_checks);

    const REPS: u32 = 100;
    let t0 = DWT::cycle_count();
    vec.call(&mut store, REPS).unwrap();
    let t_vec = DWT::cycle_count().wrapping_sub(t0);
    let t0 = DWT::cycle_count();
    scalar.call(&mut store, REPS).unwrap();
    let t_scalar = DWT::cycle_count().wrapping_sub(t0);
    info!(
        "simdtest kernel ({} x {} B, i8x16.add + i16x8.sub): v128 {} cycles, scalar wasm {} cycles, speedup x100 {}; .cwasm {} B",
        REPS, N, t_vec, t_scalar, t_scalar as u64 * 100 / t_vec as u64, CWASM.0.len()
    );
    if fail == 0 {
        info!("simdtest: ALL PASSED");
    } else {
        error!("simdtest: FAILED ({} checks)", fail);
    }
}
