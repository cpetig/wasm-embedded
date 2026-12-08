//! The fused module in WAMR (wasm-micro-runtime): interpreted (feature `wamr-interp`) or
//! AoT-compiled by wamrc (feature `wamr-aot`). Both go through WAMR's public C API
//! (wamr/glue.c); build_wamr.rs compiles the runtime and prepares the module.
//!
//! All of WAMR's memory, including the linear memory, comes from the SRAM heap, like wasmi's.
//! One [`Wamr`] exists at a time; dropping it frees everything.

use alloc::alloc::{Layout, alloc, dealloc};
use alloc::vec::Vec;
use core::ffi::{CStr, c_char};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::synth_abi::EXPORT_NAMES;

/// Header in front of every block, since C's `free` does not pass the size: [size, MAGIC].
const HDR: usize = 8;
/// Tells blocks from here apart from other pointers: WAMR's AoT loader `munmap`s the text inside
/// the file buffer (see [`Wamr::aot_ram`]), which a heap must ignore.
const MAGIC: usize = 0x57414d52;

fn layout(size: usize) -> Layout {
    Layout::from_size_align(size + HDR, 8).unwrap()
}

#[unsafe(no_mangle)]
extern "C" fn wamr_alloc(size: u32) -> *mut u8 {
    // SAFETY: the layout is non-empty; the header records the size for `wamr_free`.
    unsafe {
        let p = alloc(layout(size as usize));
        if p.is_null() {
            defmt::error!("wamr: allocation of {} B failed", size);
            return p;
        }
        p.cast::<[usize; 2]>().write([size as usize, MAGIC]);
        p.add(HDR)
    }
}

