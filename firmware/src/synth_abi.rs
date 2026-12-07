//! Embedder side of synth's `--relocatable` ARM ABI (synth docs/embedder-abi-relocatable-arm.md).
//!
//! synth's code addresses everything register-relative:
//!   R11 = linear-memory base, R10 = linear-memory size in bytes, R9 = globals-table base.
//! It never writes those registers; whoever calls into it must set them.
//!
//! rustc/LLVM cannot reserve R10/R11 (only `+reserve-r9` exists), so instead of "set once at boot"
//! every call goes through `synth_call`, which saves the caller's R9–R11, loads the contract
//! values, calls the export and restores them. The ABI document explicitly allows per-call
//! re-establishment. It is sound as long as nothing that runs *during* the export writes R9–R11
//! without restoring them: the module has no imports (no callbacks into Rust), Embassy is
//! cooperative (no task switch inside a synchronous call), and interrupt handlers are AAPCS
//! functions that preserve callee-saved registers.
//!
//! Consequence: `synth verify-embedder` (a static check stricter than the runtime contract)
//! will refuse this firmware, because ordinary Rust code legitimately saves and restores R9–R11.

use core::mem::MaybeUninit;
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, Ordering};

include!(concat!(env!("OUT_DIR"), "/wasm_layout.rs"));

#[repr(C, align(8))]
struct LinMem([u8; LINMEM_BYTES]);

/// The module's linear memory: one wasm page in CCM RAM (see memory.x).
#[unsafe(link_section = ".wasm_linmem")]
static mut LINMEM: MaybeUninit<LinMem> = MaybeUninit::uninit();

/// The module's globals table (`__stack_pointer` etc.).
static mut GLOBALS: [u32; GLOBALS_INIT.len()] = [0; GLOBALS_INIT.len()];

/// Contract values loaded by the trampoline. Field order is fixed by the assembly below.
#[repr(C)]
struct SynthCtx {
    linmem_base: u32,
    linmem_size: u32,
    globals_base: u32,
}

#[unsafe(no_mangle)]
static mut SYNTH_CTX: SynthCtx = SynthCtx { linmem_base: 0, linmem_size: 0, globals_base: 0 };

// synth_call(a0, a1, a2, f): call synth export `f` with up to three i32 args, result in r0.
// 6 registers pushed = 24 bytes, keeping SP 8-byte aligned (AAPCS).
core::arch::global_asm!(
    r#"
    .section .text.synth_call,"ax",%progbits
    .global synth_call
    .type synth_call,%function
    .thumb_func
synth_call:
    push {{r4, r9, r10, r11, ip, lr}}
    ldr r4, ={ctx}
    ldr r11, [r4, #0]
    ldr r10, [r4, #4]
    ldr r9, [r4, #8]
    blx r3
    pop {{r4, r9, r10, r11, ip, pc}}
    .ltorg
    .size synth_call, . - synth_call
"#,
    ctx = sym SYNTH_CTX,
);

type Export = unsafe extern "C" fn();

unsafe extern "C" {
    fn synth_call(a0: u32, a1: u32, a2: u32, f: Export) -> u32;

    // Exports of build/monitors.o. Declared argument-less: only their addresses are used,
    // the real signatures are applied by `synth_call`.
    fn mon_init();
    fn mon_configure();
    fn mon_temp();
    fn mon_door();
    fn mon_tick();
}

static TAKEN: AtomicBool = AtomicBool::new(false);

/// The single instance of the AoT-compiled wasm module.
pub struct WasmMonitors(());

impl WasmMonitors {
    /// Instantiate the module: zero linear memory, apply data segments, seed globals, run
    /// `mon_init`. Returns `None` if an instance already exists.
    pub fn instantiate() -> Option<Self> {
        if TAKEN.swap(true, Ordering::AcqRel) {
            return None;
        }
        let mut this = WasmMonitors(());
        this.reset();
        Some(this)
    }

    /// Re-instantiate in place (fresh linear memory, globals and module state).
    pub fn reset(&mut self) {
        // SAFETY: `&mut self` proves exclusive access to the one instance and its memory.
        unsafe {
            let mem = &mut (*addr_of_mut!(LINMEM)).as_mut_ptr().as_mut().unwrap().0;
            mem.fill(0);
            for (off, bytes) in DATA_SEGMENTS {
                mem[*off..*off + bytes.len()].copy_from_slice(bytes);
            }
            *addr_of_mut!(GLOBALS) = GLOBALS_INIT;
            *addr_of_mut!(SYNTH_CTX) = SynthCtx {
                linmem_base: mem.as_ptr() as u32,
                linmem_size: LINMEM_BYTES as u32,
                globals_base: addr_of!(GLOBALS) as u32,
            };
            self.call(0, 0, 0, mon_init);
        }
    }

    #[inline(always)]
    fn call(&mut self, a0: u32, a1: u32, a2: u32, f: Export) -> u32 {
        // SAFETY: the context is initialised (by `reset`) and `&mut self` serialises calls.
        unsafe { synth_call(a0, a1, a2, f) }
    }

    pub fn configure(&mut self, freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> u32 {
        self.call(freeze_cc as u32, overheat_cc as u32, rate_cc as u32, mon_configure)
    }
    pub fn temp_reading(&mut self, value_cc: i32, time_s: u32) -> u32 {
        self.call(value_cc as u32, time_s, 0, mon_temp)
    }
    pub fn door_event(&mut self, open: bool, time_s: u32) -> u32 {
        self.call(open as u32, time_s, 0, mon_door)
    }
    pub fn tick(&mut self, time_s: u32) -> u32 {
        self.call(time_s, 0, 0, mon_tick)
    }

    /// Address range of the linear memory, for diagnostics.
    pub fn linmem_range(&self) -> (u32, u32) {
        // SAFETY: plain read of the context.
        let ctx = unsafe { &*addr_of!(SYNTH_CTX) };
        (ctx.linmem_base, ctx.linmem_base + ctx.linmem_size)
    }
}
