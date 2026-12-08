//! Build side of the `p3` engine: wohl's own async components, fused by meld with one memory per
//! component (`MODULE=p3 scripts/pipeline.sh` -> `build/p3/`).
//!
//! What synth leaves to the embedder for this module, and what this generates for it:
//! * **Async built-ins.** Every import of the fused module is a canonical built-in
//!   (`[context-get-0]$2`, `[task-return]12`, ...), called by its field name. `p3_glue.rs` defines
//!   one Rust function per import under exactly that name, forwarding to the runtime in
//!   `src/p3.rs` with the component instance and memory it belongs to (from meld's import map).
//! * **Funcref tables.** synth emits no table contents. Its `call_indirect` reads raw code pointers
//!   from `R11 + 0`, all tables back to back, followed by one type id per slot
//!   (`.synth.table_type_ids`). The pointers come from the `elem` segments: synth's code for a
//!   defined function (local symbol `func_N`, made global here as `p3_func_N`), or the Rust
//!   function of an import that is reached only through a table (`[task-return]11` etc.).
//! * **Memories 1..n.** synth emits them as 64 KiB PROGBITS sections; they are renamed into
//!   `.sdram.*`, which `memory.x` places in SDRAM without a load image. Memory 0 is the firmware's.
//! * Data segments per memory and the global initialisers, as for the scalar module.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use wasmparser::{DataKind, ElementItems, ElementKind, Operator, Parser, Payload, TypeRef, ValType};

