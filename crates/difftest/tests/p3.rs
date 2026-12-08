//! Differential test for wohl's own async (P3) components (`p3/`, `MODULE=p3 scripts/pipeline.sh`):
//!
//! * the three components, unfused, in Wasmtime with the component-model-async proposal;
//! * meld's fused core module (three memories) in wasmi, with the async canonical built-ins
//!   provided by this test, the way a firmware without a component runtime would provide them.
//!
//! wohl's exports never await, so the host side of the async ABI is small: an export call
//! `[async-lift]…` runs to completion, calls `task.return` with the result on the way and returns
//! 0 (`EXIT`). `context.get/set` need one slot per component instance. Everything about waiting
//! (`waitable-set.*`, `task.cancel`) traps. The caller knows the WIT type of the export it calls, so
//! the `task.return` implementation decodes the result according to [`Expect`], while the guest's
//! memory still holds it.

use std::collections::HashMap;
use std::path::PathBuf;

const N_OPS: usize = 20_000;
const TEMP: &str = "pulseengine:wohl-temperature/temperature@0.1.0";
const DOOR: &str = "pulseengine:wohl-door-watch/door-watch@0.1.0";
const ALERT: &str = "pulseengine:wohl-alert-dispatcher/alert@0.1.0";

/// A result in a form both engines can be compared in.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Out {
    Unit,
    Bool(bool),
    /// `result<_, string>`
    Res(Result<(), String>),
    /// `dispatch-result`: action, queue depth
    Dispatch(u32, u32),
    /// `list<temp-alert>`: zone, type, value, threshold, time
    TempAlerts(Vec<(u32, u8, i32, i32, u64)>),
    /// `list<door-alert>`: contact, zone, type, open duration, time
    DoorAlerts(Vec<(u32, u32, u8, u64, u64)>),
}

/// What the export being called returns, i.e. how to read its `task.return` arguments.
#[derive(Clone, Copy, Debug)]
enum Expect {
    Unit,
    Bool,
    Res,
    Dispatch,
    TempAlerts,
    DoorAlerts,
}

#[derive(Clone, Debug)]
enum Op {
    Init(&'static str),
    RegisterZone(u32, i32, i32, i32),
    RegisterContact(u32, u32, u32, u8, u8),
    Reading(u32, i32, u64),
    Event(u32, bool, u64),
    Timeouts(u64),
    Alert(u32, u8, u64),
    Clear(u64),
}

impl Op {
    fn iface(&self) -> &'static str {
        match self {
            Op::Init(i) => i,
            Op::RegisterZone(..) | Op::Reading(..) => TEMP,
            Op::RegisterContact(..) | Op::Event(..) | Op::Timeouts(..) => DOOR,
            Op::Alert(..) | Op::Clear(..) => ALERT,
        }
    }
    fn func(&self) -> &'static str {
        match self {
            Op::Init(_) => "init",
            Op::RegisterZone(..) => "register-zone",
            Op::RegisterContact(..) => "register-contact",
            Op::Reading(..) => "process-reading",
            Op::Event(..) => "process-event",
            Op::Timeouts(..) => "check-timeouts",
            Op::Alert(..) => "process-alert",
            Op::Clear(..) => "clear-expired",
        }
    }
    fn expect(&self) -> Expect {
        match self {
            Op::Init(_) => Expect::Res,
            Op::RegisterZone(..) | Op::RegisterContact(..) => Expect::Bool,
            Op::Reading(..) => Expect::TempAlerts,
            Op::Event(..) | Op::Timeouts(..) => Expect::DoorAlerts,
            Op::Alert(..) => Expect::Dispatch,
            Op::Clear(..) => Expect::Unit,
        }
    }
}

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