/// Frees `p` if it is a block from `wamr_alloc`, and says whether it was.
///
/// # Safety
/// `p` is such a block, or points at least `HDR` bytes into some other live buffer.
unsafe fn release(p: *mut u8) -> bool {
    // SAFETY: per the contract, the header bytes are readable.
    unsafe {
        let base = p.sub(HDR);
        let [size, magic] = base.cast::<[usize; 2]>().read_unaligned();
        if magic != MAGIC {
            return false;
        }
        base.cast::<[usize; 2]>().write([0, 0]);
        dealloc(base, layout(size));
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn wamr_free(p: *mut u8) {
    // SAFETY: C's `free` contract.
    if !p.is_null() && !unsafe { release(p) } {
        defmt::panic!("wamr: free of a foreign pointer");
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn wamr_unmap(p: *mut u8) {
    if !p.is_null() {
        // SAFETY: a mapping from `wamr_alloc`, or the text inside the AoT file buffer, which
        // starts well past the file's header.
        unsafe { release(p) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn wamr_realloc(p: *mut u8, size: u32) -> *mut u8 {
    let new = wamr_alloc(size);
    if !p.is_null() && !new.is_null() {
        // SAFETY: both are blocks from `wamr_alloc` with the sizes in their headers.
        unsafe {
            let old = p.sub(HDR).cast::<usize>().read();
            core::ptr::copy_nonoverlapping(p, new, old.min(size as usize));
            wamr_free(p);
        }
    }
    new
}

#[unsafe(no_mangle)]
unsafe extern "C" fn wamr_log(msg: *const c_char) {
    // SAFETY: a NUL-terminated string from the C side.
    let msg = unsafe { CStr::from_ptr(msg) };
    defmt::warn!("wamr: {}", msg.to_str().unwrap_or("?"));
}

#[unsafe(no_mangle)]
extern "C" fn wamr_abort() -> ! {
    defmt::panic!("wamr: abort")
}

unsafe extern "C" {
    fn wamr_rt_load(bytes: *mut u8, len: u32, freeable: i32, names: *const *const c_char) -> i32;
    fn wamr_rt_reset(names: *const *const c_char) -> i32;
    fn wamr_rt_unload();
    fn wamr_rt_memory_bytes() -> u32;
    fn wamr_rt_call(func: i32, argc: u32, argv: *mut u32) -> u32;
}

/// Export names as C strings.
struct Names {
    _owned: [alloc::ffi::CString; 4],
    ptrs: [*const c_char; 4],
}

fn names() -> Names {
    let owned = EXPORT_NAMES.map(|n| alloc::ffi::CString::new(n).unwrap());
    let ptrs = core::array::from_fn(|i| owned[i].as_ptr());
    Names { _owned: owned, ptrs }
}

#[cfg(feature = "wamr-aot")]
#[repr(C, align(8))]
struct Aligned<B: ?Sized>(B);

static TAKEN: AtomicBool = AtomicBool::new(false);

/// The runtime with one loaded module and instance.
pub struct Wamr {
    names: Names,
    /// The module's bytes, if the runtime refers to them after loading.
    _file: Option<Vec<u8>>,
}

impl Wamr {
    /// The interpreter. The loader needs a writable copy of the module; with
    /// `wasm_binary_freeable` the fast interpreter keeps nothing of it, while the classic one runs
    /// the (rewritten in place) bytecode itself.
    #[cfg(feature = "wamr-interp")]
    pub fn interp() -> Self {
        static WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wamr/mon.wasm"));
        let mut copy = Vec::from(WASM);
        let classic = env!("WAMR_SETTINGS").starts_with("classic");
        let names = Self::load(copy.as_mut_ptr(), copy.len(), !classic);
        Wamr { names, _file: classic.then_some(copy) }
    }

    /// wamrc's XIP output: the file stays in flash and its code runs from there.
    #[cfg(feature = "wamr-aot")]
    pub fn aot_xip() -> Self {
        static AOT: &Aligned<[u8]> = &Aligned(*include_bytes!(concat!(env!("OUT_DIR"), "/wamr/mon_xip.aot")));
        // The XIP loader only reads the file.
        Wamr { names: Self::load(AOT.0.as_ptr().cast_mut(), AOT.0.len(), false), _file: None }
    }

    /// wamrc's normal output, copied to the heap (SRAM). The loader keeps referring to that copy
    /// (names, data segments), and moves code and rodata into a second block, which it relocates.
    /// It then `munmap`s the code inside the file copy, which `wamr_unmap` ignores. (With
    /// `wasm_binary_freeable` WAMR 2.4.6 neither copies the data segments nor moves the code, and
    /// unloading frees pointers into the file.)
    #[cfg(feature = "wamr-aot")]
    pub fn aot_ram() -> Self {
        static AOT: &Aligned<[u8]> = &Aligned(*include_bytes!(concat!(env!("OUT_DIR"), "/wamr/mon_ram.aot")));
        let mut file = Vec::from(&AOT.0);
        let names = Self::load(file.as_mut_ptr(), file.len(), false);
        Wamr { names, _file: Some(file) }
    }

    fn load(bytes: *mut u8, len: usize, freeable: bool) -> Names {
        assert!(!TAKEN.swap(true, Ordering::AcqRel), "wamr: only one instance at a time");
        let names = names();
        // SAFETY: `bytes` is valid for `len`; the caller keeps it unless `freeable`.
        let ok = unsafe { wamr_rt_load(bytes, len as u32, freeable as i32, names.ptrs.as_ptr()) };
        assert!(ok != 0, "wamr: loading failed");
        names
    }

    /// Fresh instance (new linear memory); the loaded module is kept.
    pub fn reset(&mut self) {
        // SAFETY: the module is loaded.
        let ok = unsafe { wamr_rt_reset(self.names.ptrs.as_ptr()) };
        assert!(ok != 0, "wamr: re-instantiation failed");
    }

    /// Linear-memory size as the runtime sees it.
    pub fn memory_bytes(&self) -> u32 {
        // SAFETY: the module is instantiated.
        unsafe { wamr_rt_memory_bytes() }
    }

    fn call<const N: usize>(&mut self, func: i32, args: [u32; N]) -> u32 {
        let mut argv = args;
        // SAFETY: the export takes N i32 parameters and returns one i32 in argv[0].
        unsafe { wamr_rt_call(func, N as u32, argv.as_mut_ptr()) }
    }

    pub fn configure(&mut self, freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> u32 {
        self.call(0, [freeze_cc as u32, overheat_cc as u32, rate_cc as u32])
    }
    pub fn temp_reading(&mut self, value_cc: i32, time_s: u32) -> u32 {
        self.call(1, [value_cc as u32, time_s])
    }
    pub fn door_event(&mut self, open: bool, time_s: u32) -> u32 {
        self.call(2, [open as u32, time_s])
    }
    pub fn tick(&mut self, time_s: u32) -> u32 {
        self.call(3, [time_s])
    }
}

impl Drop for Wamr {
    fn drop(&mut self) {
        // SAFETY: loaded in `load`; the file buffer is dropped after this.
        unsafe { wamr_rt_unload() };
        TAKEN.store(false, Ordering::Release);
    }
}
