//! Features `wamr-interp` / `wamr-aot`: WAMR (wasm-micro-runtime) compiled by clang, running the
//! same fused module, interpreted or AoT-compiled by wamrc. Sources and wamrc are pinned by
//! scripts/setup.sh.
//!
//! Knobs (environment): `WAMR_OPT` (runtime, default -Os), `WAMR_INTERP=classic`,
//! `WAMRC_OPT_LEVEL` / `WAMRC_SIZE_LEVEL` (default 3 / 3, wamrc's own defaults).
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

fn run(cmd: &mut Command) {
    let status = cmd.status().unwrap_or_else(|e| panic!("cannot run {cmd:?}: {e}"));
    assert!(status.success(), "{cmd:?} failed");
}

fn var(name: &str, default: &str) -> String {
    println!("cargo:rerun-if-env-changed={name}");
    env::var(name).unwrap_or_else(|_| default.into())
}

/// WAMR has no custom page sizes, but it shrinks a one-page memory that never grows down to
/// `__heap_base` itself. So: declare one ordinary page and export the module's `__heap_base`
/// global (also as `__data_end`; meld drops both exports). The runtime then allocates and
/// bounds-checks exactly `linmem_bytes`.
fn rewrite(wasm_path: &Path, linmem_bytes: usize, dir: &Path) -> PathBuf {
    let wat = Command::new("wasm-tools").arg("print").arg(wasm_path).output().expect("wasm-tools print");
    assert!(wat.status.success(), "wasm-tools print failed");
    let wat = String::from_utf8(wat.stdout).unwrap();
    let heap_base = format!("i32 i32.const {linmem_bytes})");
    let global = wat
        .lines()
        .filter(|l| l.trim_start().starts_with("(global "))
        .position(|l| l.trim_end().ends_with(&heap_base) && !l.contains("(mut "))
        .expect("no immutable global holding the memory size (__heap_base)");
    let mut rewritten = 0;
    let mut out = Vec::new();
    for l in wat.lines() {
        if l.trim_start().starts_with("(memory ") && l.contains("(pagesize") {
            rewritten += 1;
            out.push("  (memory (;0;) 1 1)".to_string());
            out.push(format!("  (export \"__data_end\" (global {global}))"));
            out.push(format!("  (export \"__heap_base\" (global {global}))"));
        } else {
            out.push(l.to_string());
        }
    }
    assert_eq!(rewritten, 1, "expected exactly one custom-page-size memory declaration");
    let wat_path = dir.join("mon.wat");
    let wasm = dir.join("mon.wasm");
    fs::write(&wat_path, out.join("\n")).unwrap();
    run(Command::new("wasm-tools").arg("parse").arg(&wat_path).arg("-o").arg(&wasm));
    wasm
}

