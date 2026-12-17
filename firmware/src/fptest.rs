//! Float self-test for the native Wasmtime engine on a single-precision-only FPU (feature
//! `wasmtime-native`). `build/fptest.thumb.cwasm` is `fptest/fptest.wat` compiled with the
//! backend setting `has_fp64=false`: f32 is VFP, f64 is Wasmtime's builtins (soft-float). Every
//! result is compared bit for bit with the expected one (`fptest_vectors.rs` for the unary and
//! conversion operations; the binary ones are computed here, f64 by compiler-builtins' soft-float).

use alloc::sync::Arc;
use core::ptr::NonNull;
use cortex_m::peripheral::DWT;
use defmt::{error, info};
use wasmtime_arm32::{Engine, Instance, Module, Store, TypedFunc};

use crate::fptest_vectors::*;
use crate::heap::in_sdram;
use crate::native::FlashCode;
use crate::native_config::config;

#[repr(C, align(4096))]
struct Aligned<T: ?Sized>(T);

static CWASM: &Aligned<[u8]> =
    &Aligned(*include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../build/fptest.thumb.cwasm")));

pub const CWASM_BYTES: usize = CWASM.0.len();

#[derive(Default)]
struct Counts {
    pass: u32,
    fail: u32,
    traps: u32,
}

impl Counts {
    fn check(&mut self, ok: bool, what: &str, a: u64, b: u64, got: u64, want: u64) {
        if ok {
            self.pass += 1;
        } else {
            self.fail += 1;
            if self.fail <= 30 {
                error!("fptest FAIL {} ({=u64:#x}, {=u64:#x}): got {=u64:#x}, want {=u64:#x}", what, a, b, got, want);
            }
        }
    }
    /// Bit-exact, except that any NaN equals any NaN (wasm leaves the payload nondeterministic).
    fn bits32(&mut self, what: &str, a: u64, b: u64, got: Result<u32, ()>, want: u32) {
        let ok = match got {
            Ok(g) => g == want || (f32::from_bits(g).is_nan() && f32::from_bits(want).is_nan()),
            Err(()) => false,
        };
        self.check(ok, what, a, b, got.unwrap_or(0xdead_dead) as u64, want as u64);
    }
    fn bits64(&mut self, what: &str, a: u64, b: u64, got: Result<u64, ()>, want: u64) {
        let ok = match got {
            Ok(g) => g == want || (f64::from_bits(g).is_nan() && f64::from_bits(want).is_nan()),
            Err(()) => false,
        };
        self.check(ok, what, a, b, got.unwrap_or(0xdead_dead_dead_dead), want);
    }
    /// An export that must trap (`Err`) or give exactly `want`.
    fn trunc(&mut self, what: &str, a: u64, got: Result<u64, ()>, want: Option<u64>) {
        match (got, want) {
            (Err(()), None) => {
                self.pass += 1;
                self.traps += 1;
            }
            (Ok(g), Some(w)) => self.check(g == w, what, a, 0, g, w),
            (Ok(g), None) => self.check(false, what, a, 1, g, 0), // should have trapped
            (Err(()), Some(w)) => self.check(false, what, a, 2, 0, w), // trapped, should not have
        }
    }
}

struct Wasm {
    store: Store<()>,
    inst: Instance,
}

impl Wasm {
    fn f<P: wasmtime_arm32::WasmParams, R: wasmtime_arm32::WasmResults>(&mut self, name: &str) -> TypedFunc<P, R> {
        self.inst.get_typed_func(&mut self.store, name).unwrap_or_else(|e| {
            defmt::panic!("fptest export {}: {}", name, defmt::Display2Format(&e))
        })
    }
}

/// Wasm semantics of `min`/`max`: NaN if either is NaN, and -0 < +0.
fn wmin32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() { f32::NAN } else if a == b { f32::from_bits(a.to_bits() | b.to_bits()) } else if a < b { a } else { b }
}
fn wmax32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() { f32::NAN } else if a == b { f32::from_bits(a.to_bits() & b.to_bits()) } else if a > b { a } else { b }
}
fn wmin64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else if a == b { f64::from_bits(a.to_bits() | b.to_bits()) } else if a < b { a } else { b }
}
fn wmax64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else if a == b { f64::from_bits(a.to_bits() & b.to_bits()) } else if a > b { a } else { b }
}

