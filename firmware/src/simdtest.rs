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
