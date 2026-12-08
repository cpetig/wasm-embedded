//! Links the synth object into the firmware and turns the wasm module's static state
//! (memory size, active data segments, global initialisers) into Rust constants, because on
//! synth's `--relocatable` path that initialisation is the embedder's job
//! (`--embedder-data-init`, `--embedder-global-init`).
use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs};

use wasmparser::{DataKind, Operator, Parser, Payload, ValType};

mod build_p3;
mod build_w2c;
mod build_wamr;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let build_dir = manifest.join("../build");
    let wasm_path = build_dir.join("monitors.wasm");
    let obj_path = build_dir.join("monitors.o");

    for p in [&wasm_path, &obj_path] {
        if !p.exists() {
            panic!("{} is missing: run scripts/pipeline.sh first", p.display());
        }
        println!("cargo:rerun-if-changed={}", p.display());
    }

    // memory.x next to the linker scripts; cortex-m-rt's link.x includes it.
    fs::copy(manifest.join("memory.x"), out.join("memory.x")).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");
    println!("cargo:rustc-link-arg-bins=--nmagic");
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rustc-link-arg-bins=-Tdefmt.x");
    // The AoT-compiled wasm module: a plain ET_REL Thumb-2 object.
    println!("cargo:rustc-link-arg-bins={}", obj_path.canonicalize().unwrap().display());

    if env::var_os("CARGO_FEATURE_P3").is_some() {
        build_p3::generate(&manifest, &out, "p3", ".sdram.");
    }
    if env::var_os("CARGO_FEATURE_MULTI").is_some() {
        build_p3::generate(&manifest, &out, "multi", ".multi_mem.");
    }
    println!("cargo:rerun-if-changed=build_p3.rs");

    let wasm = fs::read(&wasm_path).unwrap();
    let mut pages = None;
    let mut page_size: u64 = 65536;
    let mut globals: Vec<u32> = Vec::new();
    let mut data = Vec::new();
    let mut bulk_memory_ops = 0usize;
    let mut exports: Vec<String> = Vec::new();

    for payload in Parser::new(0).parse_all(&wasm) {
        match payload.unwrap() {
            Payload::ImportSection(r) => {
                if r.count() != 0 {
                    // Imported functions would become extern symbols; imported memory/globals
                    // would need a different layout. Neither is used by this demo yet.
                    panic!("monitors.wasm has imports; build.rs does not handle them yet");
                }
            }
            Payload::StartSection { .. } => {
                // wasmi would run it at instantiation, the AoT path would silently skip it.
                panic!("monitors.wasm has a start function; build.rs does not run it");
            }
            Payload::MemorySection(r) => {
                for m in r {
                    let m = m.unwrap();
                    assert!(pages.is_none(), "multi-memory module: not supported here");
                    if let Some(log2) = m.page_size_log2 {
                        page_size = 1 << log2;
                    }
                    pages = Some(m.initial);
                }
            }
            Payload::GlobalSection(r) => {
                for g in r {
                    let g = g.unwrap();
                    let op = g.init_expr.get_operators_reader().read().unwrap();
                    match (g.ty.content_type, op) {
                        (ValType::I32, Operator::I32Const { value }) => globals.push(value as u32),
                        (ValType::I64, Operator::I64Const { value }) => {
                            globals.push(value as u32);
                            globals.push((value as u64 >> 32) as u32);
                        }
                        (t, op) => panic!("unsupported global initialiser {t:?} = {op:?}"),
                    }
                }
            }
            Payload::DataSection(r) => {
                for d in r {
                    let d = d.unwrap();
                    match d.kind {
                        DataKind::Active { memory_index: 0, offset_expr } => {
                            let off = match offset_expr.get_operators_reader().read().unwrap() {
                                Operator::I32Const { value } => value as u32,
                                op => panic!("unsupported data offset {op:?}"),
                            };
                            data.push((off, d.data.to_vec()));
                        }
                        _ => panic!("passive or non-memory-0 data segment: not supported here"),
                    }
                }
            }
            Payload::ExportSection(r) => {
                for e in r {
                    let e = e.unwrap();
                    if e.kind == wasmparser::ExternalKind::Func {
                        exports.push(e.name.to_string());
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                for op in body.get_operators_reader().unwrap() {
                    if matches!(op.unwrap(), Operator::MemoryCopy { .. } | Operator::MemoryFill { .. }) {
                        bulk_memory_ops += 1;
                    }
                }
            }
            _ => {}
        }
    }

    let linmem_bytes = pages.expect("module declares no memory") * page_size;
    if env::var_os("CARGO_FEATURE_WASM2C").is_some() {
        build_w2c::generate(&manifest, &out, &wasm_path, linmem_bytes as usize);
    }
    println!("cargo:rerun-if-changed=build_w2c.rs");
    if env::var_os("CARGO_FEATURE_WAMR_INTERP").is_some() || env::var_os("CARGO_FEATURE_WAMR_AOT").is_some() {
        build_wamr::generate(&manifest, &out, &wasm_path, linmem_bytes as usize);
    }
    println!("cargo:rerun-if-changed=build_wamr.rs");
    let aot_text = elf32_section_size(&fs::read(&obj_path).unwrap(), ".text");
    let mut src = String::new();
    writeln!(src, "/// Linear-memory size in bytes (R10).").unwrap();
    writeln!(src, "pub const LINMEM_BYTES: usize = {linmem_bytes};").unwrap();
    writeln!(src, "/// Size of monitors.wasm and of synth's Thumb-2 .text for it (bytes).").unwrap();
    writeln!(src, "pub const WASM_BYTES: usize = {};", wasm.len()).unwrap();
    writeln!(src, "pub const AOT_TEXT_BYTES: usize = {aot_text};").unwrap();
    writeln!(src, "/// Number of memory.copy/memory.fill instructions in the module (0 for an MVP build).").unwrap();
    writeln!(src, "pub const BULK_MEMORY_OPS: usize = {bulk_memory_ops};").unwrap();
    writeln!(src, "/// Initial values of the globals table (R9), one word per 32-bit slot.").unwrap();
    writeln!(src, "pub const GLOBALS_INIT: [u32; {}] = {:?};", globals.len(), globals).unwrap();
    writeln!(src, "/// Active data segments of memory 0: (offset, bytes).").unwrap();
    writeln!(src, "pub static DATA_SEGMENTS: &[(usize, &[u8])] = &[").unwrap();
    for (i, (off, bytes)) in data.iter().enumerate() {
        let name = format!("data_segment_{i}.bin");
        fs::write(out.join(&name), bytes).unwrap();
        writeln!(src, "    ({off}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{name}\"))),").unwrap();
    }
    writeln!(src, "];").unwrap();

    // The module is either the single core module (`mon_*` exports, plus `mon_init`) or the
    // meld-fused components (`wasm-embedded:monitors/monitors@0.1.0#*` world exports). Match the
    // four entry points by their last name segment and declare them under their real symbols.
    let find = |short: &str| {
        let hits: Vec<_> = exports
            .iter()
            .filter(|e| e.rsplit(['#', '_']).next() == Some(short))
            .collect();
        assert!(hits.len() <= 1, "ambiguous export for {short}: {hits:?}");
        hits.first().map(|s| s.to_string())
    };
    let init = find("init");
    let entries: Vec<String> = ["configure", "temp", "door", "tick"]
        .iter()
        .map(|s| find(s).unwrap_or_else(|| panic!("module exports no `{s}` entry point: {exports:?}")))
        .collect();
    writeln!(src, "/// Export names of the entry points: configure, temp, door, tick.").unwrap();
    writeln!(src, "pub const EXPORT_NAMES: [&str; 4] = {entries:?};").unwrap();
    writeln!(src, "/// Export that initialises module state, if the module has one.").unwrap();
    writeln!(src, "pub const INIT_EXPORT: Option<&str> = {init:?};").unwrap();
    fs::write(out.join("wasm_layout.rs"), src).unwrap();

    // Symbols of the synth object, declared argument-less: only their addresses are used, the
    // real signatures are applied by `synth_call`.
    let mut ext = String::from("unsafe extern \"C\" {\n");
    for (rust, sym) in ["wasm_configure", "wasm_temp", "wasm_door", "wasm_tick"].iter().zip(&entries) {
        writeln!(ext, "    #[link_name = {sym:?}]\n    fn {rust}();").unwrap();
    }
    if let Some(sym) = &init {
        writeln!(ext, "    #[link_name = {sym:?}]\n    fn wasm_init();").unwrap();
    }
    ext.push_str("}\n");
    let init_fn = if init.is_some() { "Some(wasm_init)" } else { "None" };
    writeln!(ext, "const WASM_INIT: Option<Export> = {init_fn};").unwrap();
    fs::write(out.join("wasm_exports.rs"), ext).unwrap();
}

/// Size of the named section in a little-endian ELF32 object.
fn elf32_section_size(elf: &[u8], name: &str) -> usize {
    let u16_at = |o: usize| u16::from_le_bytes([elf[o], elf[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(elf[o..o + 4].try_into().unwrap()) as usize;
    assert_eq!(&elf[..5], b"\x7fELF\x01", "monitors.o is not ELF32");
    let (shoff, shentsize, shnum, shstrndx) = (u32_at(0x20), u16_at(0x2e), u16_at(0x30), u16_at(0x32));
    let sh = |i: usize| shoff + i * shentsize;
    let strtab = u32_at(sh(shstrndx) + 16);
    (0..shnum)
        .find(|&i| {
            let n = strtab + u32_at(sh(i));
            elf[n..].starts_with(name.as_bytes()) && elf[n + name.len()] == 0
        })
        .map(|i| u32_at(sh(i) + 20))
        .unwrap_or_else(|| panic!("no {name} section in monitors.o"))
}