fn gen_ops() -> Vec<Op> {
    let mut ops = vec![Op::Init(TEMP), Op::Init(DOOR), Op::Init(ALERT)];
    for z in 1..=3 {
        ops.push(Op::RegisterZone(z, 500, 3000, 300));
    }
    ops.push(Op::RegisterContact(1, 4, 10, 22, 6));
    ops.push(Op::RegisterContact(2, 5, 60, 23, 5));
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mut t: u64 = 78_600; // 21:50:00
    let mut temp = [2100i32; 4];
    let mut open = [false; 3];
    for _ in 0..N_OPS {
        t += 1 + rng.below(5);
        ops.push(match rng.below(12) {
            0..=4 => {
                let z = 1 + rng.below(3) as u32;
                let v = &mut temp[z as usize];
                match rng.below(30) {
                    0 => *v = 3100 + rng.below(300) as i32,
                    1 => *v = 300 + rng.below(250) as i32,
                    2 => *v += 300 + rng.below(300) as i32,
                    3 => *v -= 300 + rng.below(300) as i32,
                    4 => *v = 2100,
                    _ => *v += rng.below(41) as i32 - 20,
                }
                Op::Reading(z, *v, t)
            }
            5..=6 => {
                let c = 1 + rng.below(2) as u32;
                if rng.below(8) != 0 {
                    open[c as usize] = !open[c as usize];
                }
                Op::Event(c, open[c as usize], t)
            }
            7..=8 => Op::Timeouts(t),
            9..=10 => Op::Alert(1 + rng.below(5) as u32, rng.below(4) as u8, t),
            _ => Op::Clear(t),
        });
    }
    ops
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// ---------------------------------------------------------------- Wasmtime: the components

mod wt {
    use super::*;
    use wasmtime::component::{Component, Instance, Linker, Val};
    use wasmtime::{Config, Engine, Store};

    pub struct Wt {
        store: Store<()>,
        instances: HashMap<&'static str, (Component, Instance)>,
    }

    impl Wt {
        pub fn new() -> Self {
            let mut config = Config::new();
            config.wasm_component_model_async(true);
            let engine = Engine::new(&config).unwrap();
            let mut store = Store::new(&engine, ());
            let linker = Linker::<()>::new(&engine);
            let mut instances = HashMap::new();
            for (iface, file) in [(TEMP, "temp"), (DOOR, "door"), (ALERT, "alert")] {
                let path = root().join(format!("build/p3/cm/{file}.wasm"));
                let comp = Component::from_file(&engine, &path)
                    .unwrap_or_else(|e| panic!("{}: {e} (run MODULE=p3 scripts/pipeline.sh)", path.display()));
                let inst = pollster::block_on(linker.instantiate_async(&mut store, &comp)).unwrap();
                instances.insert(iface, (comp, inst));
            }
            Wt { store, instances }
        }

        pub fn call(&mut self, op: &Op) -> Out {
            let (comp, inst) = &self.instances[op.iface()];
            let iface = comp.get_export_index(None, op.iface()).unwrap();
            let idx = comp.get_export_index(Some(&iface), op.func()).unwrap();
            let func = inst.get_func(&mut self.store, idx).unwrap();
            let params = match *op {
                Op::Init(_) => vec![],
                Op::RegisterZone(z, f, o, r) => vec![Val::U32(z), Val::S32(f), Val::S32(o), Val::S32(r)],
                Op::RegisterContact(c, z, m, s, e) => vec![Val::U32(c), Val::U32(z), Val::U32(m), Val::U8(s), Val::U8(e)],
                Op::Reading(z, v, t) => vec![Val::U32(z), Val::S32(v), Val::U64(t)],
                Op::Event(c, o, t) => vec![Val::U32(c), Val::Bool(o), Val::U64(t)],
                Op::Timeouts(t) | Op::Clear(t) => vec![Val::U64(t)],
                Op::Alert(z, a, t) => vec![Val::U32(z), Val::U8(a), Val::U64(t)],
            };
            let mut results = vec![Val::Bool(false); func.ty(&self.store).results().len()];
            pollster::block_on(func.call_async(&mut self.store, &params, &mut results))
                .unwrap_or_else(|e| panic!("wasmtime {op:?}: {e:?}"));
            decode(op.expect(), results.first())
        }
    }

    fn u32_(v: &Val) -> u32 {
        match v {
            Val::U32(x) => *x,
            v => panic!("not u32: {v:?}"),
        }
    }
    fn u64_(v: &Val) -> u64 {
        match v {
            Val::U64(x) => *x,
            v => panic!("not u64: {v:?}"),
        }
    }
    fn s32_(v: &Val) -> i32 {
        match v {
            Val::S32(x) => *x,
            v => panic!("not s32: {v:?}"),
        }
    }
    /// Enum case index, by the case order of the WIT.
    fn case(v: &Val, cases: &[&str]) -> u8 {
        match v {
            Val::Enum(c) => cases.iter().position(|x| x == c).unwrap() as u8,
            v => panic!("not an enum: {v:?}"),
        }
    }
    fn fields(v: &Val) -> Vec<&Val> {
        match v {
            Val::Record(f) => f.iter().map(|(_, v)| v).collect(),
            v => panic!("not a record: {v:?}"),
        }
    }
    fn list(v: &Val) -> &[Val] {
        match v {
            Val::List(l) => l,
            v => panic!("not a list: {v:?}"),
        }
    }

    fn decode(expect: Expect, v: Option<&Val>) -> Out {
        match (expect, v) {
            (Expect::Unit, None) => Out::Unit,
            (Expect::Bool, Some(Val::Bool(b))) => Out::Bool(*b),
            (Expect::Res, Some(Val::Result(r))) => Out::Res(match r {
                Ok(_) => Ok(()),
                Err(Some(e)) => match &**e {
                    Val::String(s) => Err(s.clone()),
                    e => panic!("error payload {e:?}"),
                },
                Err(None) => Err(String::new()),
            }),
            (Expect::Dispatch, Some(v)) => {
                let f = fields(v);
                Out::Dispatch(case(f[0], &["send", "deduplicated", "rate-limited"]) as u32, u32_(f[1]))
            }
            (Expect::TempAlerts, Some(v)) => Out::TempAlerts(
                list(v)
                    .iter()
                    .map(|a| {
                        let f = fields(a);
                        let ty = case(f[1], &["freeze", "overheat", "rapid-drop", "rapid-rise"]);
                        (u32_(f[0]), ty, s32_(f[2]), s32_(f[3]), u64_(f[4]))
                    })
                    .collect(),
            ),
            (Expect::DoorAlerts, Some(v)) => Out::DoorAlerts(
                list(v)
                    .iter()
                    .map(|a| {
                        let f = fields(a);
                        let ty = case(f[2], &["open-too-long", "opened-at-night"]);
                        (u32_(f[0]), u32_(f[1]), ty, u64_(f[3]), u64_(f[4]))
                    })
                    .collect(),
            ),
            (e, v) => panic!("expected {e:?}, got {v:?}"),
        }
    }
}

// ---------------------------------------------------------------- wasmi: the fused module

mod fused {
    use super::*;
    use wasmi::{Caller, Config, Engine, Extern, Instance, Linker, Memory, Module, Store, Val};

    #[derive(Default)]
    struct Host {
        /// `context.get/set 0`, one slot per component instance (by import-name suffix).
        context: HashMap<String, i32>,
        /// What the export being called returns.
        expect: Option<Expect>,
        /// The decoded `task.return` of the current call.
        ret: Option<Out>,
    }

    pub struct Fused {
        store: Store<Host>,
        instance: Instance,
    }

    /// `[task-return]12$2` -> `$2`: which component instance an import belongs to.
    fn suffix(name: &str) -> String {
        name.find('$').map(|i| name[i..].to_string()).unwrap_or_default()
    }

    fn mem<'a>(caller: &'a Caller<'_, Host>, memories: &HashMap<String, String>, name: &str) -> (&'a [u8], Memory) {
        let export = memories.get(name).unwrap_or_else(|| panic!("{name}: no memory in the import map"));
        let m = caller.get_export(export).and_then(Extern::into_memory).unwrap();
        (m.data(caller), m)
    }

    fn rd<const N: usize>(m: &[u8], at: usize) -> [u8; N] {
        m[at..at + N].try_into().unwrap()
    }

    fn task_return(caller: &mut Caller<'_, Host>, memories: &HashMap<String, String>, name: &str, args: &[Val]) {
        let a = |i: usize| match args[i] {
            Val::I32(x) => x as u32,
            ref v => panic!("{name}: arg {i} is {v:?}"),
        };
        let expect = caller.data().expect.expect("task.return outside of an export call");
        let out = match expect {
            Expect::Unit => {
                assert!(args.is_empty(), "{name}: {args:?}");
                Out::Unit
            }
            Expect::Bool => Out::Bool(a(0) != 0),
            Expect::Res => Out::Res(if a(0) == 0 {
                Ok(())
            } else {
                let (m, _) = mem(caller, memories, name);
                let (p, n) = (a(1) as usize, a(2) as usize);
                Err(String::from_utf8(m[p..p + n].to_vec()).unwrap())
            }),
            Expect::Dispatch => Out::Dispatch(a(0), a(1)),
            Expect::TempAlerts => {
                let (m, _) = mem(caller, memories, name);
                let (p, n) = (a(0) as usize, a(1) as usize);
                // record { zone-id: u32, alert-type: enum, value: s32, threshold: s32, time: u64 }
                Out::TempAlerts(
                    (0..n)
                        .map(|i| {
                            let e = p + 24 * i;
                            (
                                u32::from_le_bytes(rd(m, e)),
                                m[e + 4],
                                i32::from_le_bytes(rd(m, e + 8)),
                                i32::from_le_bytes(rd(m, e + 12)),
                                u64::from_le_bytes(rd(m, e + 16)),
                            )
                        })
                        .collect(),
                )
            }
            Expect::DoorAlerts => {
                let (m, _) = mem(caller, memories, name);
                let (p, n) = (a(0) as usize, a(1) as usize);
                // record { contact-id: u32, zone-id: u32, alert-type: enum, open-duration-sec: u64, time: u64 }
                Out::DoorAlerts(
                    (0..n)
                        .map(|i| {
                            let e = p + 32 * i;
                            (
                                u32::from_le_bytes(rd(m, e)),
                                u32::from_le_bytes(rd(m, e + 4)),
                                m[e + 8],
                                u64::from_le_bytes(rd(m, e + 16)),
                                u64::from_le_bytes(rd(m, e + 24)),
                            )
                        })
                        .collect(),
                )
            }
        };
        let host = caller.data_mut();
        assert!(host.ret.is_none(), "{name}: second task.return in one call");
        host.ret = Some(out);
    }

    impl Fused {
        pub fn new() -> Self {
            let wasm = std::fs::read(root().join("build/p3/monitors.wasm")).unwrap();
            let map: serde_json::Value =
                serde_json::from_slice(&std::fs::read(root().join("build/p3/cm/imports.json")).unwrap()).unwrap();
            // import name -> name of the exported memory its pointers refer to
            let memories: HashMap<String, String> = map["imports"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|i| Some((i["name"].as_str()?.to_string(), i["memory"]["export"].as_str()?.to_string())))
                .collect();
            let mut config = Config::default();
            config.wasm_multi_memory(true);
            let engine = Engine::new(&config);
            let module = Module::new(&engine, &wasm).unwrap();
            let mut store = Store::new(&engine, Host::default());
            let mut linker = Linker::<Host>::new(&engine);
            for import in module.imports() {
                let (module_name, name) = (import.module().to_string(), import.name().to_string());
                let ty = import.ty().func().unwrap_or_else(|| panic!("non-function import {name}")).clone();
                let field = name.split('$').next().unwrap().to_string();
                let slot = suffix(&name);
                let memories = memories.clone();
                let n = name.clone();
                if field == "[context-get-0]" {
                    linker.func_new(&module_name, &name, ty, move |c: Caller<'_, Host>, _, r| {
                        r[0] = Val::I32(*c.data().context.get(&slot).unwrap_or(&0));
                        Ok(())
                    })
                } else if field == "[context-set-0]" {
                    linker.func_new(&module_name, &name, ty, move |mut c: Caller<'_, Host>, p, _| {
                        let Val::I32(v) = p[0] else { unreachable!() };
                        c.data_mut().context.insert(slot.clone(), v);
                        Ok(())
                    })
                } else if field.starts_with("[task-return]") {
                    linker.func_new(&module_name, &n, ty, move |mut c: Caller<'_, Host>, p, _| {
                        task_return(&mut c, &memories, &name, p);
                        Ok(())
                    })
                } else {
                    // waitable-set.*, task.cancel: only needed by components that actually wait.
                    linker.func_new(&module_name, &n, ty, move |_, _, _| {
                        Err(wasmi::Error::new(format!("{name}: not provided (the guest would have to wait)")))
                    })
                }
                .unwrap();
            }
            let instance = linker.instantiate_and_start(&mut store, &module).unwrap();
            Fused { store, instance }
        }

        pub fn call(&mut self, op: &Op) -> Out {
            let name = format!("[async-lift]{}#{}", op.iface(), op.func());
            let func = self.instance.get_func(&self.store, &name).unwrap_or_else(|| panic!("no export {name}"));
            let params = match *op {
                Op::Init(_) => vec![],
                Op::RegisterZone(z, f, o, r) => vec![Val::I32(z as i32), Val::I32(f), Val::I32(o), Val::I32(r)],
                Op::RegisterContact(c, z, m, s, e) => {
                    vec![Val::I32(c as i32), Val::I32(z as i32), Val::I32(m as i32), Val::I32(s.into()), Val::I32(e.into())]
                }
                Op::Reading(z, v, t) => vec![Val::I32(z as i32), Val::I32(v), Val::I64(t as i64)],
                Op::Event(c, o, t) => vec![Val::I32(c as i32), Val::I32(o.into()), Val::I64(t as i64)],
                Op::Timeouts(t) | Op::Clear(t) => vec![Val::I64(t as i64)],
                Op::Alert(z, a, t) => vec![Val::I32(z as i32), Val::I32(a.into()), Val::I64(t as i64)],
            };
            self.store.data_mut().expect = Some(op.expect());
            self.store.data_mut().ret = None;
            let mut rc = [Val::I32(-1)];
            func.call(&mut self.store, &params, &mut rc).unwrap_or_else(|e| panic!("wasmi {op:?}: {e}"));
            // Callback ABI: 0 = EXIT, the task is done. Anything else would ask to wait or yield.
            assert!(matches!(rc[0], Val::I32(0)), "{op:?}: callback code {:?}, the guest wants to wait", rc[0]);
            self.store.data_mut().expect = None;
            self.store.data_mut().ret.take().unwrap_or_else(|| panic!("{op:?}: no task.return"))
        }
    }
}

#[test]
fn p3_wasmtime_wasmi_agree() {
    let ops = gen_ops();
    let mut wt = wt::Wt::new();
    let mut fused = fused::Fused::new();
    let mut alerts = [0usize; 3];
    let mut sent = 0;
    for (i, op) in ops.iter().enumerate() {
        let w = wt.call(op);
        let f = fused.call(op);
        assert_eq!(w, f, "MISMATCH at op {i}: {op:?}");
        match &w {
            Out::TempAlerts(a) => alerts[0] += a.len(),
            Out::DoorAlerts(a) => alerts[1] += a.len(),
            Out::Dispatch(0, _) => sent += 1,
            Out::Dispatch(..) => alerts[2] += 1,
            Out::Res(r) => assert_eq!(r, &Ok(()), "{op:?}"),
            Out::Bool(b) => assert!(b, "{op:?}"),
            Out::Unit => {}
        }
    }
    println!(
        "{} ops agree: {} temperature alerts, {} door alerts, {} dispatches sent, {} suppressed",
        ops.len(),
        alerts[0],
        alerts[1],
        sent,
        alerts[2]
    );
    assert!(alerts[0] > 0 && alerts[1] > 0 && sent > 0 && alerts[2] > 0, "every kind of result must occur");
}