const OPS32: [u32; 16] = [
    0x0000_0000, 0x8000_0000, 0x3f80_0000, 0xbf80_0000, 0x4048_0000, 0x3dcc_cccd, 0x7f7f_ffff, 0x0080_0000,
    0x0000_0001, 0x7f80_0000, 0xff80_0000, 0x7fc0_0000, 0x4b80_0000, 0xc2f6_e979, 0x4cbe_bc20, 0x3eaa_aaab,
];
const OPS64: [u64; 16] = [
    0x0000_0000_0000_0000, 0x8000_0000_0000_0000, 0x3ff0_0000_0000_0000, 0xbff0_0000_0000_0000,
    0x4009_21fb_5444_2d18, 0x3fb9_9999_9999_999a, 0x7fef_ffff_ffff_ffff, 0x0010_0000_0000_0000,
    0x0000_0000_0000_0001, 0x7ff0_0000_0000_0000, 0xfff0_0000_0000_0000, 0x7ff8_0000_0000_0000,
    0x4330_0000_0000_0000, 0xc05e_dd2f_1a9f_be77, 0x41d0_0000_0000_0000, 0x3fd5_5555_5555_5555,
];

/// The same loop as `f64_loop` in `fptest.wat`, in Rust (soft-float f64 on this MCU).
#[inline(never)]
pub fn loop_ref(n: i32, x: f64) -> f64 {
    let mut y = 1.0f64;
    let mut s = 0.0f64;
    for i in 0..n {
        let t = i as f64 * 0.001;
        y = y - (y * y - x) / (2.0 * y);
        s = s + (((0.5 * t + 0.25) * t + 0.125) * t + 0.0625);
    }
    s + y
}

fn instance(engine: &Engine) -> wasmtime_arm32::Result<Wasm> {
    // SAFETY: the bytes were produced by native-precompile with this configuration and
    // has_fp64=false, live in flash for the whole program and are never modified.
    let module = unsafe { Module::deserialize_raw(engine, NonNull::from(&CWASM.0))? };
    let mut store = Store::new(engine, ());
    let inst = Instance::new(&mut store, &module, &[])?;
    Ok(Wasm { store, inst })
}

macro_rules! run {
    ($w:ident, $name:expr, $p:ty, $r:ty, $args:expr) => {{
        let f = $w.f::<$p, $r>($name);
        f.call(&mut $w.store, $args).map_err(|_| ())
    }};
}

pub fn run() {
    in_sdram(run_inner)
}

