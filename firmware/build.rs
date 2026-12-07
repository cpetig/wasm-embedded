//! Links the synth object into the firmware and turns the wasm module's static state
//! (memory size, active data segments, global initialisers) into Rust constants, because on
//! synth's `--relocatable` path that initialisation is the embedder's job
//! (`--embedder-data-init`, `--embedder-global-init`).
use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs};

use wasmparser::{DataKind, Operator, Parser, Payload, ValType};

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

    let wasm = fs::read(&wasm_path).unwrap();
    let mut pages = None;
    let mut page_size: u64 = 65536;
    let mut globals: Vec<u32> = Vec::new();
    let mut data = Vec::new();
    let mut bulk_memory_ops = 0usize;

    for payload in Parser::new(0).parse_all(&wasm) {
        match payload.unwrap() {
            Payload::ImportSection(r) => {
                if r.count() != 0 {
                    // Imported functions would become extern symbols; imported memory/globals
                    // would need a different layout. Neither is used by this demo yet.
                    panic!("monitors.wasm has imports; build.rs does not handle them yet");
                }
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
    fs::write(out.join("wasm_layout.rs"), src).unwrap();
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
