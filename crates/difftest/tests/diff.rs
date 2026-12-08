//! Differential test: native `monitors_core::Monitors` vs the composed component
//! (Wasmtime) vs the meld-fused core module (wasmi), on one pseudo-random op stream.

use std::path::PathBuf;

const N_OPS: usize = 30_000;
const IFACE: &str = "wasm-embedded:monitors/monitors@0.1.0";

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Temp(i32, u32),
    Door(bool, u32),
    Tick(u32),
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn gen_ops() -> Vec<Op> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut t: u32 = 78_600; // 21:50:00
    let mut temp: i32 = 2900;
    let mut door_open = false;
    let mut ops = Vec::with_capacity(N_OPS);
    for _ in 0..N_OPS {
        t += 1 + rng.below(5) as u32;
        let op = match rng.below(10) {
            0..=4 => {
                match rng.below(40) {
                    0 => temp = 3200 + rng.below(300) as i32, // overheat
                    1 => temp = 300 + rng.below(250) as i32,  // freeze
                    2 => temp += 200 + rng.below(300) as i32, // rapid rise
                    3 => temp -= 200 + rng.below(300) as i32, // rapid fall
                    4 => temp = 2900,
                    _ => temp += rng.below(41) as i32 - 20,
                }
                Op::Temp(temp, t)
            }
            5..=6 => {
                // Mostly toggle, sometimes repeat the same state.
                if rng.below(8) != 0 {
                    door_open = !door_open;
                }
                Op::Door(door_open, t)
            }
            _ => Op::Tick(t),
        };
        ops.push(op);
    }
    // Door-open spells must outlast the timeout; slow the closes by letting ticks run.
    ops
}

#[test]
fn native_wasmtime_wasmi_agree() {
    let r = root();
    // DIFFTEST_COMPONENT / DIFFTEST_FUSED override the inputs, e.g. to check other compositions.
    let path = |var: &str, default: &str| std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| r.join(default));
    let component = path("DIFFTEST_COMPONENT", "build/cm/composed.wasm");
    let fused = path("DIFFTEST_FUSED", "build/monitors.wasm");
    if !component.exists() || !fused.exists() {
        eprintln!(
            "SKIP: {} or {} missing; run scripts/pipeline.sh first",
            component.display(),
            fused.display()
        );
        return;
    }
    let started = std::time::Instant::now();

    // --- Wasmtime (component) ---
    let engine = wasmtime::Engine::default();
    let comp = wasmtime::component::Component::from_file(&engine, &component).unwrap();
    let mut store = wasmtime::Store::new(&engine, ());
    let linker = wasmtime::component::Linker::<()>::new(&engine);
    let inst = linker.instantiate(&mut store, &comp).unwrap();
    let iface = inst.get_export_index(&mut store, None, IFACE).expect("interface export");
    let fidx = |s: &mut wasmtime::Store<()>, n: &str| {
        inst.get_export_index(&mut *s, Some(&iface), n).unwrap_or_else(|| panic!("export {n}"))
    };
    let (ic, it, id, ik) = (
        fidx(&mut store, "configure"),
        fidx(&mut store, "temp"),
        fidx(&mut store, "door"),
        fidx(&mut store, "tick"),
    );
    let wt_conf = inst.get_typed_func::<(i32, i32, i32), (u32,)>(&mut store, &ic).unwrap();
    let wt_temp = inst.get_typed_func::<(i32, u32), (u32,)>(&mut store, &it).unwrap();
    let wt_door = inst.get_typed_func::<(bool, u32), (u32,)>(&mut store, &id).unwrap();
    let wt_tick = inst.get_typed_func::<(u32,), (u32,)>(&mut store, &ik).unwrap();

    // --- wasmi (core module) ---
    let mut cfg = wasmi::Config::default();
    cfg.wasm_custom_page_sizes(true);
    // DIFFTEST_FUSED=build/multi/monitors.wasm: one memory per component
    cfg.wasm_multi_memory(true);
    let wengine = wasmi::Engine::new(&cfg);
    let module = wasmi::Module::new(&wengine, &std::fs::read(&fused).unwrap()).unwrap();
    let mut wstore = wasmi::Store::new(&wengine, ());
    let winst = wasmi::Linker::<()>::new(&wengine)
        .instantiate_and_start(&mut wstore, &module)
        .unwrap();
    let name = |n: &str| format!("{IFACE}#{n}");
    let wi_conf = winst.get_typed_func::<(i32, i32, i32), i32>(&wstore, &name("configure")).unwrap();
    let wi_temp = winst.get_typed_func::<(i32, i32), i32>(&wstore, &name("temp")).unwrap();
    let wi_door = winst.get_typed_func::<(i32, i32), i32>(&wstore, &name("door")).unwrap();
    let wi_tick = winst.get_typed_func::<i32, i32>(&wstore, &name("tick")).unwrap();

    // --- native ---
    let mut nat = monitors_core::Monitors::new();

    let (f, o, rt) = (500, 3159, 150);
    let n = nat.configure(f, o, rt, monitors_core::DOOR_MAX_OPEN_S);
    let w = wt_conf.call(&mut store, (f, o, rt)).unwrap().0;
    let i = wi_conf.call(&mut wstore, (f, o, rt)).unwrap() as u32;
    assert!(n == w && w == i, "configure: native {n:#x} wasmtime {w:#x} wasmi {i:#x}");

    let ops = gen_ops();
    let mut counts = [0u64; 32];
    for (idx, op) in ops.iter().enumerate() {
        let (n, w, i) = match *op {
            Op::Temp(v, t) => (
                nat.temp_reading(v, t),
                wt_temp.call(&mut store, (v, t)).unwrap().0,
                wi_temp.call(&mut wstore, (v, t as i32)).unwrap() as u32,
            ),
            Op::Door(o, t) => (
                nat.door_event(o, t),
                wt_door.call(&mut store, (o, t)).unwrap().0,
                wi_door.call(&mut wstore, (o as i32, t as i32)).unwrap() as u32,
            ),
            Op::Tick(t) => (
                nat.tick(t),
                wt_tick.call(&mut store, (t,)).unwrap().0,
                wi_tick.call(&mut wstore, t as i32).unwrap() as u32,
            ),
        };
        if !(n == w && w == i) {
            panic!("MISMATCH at op {idx}: {op:?}: native {n:#x} wasmtime {w:#x} wasmi {i:#x}");
        }
        for b in 0..32 {
            if n >> b & 1 == 1 {
                counts[b] += 1;
            }
        }
    }

    println!("ops: {}, last time {} s", ops.len(), match ops.last().unwrap() {
        Op::Temp(_, t) | Op::Door(_, t) | Op::Tick(t) => *t,
    });
    for b in (0..=5).chain([8]) {
        println!("bit {b}: {}", counts[b]);
    }
    println!("elapsed: {:?}", started.elapsed());
    for b in (0..=5).chain([8]) {
        assert!(counts[b] > 0, "alert bit {b} never occurred; tune the generator");
    }
}