fn run_inner() {
    let t0 = DWT::cycle_count();
    let engine = match Engine::new(&{
        let mut c = config(None);
        c.with_custom_code_memory(Some(Arc::new(FlashCode)));
        c
    }) {
        Ok(e) => e,
        Err(e) => defmt::panic!("fptest engine: {}", defmt::Display2Format(&e)),
    };
    let mut w = match instance(&engine) {
        Ok(w) => w,
        Err(e) => defmt::panic!("fptest instance: {}", defmt::Display2Format(&e)),
    };
    info!("fptest: .cwasm {} B in flash, load+instantiate {} cycles", CWASM_BYTES, DWT::cycle_count().wrapping_sub(t0));
    let mut c = Counts::default();

    // Unary f32/f64 operations and promote/demote.
    // Unary f32/f64 operations (floats cross as bit patterns) and promote/demote.
    for (name, table) in [("f32_sqrt", F32_SQRT), ("f32_floor", F32_FLOOR), ("f32_ceil", F32_CEIL), ("f32_trunc", F32_TRUNC),
        ("f32_nearest", F32_NEAREST), ("f32_neg", F32_NEG), ("f32_abs", F32_ABS)] {
        for &(x, e) in table {
            let got = run!(w, name, (u32,), u32, (x,));
            c.bits32(name, x as u64, 0, got, e);
        }
    }
    for (name, table) in [("f64_sqrt", F64_SQRT), ("f64_floor", F64_FLOOR), ("f64_ceil", F64_CEIL), ("f64_trunc", F64_TRUNC),
        ("f64_nearest", F64_NEAREST), ("f64_neg", F64_NEG), ("f64_abs", F64_ABS)] {
        for &(x, e) in table {
            let got = run!(w, name, (u64,), u64, (x,));
            c.bits64(name, x, 0, got, e);
        }
    }
    for &(x, e) in F32_DEMOTE {
        let got = run!(w, "f32_demote_f64", (u64,), u32, (x,));
        c.bits32("f32_demote_f64", x, 0, got, e);
    }
    for &(x, e) in F64_PROMOTE {
        let got = run!(w, "f64_promote_f32", (u32,), u64, (x,));
        c.bits64("f64_promote_f32", x as u64, 0, got, e);
    }

    // Binary arithmetic and compares over all pairs of the operand sets.
    for &a in &OPS32 {
        for &b in &OPS32 {
            let (fa, fb) = (f32::from_bits(a), f32::from_bits(b));
            let (ia, ib) = (a, b);
            let r = |c_: &mut Counts, n: &str, got: Result<u32, ()>, want: f32| c_.bits32(n, ia as u64, ib as u64, got, want.to_bits());
            r(&mut c, "f32_add", run!(w, "f32_add", (u32, u32), u32, (a, b)), fa + fb);
            r(&mut c, "f32_sub", run!(w, "f32_sub", (u32, u32), u32, (a, b)), fa - fb);
            r(&mut c, "f32_mul", run!(w, "f32_mul", (u32, u32), u32, (a, b)), fa * fb);
            r(&mut c, "f32_div", run!(w, "f32_div", (u32, u32), u32, (a, b)), fa / fb);
            r(&mut c, "f32_min", run!(w, "f32_min", (u32, u32), u32, (a, b)), wmin32(fa, fb));
            r(&mut c, "f32_max", run!(w, "f32_max", (u32, u32), u32, (a, b)), wmax32(fa, fb));
            let cs = f32::from_bits((a & 0x7fff_ffff) | (b & 0x8000_0000));
            r(&mut c, "f32_copysign", run!(w, "f32_copysign", (u32, u32), u32, (a, b)), cs);
            let cmp: [(&str, bool); 6] = [("f32_eq", fa == fb), ("f32_ne", fa != fb), ("f32_lt", fa < fb), ("f32_le", fa <= fb), ("f32_gt", fa > fb), ("f32_ge", fa >= fb)];
            for (n, want) in cmp {
                let got = run!(w, n, (u32, u32), u32, (a, b)).map(|v| v as u64);
                let g = got.unwrap_or(7);
                c.check(g == want as u64, n, a as u64, b as u64, g, want as u64);
            }
        }
    }
    for &a in &OPS64 {
        for &b in &OPS64 {
            let (fa, fb) = (f64::from_bits(a), f64::from_bits(b));
            let r = |c_: &mut Counts, n: &str, got: Result<u64, ()>, want: f64| c_.bits64(n, a, b, got, want.to_bits());
            r(&mut c, "f64_add", run!(w, "f64_add", (u64, u64), u64, (a, b)), fa + fb);
            r(&mut c, "f64_sub", run!(w, "f64_sub", (u64, u64), u64, (a, b)), fa - fb);
            r(&mut c, "f64_mul", run!(w, "f64_mul", (u64, u64), u64, (a, b)), fa * fb);
            r(&mut c, "f64_div", run!(w, "f64_div", (u64, u64), u64, (a, b)), fa / fb);
            r(&mut c, "f64_min", run!(w, "f64_min", (u64, u64), u64, (a, b)), wmin64(fa, fb));
            r(&mut c, "f64_max", run!(w, "f64_max", (u64, u64), u64, (a, b)), wmax64(fa, fb));
            let cs = f64::from_bits((a & !(1 << 63)) | (b & (1 << 63)));
            r(&mut c, "f64_copysign", run!(w, "f64_copysign", (u64, u64), u64, (a, b)), cs);
            let cmp: [(&str, bool); 6] = [("f64_eq", fa == fb), ("f64_ne", fa != fb), ("f64_lt", fa < fb), ("f64_le", fa <= fb), ("f64_gt", fa > fb), ("f64_ge", fa >= fb)];
            for (n, want) in cmp {
                let got = run!(w, n, (u64, u64), u32, (a, b)).map(|v| v as u64);
                let g = got.unwrap_or(7);
                c.check(g == want as u64, n, a, b, g, want as u64);
            }
        }
    }

    // Float -> integer, trapping and saturating.
    macro_rules! trunc_tests {
        ($($name:expr, $table:expr, $fi:ty, $it:ty;)*) => {$(
            for &(x, e) in $table {
                let got = run!(w, $name, ($fi,), $it, (x,)).map(|v| v as u64);
                c.trunc($name, x as u64, got, e);
            }
        )*};
    }
    trunc_tests! {
        "i32_trunc_f32_s", I32_TRUNC_F32_S, u32, u32;
        "i32_trunc_f32_u", I32_TRUNC_F32_U, u32, u32;
        "i32_trunc_f64_s", I32_TRUNC_F64_S, u64, u32;
        "i32_trunc_f64_u", I32_TRUNC_F64_U, u64, u32;
        "i64_trunc_f32_s", I64_TRUNC_F32_S, u32, u64;
        "i64_trunc_f32_u", I64_TRUNC_F32_U, u32, u64;
        "i64_trunc_f64_s", I64_TRUNC_F64_S, u64, u64;
        "i64_trunc_f64_u", I64_TRUNC_F64_U, u64, u64;
        "i32_trunc_sat_f32_s", I32_TRUNC_SAT_F32_S, u32, u32;
        "i32_trunc_sat_f32_u", I32_TRUNC_SAT_F32_U, u32, u32;
        "i32_trunc_sat_f64_s", I32_TRUNC_SAT_F64_S, u64, u32;
        "i32_trunc_sat_f64_u", I32_TRUNC_SAT_F64_U, u64, u32;
        "i64_trunc_sat_f32_s", I64_TRUNC_SAT_F32_S, u32, u64;
        "i64_trunc_sat_f32_u", I64_TRUNC_SAT_F32_U, u32, u64;
        "i64_trunc_sat_f64_s", I64_TRUNC_SAT_F64_S, u64, u64;
        "i64_trunc_sat_f64_u", I64_TRUNC_SAT_F64_U, u64, u64;
    }

    // Integer -> float.
    macro_rules! convert_tests {
        ($($name:expr, $table:expr, $ii:ty, $fr:ty, $bits:ident;)*) => {$(
            for &(x, e) in $table {
                let got = run!(w, $name, ($ii,), $fr, (x as $ii,));
                c.$bits($name, x, 0, got, e);
            }
        )*};
    }
    convert_tests! {
        "f32_convert_i32_s", F32_CONVERT_I32_S, u32, u32, bits32;
        "f32_convert_i32_u", F32_CONVERT_I32_U, u32, u32, bits32;
        "f32_convert_i64_s", F32_CONVERT_I64_S, u64, u32, bits32;
        "f32_convert_i64_u", F32_CONVERT_I64_U, u64, u32, bits32;
        "f64_convert_i32_s", F64_CONVERT_I32_S, u32, u64, bits64;
        "f64_convert_i32_u", F64_CONVERT_I32_U, u32, u64, bits64;
        "f64_convert_i64_s", F64_CONVERT_I64_S, u64, u64, bits64;
        "f64_convert_i64_u", F64_CONVERT_I64_U, u64, u64, bits64;
    }

    // Direct f64 / f32 parameters, select, memory, mixed register classes.
    let pi = core::f64::consts::PI;
    let got = run!(w, "f64_add_direct", (f64, f64), f64, (pi, 1.0e-3));
    c.bits64("f64_add_direct", pi.to_bits(), 0, got.map(f64::to_bits), (pi + 1.0e-3).to_bits());
    for sel in [0i32, 1] {
        let got = run!(w, "f64_select", (f64, f64, i32), f64, (pi, -2.5, sel));
        c.bits64("f64_select", sel as u64, 0, got.map(f64::to_bits), if sel != 0 { pi } else { -2.5 }.to_bits());
    }
    let (x, y) = (-1.25f64, 7.5f64);
    let got = run!(w, "f64_neg_abs_copysign", (f64, f64), f64, (x, y));
    c.bits64("f64_neg_abs_copysign", x.to_bits(), y.to_bits(), got.map(f64::to_bits), ((-x) + (1.25 + 1.25)).to_bits());
    // 8-aligned, only 4-aligned, and the last valid address; and one out of bounds that must trap.
    for addr in [0i32, 4, 65528, 1001] {
        let got = run!(w, "f64_mem", (i32, f64), f64, (addr, pi));
        c.bits64("f64_mem", addr as u64, 0, got.map(f64::to_bits), pi.to_bits());
    }
    let got = run!(w, "f64_load", (i32,), f64, (65532,)).map(f64::to_bits);
    c.trunc("f64_load oob", 65532, got.map(|_| 0), None);
    let got = run!(w, "f64_load", (i32,), f64, (4,)).map(f64::to_bits); // still there from the store at 4
    c.bits64("f64_load", 4, 0, got, pi.to_bits());
    let got = run!(w, "f32_mem", (i32, f32), f32, (2, 1.5f32)).map(|v| v.to_bits());
    c.bits32("f32_mem", 2, 0, got, 1.5f32.to_bits());
    let got = run!(w, "mixed", (f32, f64, i32), f64, (1.5f32, pi, -3));
    c.bits64("mixed", 0, 0, got.map(f64::to_bits), (((1.5f32 * 3.0f32) as f64) + pi * (-3i32 as f64)).to_bits());

    info!("fptest: {} passed, {} failed, {} expected traps taken", c.pass, c.fail, c.traps);

    // Timing: 1000 iterations of the Newton step and polynomial, wasm vs native Rust.
    let n = 1000;
    let x = core::hint::black_box(2.0f64);
    let t = DWT::cycle_count();
    let r_native = loop_ref(n, x);
    let native_cycles = DWT::cycle_count().wrapping_sub(t);
    let f = w.f::<(i32, f64), f64>("f64_loop");
    let t = DWT::cycle_count();
    let r_wasm = f.call(&mut w.store, (n, x));
    let wasm_cycles = DWT::cycle_count().wrapping_sub(t);
    let ok = matches!(r_wasm, Ok(v) if v.to_bits() == r_native.to_bits());
    info!(
        "fptest f64 loop (1000 iterations of Newton step + cubic): wasm {} cycles, native Rust (soft-float) {} cycles, ratio x100 {}, bit-identical {}, result {=u64:#x}",
        wasm_cycles, native_cycles, wasm_cycles as u64 * 100 / native_cycles.max(1) as u64, ok, r_native.to_bits()
    );
    // The same loop on f32 hardware would not be comparable; for scale, one VFP f32 loop in Rust.
    let t = DWT::cycle_count();
    let r32 = loop_ref32(n, core::hint::black_box(2.0f32));
    let f32_cycles = DWT::cycle_count().wrapping_sub(t);
    info!("fptest f32 loop in native Rust (VFP hardware, for scale): {} cycles, result {=u32:#x}", f32_cycles, r32.to_bits());
    if c.fail != 0 || !ok {
        error!("fptest: FAILED");
    } else {
        info!("fptest: ALL PASSED");
    }
}

#[inline(never)]
fn loop_ref32(n: i32, x: f32) -> f32 {
    let mut y = 1.0f32;
    let mut s = 0.0f32;
    for i in 0..n {
        let t = i as f32 * 0.001;
        y = y - (y * y - x) / (2.0 * y);
        s = s + (((0.5 * t + 0.25) * t + 0.125) * t + 0.0625);
    }
    s + y
}