/// `name` is the build directory (`build/<name>`), the prefix of the generated files, constants
/// (`P3_*`, `MULTI_*`) and renamed symbols; `mem_section` the output section prefix for memories
/// 1..n (`memory.x`).
pub fn generate(manifest: &Path, out: &Path, name: &str, mem_section: &str) {
    let n_ = name.to_uppercase();
    let dir = manifest.join(format!("../build/{name}"));
    let wasm_path = dir.join("monitors.wasm");
    let obj_path = dir.join("monitors.o");
    let map_path = dir.join("cm/imports.json");
    for p in [&wasm_path, &obj_path] {
        if !p.exists() {
            panic!("{} is missing: run MODULE={name} scripts/pipeline.sh first (or build without feature `{name}`)", p.display());
        }
        println!("cargo:rerun-if-changed={}", p.display());
    }
    let wasm = fs::read(&wasm_path).unwrap();
    let m = parse(&wasm);
    assert!(m.imports.is_empty() || map_path.exists(), "{} is missing", map_path.display());

    // import name -> (component, memory index) from meld's import map
    let mut by_name: HashMap<String, (u64, Option<u64>)> = HashMap::new();
    let map: serde_json::Value = match fs::read(&map_path) {
        Ok(b) => serde_json::from_slice(&b).unwrap(),
        Err(_) => serde_json::json!({ "imports": [] }),
    };
    for i in map["imports"].as_array().unwrap() {
        let name = i["name"].as_str().unwrap().to_string();
        by_name.insert(name, (i["component"].as_u64().unwrap(), i["memory"]["index"].as_u64()));
    }
    // meld numbers components 0, 2, 4, ...: make them dense instance indices.
    let mut comps: Vec<u64> = by_name.values().map(|v| v.0).collect();
    comps.sort();
    comps.dedup();

    // --- the object: memories into SDRAM, table functions global
    let elem_funcs: Vec<u32> = {
        let mut v: Vec<u32> =
            m.elems.iter().flat_map(|(_, _, f)| f.iter().copied()).filter(|&f| f >= m.imports.len() as u32).collect();
        v.sort();
        v.dedup();
        v
    };
    let objcopy = objcopy();
    let tmp = out.join(format!("{name}_renamed.o"));
    let mut cmd = Command::new(&objcopy);
    for k in 1..m.memories.len() {
        cmd.arg(format!("--rename-section=.synth.wasm_mem_{k}={mem_section}{name}_mem_{k}"));
    }
    for f in &elem_funcs {
        cmd.arg(format!("--redefine-sym=func_{f}={name}_func_{f}"));
    }
    // Several synth objects in one firmware: their exports and region symbols must not collide.
    for e in &m.exports {
        cmd.arg(format!("--redefine-sym={e}={name}:{e}"));
    }
    let mut synth_syms = vec!["__synth_mem_count".to_string()];
    for k in 0..m.memories.len() {
        synth_syms.push(format!("__synth_mem_size_{k}"));
        synth_syms.push(format!("__synth_mem_region_{k}"));
        if k > 0 {
            synth_syms.push(format!("__synth_mem_base_{k}"));
            synth_syms.push(format!("__synth_wasm_data_{k}"));
        }
    }
    for s in &synth_syms {
        cmd.arg(format!("--redefine-sym={s}={name}{s}"));
    }
    run(cmd.arg(&obj_path).arg(&tmp));
    let linked = out.join(format!("{name}.o"));
    let mut cmd = Command::new(&objcopy);
    for f in &elem_funcs {
        cmd.arg(format!("--globalize-symbol={name}_func_{f}"));
    }
    run(cmd.arg(&tmp).arg(&linked));
    println!("cargo:rustc-link-arg-bins={}", linked.display());

    let elf = fs::read(&obj_path).unwrap();
    let type_ids: Vec<u32> = elf32_section(&elf, ".synth.table_type_ids")
        .map(|b| b.chunks(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect())
        .unwrap_or_default();
    let aot_text = elf32_section(&elf, ".text").unwrap().len();

    // --- table image: (table index, offset, funcs) -> one flat word list
    let mut base = Vec::new();
    let mut words = 0usize;
    for size in &m.tables {
        base.push(words);
        words += *size as usize;
    }
    assert!(type_ids.is_empty() || type_ids.len() == words, "type-id sidecar does not match the tables");
    let mut slots: Vec<Option<u32>> = vec![None; words];
    for (table, offset, funcs) in &m.elems {
        for (i, f) in funcs.iter().enumerate() {
            slots[base[*table as usize] + *offset as usize + i] = Some(*f);
        }
    }

    // --- p3_layout.rs: plain data
    let mut src = String::new();
    writeln!(src, "/// Size of each linear memory in bytes; memory 0 is the firmware's, at R11.").unwrap();
    writeln!(src, "pub const {n_}_MEM_BYTES: [usize; {}] = {:?};", m.memories.len(), m.memories).unwrap();
    writeln!(src, "pub const {n_}_WASM_BYTES: usize = {};", wasm.len()).unwrap();
    writeln!(src, "pub const {n_}_AOT_TEXT_BYTES: usize = {aot_text};").unwrap();
    writeln!(src, "pub const {n_}_GLOBALS_INIT: [u32; {}] = {:?};", m.globals.len(), m.globals).unwrap();
    writeln!(src, "/// Code-pointer words of all funcref tables, then as many type-id words (may be 0).").unwrap();
    writeln!(src, "pub const {n_}_TABLE_WORDS: usize = {words};").unwrap();
    writeln!(src, "pub const {n_}_TYPE_IDS: [u32; {}] = {:?};", type_ids.len(), type_ids).unwrap();
    writeln!(src, "/// Component instances (context slots).").unwrap();
    writeln!(src, "pub const {n_}_INSTANCES: usize = {};", comps.len()).unwrap();
    writeln!(src, "/// Active data segments: (memory, offset, bytes).").unwrap();
    writeln!(src, "pub static {n_}_DATA: &[(usize, usize, &[u8])] = &[").unwrap();
    for (i, (mem, off, bytes)) in m.data.iter().enumerate() {
        let file = format!("{name}_data_{i}.bin");
        fs::write(out.join(&file), bytes).unwrap();
        writeln!(src, "    ({mem}, {off}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{file}\"))),").unwrap();
    }
    writeln!(src, "];").unwrap();
    writeln!(src, "/// Whether the module calls through its tables (else the table region isn't written).").unwrap();
    writeln!(src, "pub const {n_}_CALLS_INDIRECT: bool = {};", m.call_indirect).unwrap();
    fs::write(out.join(format!("{name}_layout.rs")), src).unwrap();

    // --- p3_glue.rs: symbols, built-in providers and the table image
    let mut g = String::new();
    g.push_str("unsafe extern \"C\" {\n");
    for f in &elem_funcs {
        writeln!(g, "    #[link_name = \"{name}_func_{f}\"]\n    fn func_{f}();").unwrap();
    }
    for k in 1..m.memories.len() {
        writeln!(g, "    #[link_name = \"{name}__synth_mem_base_{k}\"]\n    static mut __synth_mem_base_{k}: u8;").unwrap();
    }
    let mut exports = Vec::new();
    for e in &m.exports {
        // `[async-lift]iface#f` (P3) or `iface#f`; not `[callback]…` and other internals
        let rest = e.strip_prefix("[async-lift]").unwrap_or(e);
        if rest.starts_with('[') {
            continue;
        }
        if let Some((iface, func)) = rest.split_once('#') {
            let short = iface.split('/').nth(1).unwrap().split('@').next().unwrap();
            let ident = format!("{}_{}", short, func).replace('-', "_");
            writeln!(g, "    #[link_name = \"{name}:{e}\"]\n    fn {ident}();").unwrap();
            exports.push(ident);
        }
    }
    g.push_str("}\n\n");
    writeln!(g, "/// Base address of memory k >= 1 (synth's region symbols, placed in SDRAM).").unwrap();
    writeln!(g, "fn mem_base_k(k: usize) -> *mut u8 {{\n    match k {{").unwrap();
    for k in 1..m.memories.len() {
        writeln!(g, "        {k} => &raw mut __synth_mem_base_{k},").unwrap();
    }
    writeln!(g, "        _ => unreachable!(),\n    }}\n}}\n").unwrap();

    for (i, (name, params, results)) in m.imports.iter().enumerate() {
        let (comp, mem) = by_name.get(name).unwrap_or_else(|| panic!("{name} is not in the import map"));
        let inst = comps.iter().position(|c| c == comp).unwrap();
        let field = name.split('$').next().unwrap();
        // Parameters a built-in doesn't use (only the trapping ones) are named `_`.
        let used = field.starts_with("[task-return]") || field == "[context-set-0]";
        let ps: Vec<String> = params
            .iter()
            .enumerate()
            .map(|(j, t)| if used { format!("a{j}: {}", rust_ty(*t)) } else { format!("_: {}", rust_ty(*t)) })
            .collect();
        let ret = match results.as_slice() {
            [] => String::new(),
            [t] => format!(" -> {}", rust_ty(*t)),
            r => panic!("{name}: multi-value result {r:?}"),
        };
        let body = match field {
            "[context-get-0]" => format!("context_get({inst})"),
            "[context-set-0]" => format!("context_set({inst}, a0)"),
            f if f.starts_with("[task-return]") => {
                let words: Vec<String> = params
                    .iter()
                    .enumerate()
                    .flat_map(|(j, t)| match t {
                        ValType::I32 => vec![format!("a{j}")],
                        ValType::I64 => vec![format!("a{j} as u32"), format!("(a{j} >> 32) as u32")],
                        t => panic!("{name}: {t:?} parameter"),
                    })
                    .collect();
                format!("task_return({mem:?}, &[{}])", words.join(", "))
            }
            _ => format!("unsupported({name:?})"),
        };
        writeln!(g, "#[unsafe(export_name = {name:?})]").unwrap();
        writeln!(g, "extern \"C\" fn import_{i}({}){ret} {{\n    {body}\n}}", ps.join(", ")).unwrap();
    }

    writeln!(g, "\n/// The code-pointer words of all funcref tables (0 = null slot).").unwrap();
    writeln!(g, "fn table_image() -> [u32; {words}] {{\n    [").unwrap();
    for s in &slots {
        match s {
            None => writeln!(g, "        0,").unwrap(),
            Some(f) if (*f as usize) < m.imports.len() => {
                writeln!(g, "        import_{f} as *const () as u32,").unwrap();
            }
            Some(f) => writeln!(g, "        func_{f} as *const () as u32,").unwrap(),
        }
    }
    writeln!(g, "    ]\n}}").unwrap();
    fs::write(out.join(format!("{name}_glue.rs")), g).unwrap();
}

struct Module {
    /// name, params, results (all imports are functions)
    imports: Vec<(String, Vec<ValType>, Vec<ValType>)>,
    memories: Vec<usize>,
    tables: Vec<u64>,
    /// (table, offset, function indices)
    elems: Vec<(u32, u32, Vec<u32>)>,
    globals: Vec<u32>,
    data: Vec<(u32, u32, Vec<u8>)>,
    exports: Vec<String>,
    call_indirect: bool,
}

fn parse(wasm: &[u8]) -> Module {
    let mut types = Vec::new();
    let mut m = Module {
        imports: vec![],
        memories: vec![],
        tables: vec![],
        elems: vec![],
        globals: vec![],
        data: vec![],
        exports: vec![],
        call_indirect: false,
    };
    let const_i32 = |e: &wasmparser::ConstExpr| match e.get_operators_reader().read().unwrap() {
        Operator::I32Const { value } => value as u32,
        op => panic!("unsupported constant expression {op:?}"),
    };
    for payload in Parser::new(0).parse_all(wasm) {
        match payload.unwrap() {
            Payload::TypeSection(r) => {
                for ty in r.into_iter_err_on_gc_types() {
                    types.push(ty.unwrap());
                }
            }
            Payload::ImportSection(r) => {
                for imp in r.into_imports() {
                    let imp = imp.unwrap();
                    let TypeRef::Func(t) = imp.ty else { panic!("non-function import {}", imp.name) };
                    let ft = &types[t as usize];
                    m.imports.push((imp.name.to_string(), ft.params().to_vec(), ft.results().to_vec()));
                }
            }
            Payload::StartSection { .. } => panic!("build/p3/monitors.wasm has a start function"),
            Payload::MemorySection(r) => {
                for mem in r {
                    let mem = mem.unwrap();
                    let page = 1u64 << mem.page_size_log2.unwrap_or(16);
                    m.memories.push((mem.initial * page) as usize);
                }
            }
            Payload::TableSection(r) => {
                for t in r {
                    let t = t.unwrap();
                    assert_eq!(Some(t.ty.initial), t.ty.maximum, "growable table");
                    m.tables.push(t.ty.initial);
                }
            }
            Payload::ElementSection(r) => {
                for e in r {
                    let e = e.unwrap();
                    let ElementKind::Active { table_index, offset_expr } = e.kind else {
                        panic!("passive or declared element segment")
                    };
                    let ElementItems::Functions(fs) = e.items else { panic!("element expressions") };
                    let funcs = fs.into_iter().map(|f| f.unwrap()).collect();
                    m.elems.push((table_index.unwrap_or(0), const_i32(&offset_expr), funcs));
                }
            }
            Payload::GlobalSection(r) => {
                for g in r {
                    let g = g.unwrap();
                    match (g.ty.content_type, g.init_expr.get_operators_reader().read().unwrap()) {
                        (ValType::I32, Operator::I32Const { value }) => m.globals.push(value as u32),
                        (ValType::I64, Operator::I64Const { value }) => {
                            m.globals.push(value as u32);
                            m.globals.push((value as u64 >> 32) as u32);
                        }
                        (t, op) => panic!("unsupported global initialiser {t:?} = {op:?}"),
                    }
                }
            }
            Payload::DataSection(r) => {
                for d in r {
                    let d = d.unwrap();
                    let DataKind::Active { memory_index, offset_expr } = d.kind else { panic!("passive data segment") };
                    m.data.push((memory_index, const_i32(&offset_expr), d.data.to_vec()));
                }
            }
            Payload::ExportSection(r) => {
                for e in r {
                    let e = e.unwrap();
                    if e.kind == wasmparser::ExternalKind::Func {
                        m.exports.push(e.name.to_string());
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                for op in body.get_operators_reader().unwrap() {
                    if matches!(op.unwrap(), Operator::CallIndirect { .. }) {
                        m.call_indirect = true;
                    }
                }
            }
            _ => {}
        }
    }
    m
}

fn rust_ty(t: ValType) -> &'static str {
    match t {
        ValType::I32 => "u32",
        ValType::I64 => "u64",
        t => panic!("unsupported value type {t:?}"),
    }
}

/// llvm-objcopy of the toolchain (llvm-tools), or one on PATH.
fn objcopy() -> PathBuf {
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let sysroot = Command::new(rustc).args(["--print", "sysroot"]).output().unwrap();
    let host = env::var("HOST").unwrap();
    let p = PathBuf::from(String::from_utf8(sysroot.stdout).unwrap().trim())
        .join(format!("lib/rustlib/{host}/bin/rust-objcopy"));
    if p.exists() { p } else { PathBuf::from("llvm-objcopy") }
}

fn run(cmd: &mut Command) {
    let st = cmd.status().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    assert!(st.success(), "{cmd:?} failed");
}

/// Contents of the named section of a little-endian ELF32 object.
fn elf32_section<'a>(elf: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let u16_at = |o: usize| u16::from_le_bytes([elf[o], elf[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(elf[o..o + 4].try_into().unwrap()) as usize;
    assert_eq!(&elf[..5], b"\x7fELF\x01", "not ELF32");
    let (shoff, shentsize, shnum, shstrndx) = (u32_at(0x20), u16_at(0x2e), u16_at(0x30), u16_at(0x32));
    let sh = |i: usize| shoff + i * shentsize;
    let strtab = u32_at(sh(shstrndx) + 16);
    (0..shnum)
        .find(|&i| {
            let n = strtab + u32_at(sh(i));
            elf[n..].starts_with(name.as_bytes()) && elf[n + name.len()] == 0
        })
        .map(|i| &elf[u32_at(sh(i) + 16)..][..u32_at(sh(i) + 20)])
}
