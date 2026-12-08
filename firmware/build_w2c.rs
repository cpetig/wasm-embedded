//! Feature `wasm2c`: the same fused module, translated to C by wabt's wasm2c and compiled by
//! clang for Cortex-M4F, as the comparison point for synth's AoT output.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

fn run(cmd: &mut Command) {
    let status = cmd.status().unwrap_or_else(|e| panic!("cannot run {cmd:?}: {e}"));
    assert!(status.success(), "{cmd:?} failed");
}

/// `linmem_bytes` is the module's declared memory size in bytes (pages * page size).
pub fn generate(manifest: &Path, out: &Path, wasm_path: &Path, linmem_bytes: usize) {
    let dir = out.join("w2c");
    fs::create_dir_all(&dir).unwrap();
    let w2c_src = manifest.join("wasm2c");
    println!("cargo:rerun-if-changed={}", w2c_src.display());
    println!("cargo:rerun-if-env-changed=W2C_OPT");

    // wabt 1.0.36 has no custom-page-sizes: declare one ordinary page instead. The firmware gives
    // the memory its real byte size at instantiation (see wasm2c/rt.c), which is all the
    // generated bounds checks look at.
    let wat = Command::new("wasm-tools").arg("print").arg(wasm_path).output().expect("wasm-tools print");
    assert!(wat.status.success(), "wasm-tools print failed");
    let wat = String::from_utf8(wat.stdout).unwrap();
    let mut rewritten = 0;
    let wat: String = wat
        .lines()
        .map(|l| {
            if l.trim_start().starts_with("(memory ") && l.contains("(pagesize") {
                rewritten += 1;
                "  (memory (;0;) 1 1)".to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(rewritten, 1, "expected exactly one custom-page-size memory declaration");
    fs::write(dir.join("mon1.wat"), wat).unwrap();
    run(Command::new("wasm-tools").args(["parse"]).arg(dir.join("mon1.wat")).arg("-o").arg(dir.join("mon1.wasm")));
    run(Command::new("wasm2c")
        .arg(dir.join("mon1.wasm"))
        .arg("-o")
        .arg(dir.join("mon.c"))
        .arg("--module-name=mon"));

    // The exports have mangled names; find them by their last segment, like the synth path.
    let header = fs::read_to_string(dir.join("mon.h")).unwrap();
    let export = |short: &str| {
        let pat = format!("0x23{short}(");
        let hits: Vec<_> = header
            .lines()
            .filter(|l| l.starts_with("u32 w2c_mon_") && l.contains(&pat))
            .map(|l| l["u32 ".len()..l.find('(').unwrap()].to_string())
            .collect();
        assert_eq!(hits.len(), 1, "export {short} in wasm2c header: {hits:?}");
        hits[0].clone()
    };

    // -Os: measured slightly faster than -O2 on this module (29989 vs 30541 cycles/call) and 10% smaller.
    let opt = env::var("W2C_OPT").unwrap_or_else(|_| "-O2".into());
    let obj = out.join("w2c_mon.o");
    run(Command::new("clang")
        .args(["--target=thumbv7em-none-eabihf", "-mcpu=cortex-m4", "-mfpu=fpv4-sp-d16", "-mfloat-abi=hard"])
        .args([opt.as_str(), "-ffreestanding", "-std=gnu99", "-fno-pic", "-ffunction-sections", "-fdata-sections"])
        .arg("-nostdinc")
        .arg("-isystem")
        .arg(w2c_src.join("include"))
        // clang's own freestanding headers (stdint.h, stddef.h, ...).
        .arg("-isystem")
        .arg(clang_resource_include())
        .arg("-I")
        .arg(&w2c_src)
        .arg("-I")
        .arg(&dir)
        // The safe configuration: explicit bounds checks against mem->size, no mmap/guard pages,
        // no signal handler (cf. synth's `--safety-bounds software`).
        .args(["-DWASM_RT_USE_MMAP=0", "-DWASM_RT_MEMCHECK_BOUNDS_CHECK=1", "-DWASM_RT_INSTALL_SIGNAL_HANDLER=0"])
        .arg(format!("-DW2C_MEM_BYTES={linmem_bytes}"))
        .arg(format!("-DW2C_EXPORT_CONFIGURE={}", export("configure")))
        .arg(format!("-DW2C_EXPORT_TEMP={}", export("temp")))
        .arg(format!("-DW2C_EXPORT_DOOR={}", export("door")))
        .arg(format!("-DW2C_EXPORT_TICK={}", export("tick")))
        .args(["-Wno-unused-function", "-Wno-unused-variable", "-c"])
        .arg(w2c_src.join("rt.c"))
        .arg("-o")
        .arg(&obj));
    println!("cargo:rustc-link-arg-bins={}", obj.display());
    println!("cargo:rustc-env=W2C_OPT_LEVEL={opt}");
}

fn clang_resource_include() -> PathBuf {
    let dir = Command::new("clang").arg("-print-resource-dir").output().expect("clang -print-resource-dir");
    PathBuf::from(String::from_utf8(dir.stdout).unwrap().trim()).join("include")
}