pub fn generate(manifest: &Path, out: &Path, wasm_path: &Path, linmem_bytes: usize) {
    let interp = env::var_os("CARGO_FEATURE_WAMR_INTERP").is_some();
    let aot = env::var_os("CARGO_FEATURE_WAMR_AOT").is_some();
    let dir = out.join("wamr");
    fs::create_dir_all(&dir).unwrap();
    let glue = manifest.join("wamr");
    println!("cargo:rerun-if-changed={}", glue.display());
    let root = manifest.join("../third_party/wamr/core");
    assert!(root.is_dir(), "{} is missing: run scripts/setup.sh", root.display());

    let wasm = rewrite(wasm_path, linmem_bytes, &dir);
    if aot {
        // Two AoT files: XIP, whose code runs in place from flash like everything else here, and
        // wamrc's normal output, whose code the loader copies to SRAM and patches there.
        let wamrc = manifest.join("../tools/bin/wamrc");
        let opt = var("WAMRC_OPT_LEVEL", "3");
        let size = var("WAMRC_SIZE_LEVEL", "3");
        for (name, xip) in [("mon_xip.aot", true), ("mon_ram.aot", false)] {
            let mut cmd = Command::new(&wamrc);
            cmd.args(["--target=thumbv7em", "--target-abi=eabihf", "--cpu=cortex-m4"])
                .arg(format!("--opt-level={opt}"))
                .arg(format!("--size-level={size}"))
                // Software checks on every access (the 32-bit default, spelled out).
                .args(["--bounds-checks=1", "--stack-bounds-checks=1", "--disable-simd"]);
            if xip {
                // The code must need no patching in flash. wamrc's default set of runtime-provided
                // intrinsics for Cortex-M4 leaves two calls to __aeabi_uldivmod in the text; adding
                // i64.common to that set removes them (cf. WAMR's doc/xip.md).
                cmd.args(["--xip", "--enable-builtin-intrinsics=i32.const,i32.common,f64.common,i64.common"]);
            }
            run(cmd.arg("-o").arg(dir.join(name)).arg(&wasm));
        }
        println!("cargo:rustc-env=WAMRC_SETTINGS=wamrc opt {opt}, size {size}");
    }

    let opt = var("WAMR_OPT", "-Os");
    let classic = var("WAMR_INTERP", "fast") == "classic";
    println!(
        "cargo:rustc-env=WAMR_SETTINGS={} interpreter, runtime {opt}",
        if classic { "classic" } else { "fast" }
    );

    let mut sources: Vec<PathBuf> = [
        "shared/utils/bh_assert.c",
        "shared/utils/bh_bitmap.c",
        "shared/utils/bh_common.c",
        "shared/utils/bh_hashmap.c",
        "shared/utils/bh_leb128.c",
        "shared/utils/bh_list.c",
        "shared/utils/bh_log.c",
        "shared/utils/bh_queue.c",
        "shared/utils/bh_vector.c",
        "shared/utils/runtime_timer.c",
        "shared/mem-alloc/mem_alloc.c",
        "shared/mem-alloc/ems/ems_alloc.c",
        "shared/mem-alloc/ems/ems_hmu.c",
        "shared/mem-alloc/ems/ems_kfc.c",
        "iwasm/common/wasm_exec_env.c",
        "iwasm/common/wasm_loader_common.c",
        "iwasm/common/wasm_memory.c",
        "iwasm/common/wasm_native.c",
        "iwasm/common/wasm_runtime_common.c",
        "iwasm/common/arch/invokeNative_thumb_vfp.s",
    ]
    .iter()
    .map(|s| root.join(s))
    .collect();
    if interp {
        sources.push(root.join("iwasm/interpreter/wasm_loader.c"));
        sources.push(root.join("iwasm/interpreter/wasm_runtime.c"));
        sources.push(root.join(if classic {
            "iwasm/interpreter/wasm_interp_classic.c"
        } else {
            "iwasm/interpreter/wasm_interp_fast.c"
        }));
    }
    if aot {
        for s in ["aot_intrinsic.c", "aot_loader.c", "aot_runtime.c", "arch/aot_reloc_thumb.c"] {
            sources.push(root.join("iwasm/aot").join(s));
        }
    }
    sources.push(glue.join("platform.c"));
    sources.push(glue.join("glue.c"));

    let resource = Command::new("clang").arg("-print-resource-dir").output().expect("clang -print-resource-dir");
    let resource = PathBuf::from(String::from_utf8(resource.stdout).unwrap().trim()).join("include");

    for source in sources {
        let obj = dir.join(source.file_name().unwrap()).with_extension("o");
        let mut cmd = Command::new("clang");
        cmd.args(["--target=thumbv7em-none-eabihf", "-mcpu=cortex-m4", "-mfpu=fpv4-sp-d16", "-mfloat-abi=hard"]);
        if source.extension().is_some_and(|e| e == "c") {
            cmd.args([opt.as_str(), "-ffreestanding", "-std=gnu99", "-fno-pic", "-ffunction-sections", "-fdata-sections"])
                .arg("-nostdinc")
                .arg("-isystem")
                .arg(glue.join("include"))
                .arg("-isystem")
                .arg(&resource)
                .arg("-I")
                .arg(&glue);
            for inc in [
                "iwasm/include",
                "iwasm/common",
                "iwasm/interpreter",
                "iwasm/aot",
                "shared/utils",
                "shared/platform/include",
                "shared/mem-alloc",
            ] {
                cmd.arg("-I").arg(root.join(inc));
            }
            // What WAMR's CMake would define for a minimal build: no libc/WASI, no SIMD, no bulk
            // memory, no threads. Reference types stay on: the module has four tables.
            cmd.args([
                "-DBUILD_TARGET_THUMB_VFP",
                "-DBUILD_TARGET=\"THUMBV7EM\"",
                "-DBH_MALLOC=wasm_runtime_malloc",
                "-DBH_FREE=wasm_runtime_free",
                "-DWASM_DISABLE_HW_BOUND_CHECK=1",
                "-DWASM_DISABLE_STACK_HW_BOUND_CHECK=1",
                "-DWASM_ENABLE_REF_TYPES=1",
                "-DWASM_ENABLE_BULK_MEMORY=0",
                "-DWASM_ENABLE_SIMD=0",
                "-w",
                // aot_reloc_thumb.c adds a void* to an int32.
                "-Wno-int-conversion",
            ]);
            cmd.arg(format!("-DWASM_ENABLE_INTERP={}", interp as u8));
            cmd.arg(format!("-DWASM_ENABLE_FAST_INTERP={}", (interp && !classic) as u8));
            cmd.arg(format!("-DWASM_ENABLE_AOT={}", aot as u8));
        }
        run(cmd.arg("-c").arg(&source).arg("-o").arg(&obj));
        println!("cargo:rustc-link-arg-bins={}", obj.display());
    }
}
