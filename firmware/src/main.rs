//! wohl's verified home monitors, compiled wasm -> (synth AoT) -> Thumb-2, running under Embassy
//! on an STM32F429I-DISC1 — side by side with the very same Rust code compiled natively, the
//! fused wasm module interpreted by wasmi (feature `wasmi`), and the composed component run by
//! Wasmtime's Pulley interpreter (feature `wasmtime`).
//!
//! * Temperature: the MCU's internal sensor (warm it with a finger to trip "overheat"/"rapid rise").
//! * Door contact: the blue USER button toggles the door open/closed.
//! * The clock starts at 21:59:00, so a door opened after one minute triggers "opened at night";
//!   a door left open > 10 s triggers "open too long".
//! * Green LED (LD3): heartbeat. Red LED (LD4): an alert was dispatched in the last 5 s.
//! * The LCD shows a live dashboard: temperature graph, door, alerts, cycles per engine.
//!
//! Every input is fed to all engines; the results are compared live (an on-target
//! differential test) and each call is timed with DWT CYCCNT.
#![no_std]
#![no_main]

extern crate alloc;

mod dashboard;
mod display;
mod heap;
#[cfg(feature = "wasmi")]
mod interp;
#[cfg(feature = "wasmtime")]
mod pulley;
#[cfg(feature = "wasmtime")]
mod pulley_config;
#[cfg(feature = "wasmtime-native")]
mod native;
#[cfg(feature = "wasmtime-native")]
mod native_config;
#[cfg(feature = "wasmtime-native")]
mod fptest;
#[cfg(feature = "wasmtime-native")]
mod simdtest;
#[cfg(feature = "wasmtime-native")]
mod fptest_vectors;
#[cfg(feature = "p3")]
mod p3;
mod sdram;
mod synth_abi;
#[cfg(feature = "wasm2c")]
mod w2c;
#[cfg(any(feature = "wamr-interp", feature = "wamr-aot"))]
mod wamr;
#[cfg(feature = "multi")]
#[allow(dead_code)] // generated layout items for tables and built-ins
mod multi;

use cortex_m::peripheral::DWT;
use cortex_m_rt::{ExceptionFrame, exception};
use dashboard::Dash;
use defmt::{Format, error, info, warn};
use display::Display;
use embassy_executor::Spawner;
use embassy_stm32::adc::{Adc, SampleTime};
use embassy_stm32::gpio::{Input, Level, Output, Pull, Speed};
use embassy_stm32::{bind_interrupts, ltdc, peripherals};
use embassy_time::{Duration, Instant, Timer};
use heap::HEAPS;
#[cfg(feature = "wasmi")]
use interp::Interp;
use monitors_core::*;
use static_cell::StaticCell;
use synth_abi::WasmMonitors;
use {defmt_rtt as _, panic_probe as _};

bind_interrupts!(struct Irqs {
    LTDC => ltdc::InterruptHandler<peripherals::LTDC>;
});

const START_OF_DAY_S: u32 = 21 * 3600 + 59 * 60;
const BENCH_ROUNDS: u32 = 1000;

fn now_s() -> u32 {
    START_OF_DAY_S + Instant::now().as_secs() as u32
}

struct Alerts(u32);
impl Format for Alerts {
    fn format(&self, f: defmt::Formatter) {
        const NAMES: [(u32, &str); 7] = [
            (A_FREEZE, "freeze"),
            (A_OVERHEAT, "overheat"),
            (A_RAPID_DROP, "rapid-drop"),
            (A_RAPID_RISE, "rapid-rise"),
            (A_DOOR_OPEN_TOO_LONG, "door-open-too-long"),
            (A_DOOR_OPENED_AT_NIGHT, "door-opened-at-night"),
            (A_SENT, "SENT"),
        ];
        if self.0 == 0 {
            defmt::write!(f, "-");
        }
        for (bit, name) in NAMES {
            if self.0 & bit != 0 {
                defmt::write!(f, "{} ", name);
            }
        }
    }
}

/// One call into the monitors, the same for every engine.
#[derive(Clone, Copy, Format)]
enum Op {
    Configure { freeze: i32, overheat: i32, rate: i32 },
    Temp { cc: i32, t: u32 },
    Door { open: bool, t: u32 },
    Tick { t: u32 },
}

/// One way of running the monitors.
trait Engine {
    fn apply(&mut self, op: Op) -> u32;
    /// Back to a fresh instance.
    fn reset(&mut self);
}

/// Implements [`Engine`] for a type with the four monitor methods (`configure` without the door
/// timeout, which the wasm exports fix to `DOOR_MAX_OPEN_S`).
macro_rules! wasm_engine {
    ($t:ty, $reset:expr) => {
        impl Engine for $t {
            fn apply(&mut self, op: Op) -> u32 {
                match op {
                    Op::Configure { freeze, overheat, rate } => self.configure(freeze, overheat, rate),
                    Op::Temp { cc, t } => self.temp_reading(cc, t),
                    Op::Door { open, t } => self.door_event(open, t),
                    Op::Tick { t } => self.tick(t),
                }
            }
            fn reset(&mut self) {
                let reset: fn(&mut $t) = $reset;
                reset(self)
            }
        }
    };
}

impl Engine for Monitors {
    fn apply(&mut self, op: Op) -> u32 {
        match op {
            Op::Configure { freeze, overheat, rate } => self.configure(freeze, overheat, rate, DOOR_MAX_OPEN_S),
            Op::Temp { cc, t } => self.temp_reading(cc, t),
            Op::Door { open, t } => self.door_event(open, t),
            Op::Tick { t } => self.tick(t),
        }
    }
    fn reset(&mut self) {
        *self = Monitors::new();
    }
}

wasm_engine!(WasmMonitors, |m| m.reset());
#[cfg(feature = "wasmi")]
wasm_engine!(Interp, |m| {
    if let Err(e) = m.reset() {
        defmt::panic!("wasmi reset: {}", defmt::Display2Format(&e));
    }
});
#[cfg(feature = "p3")]
impl Engine for monitors_core::Hub<p3::P3Parts> {
    fn apply(&mut self, op: Op) -> u32 {
        match op {
            Op::Configure { freeze, overheat, rate } => self.configure(freeze, overheat, rate, DOOR_MAX_OPEN_S),
            Op::Temp { cc, t } => self.temp_reading(cc, t),
            Op::Door { open, t } => self.door_event(open, t),
            Op::Tick { t } => self.tick(t),
        }
    }
    fn reset(&mut self) {
        self.0.reset();
    }
}
#[cfg(feature = "wasm2c")]
wasm_engine!(w2c::W2c, |m| m.reset());
#[cfg(feature = "multi")]
wasm_engine!(multi::Multi, |m| m.reset());
#[cfg(any(feature = "wamr-interp", feature = "wamr-aot"))]
wasm_engine!(wamr::Wamr, |m| m.reset());
#[cfg(feature = "wasmtime")]
wasm_engine!(pulley::Pulley, |m| {
    if let Err(e) = m.reset() {
        defmt::panic!("wasmtime reset: {}", defmt::Display2Format(&e));
    }
});

#[cfg(feature = "wasmtime-native")]
wasm_engine!(native::Native, |m| {
    if let Err(e) = m.reset() {
        defmt::panic!("wasmtime-native reset: {}", defmt::Display2Format(&e));
    }
});

/// Index of each engine in cycle arrays.
pub const NATIVE: usize = 0;
pub const AOT: usize = 1;
pub const WASMI: usize = 2;
pub const WASMTIME: usize = 3;
/// wohl's own async components, AoT (feature `p3`).
pub const P3: usize = 4;
/// wabt's wasm2c output compiled by clang (feature `wasm2c`).
pub const W2C: usize = 5;
/// The scalar components with one memory each, AoT (feature `multi`).
pub const MULTI: usize = 6;
/// WAMR, interpreting (feature `wamr-interp`) and running wamrc's code (feature `wamr-aot`),
/// in place from flash (XIP) or copied to SRAM.
pub const WAMR_INTERP: usize = 7;
pub const WAMR_XIP: usize = 8;
pub const WAMR_RAM: usize = 9;
/// Wasmtime with native Thumb-2 code (feature `wasmtime-native`).
pub const WASMTIME_NATIVE: usize = 10;
pub const ENGINES: usize = 11;
pub const ENGINE_NAMES: [&str; ENGINES] =
    ["native", "AoT", "wasmi", "wasmtime", "p3", "wasm2c", "multi", "wamr-interp", "wamr-xip", "wamr-ram", "wt-native"];

/// Runs every op on all engines, times each, and checks they agree.
struct Runners<'a> {
    engines: [Option<&'a mut dyn Engine>; ENGINES],
    /// Cycles of the last call per engine; 0 for an engine not built in.
    cycles: [u32; ENGINES],
    calls: u32,
    mismatches: u32,
}

fn timed(e: &mut dyn Engine, op: Op) -> (u32, u32) {
    let t0 = DWT::cycle_count();
    let r = e.apply(op);
    (r, DWT::cycle_count().wrapping_sub(t0))
}

impl Runners<'_> {
    /// Returns the AoT result (the "product" path); the others are references.
    fn run(&mut self, op: Op) -> u32 {
        let mut res = [0u32; ENGINES];
        let mut ok = true;
        for (i, e) in self.engines.iter_mut().enumerate() {
            if let Some(e) = e {
                (res[i], self.cycles[i]) = timed(&mut **e, op);
                ok &= res[i] == res[NATIVE];
            }
        }
        self.calls += 1;
        if !ok {
            self.mismatches += 1;
            error!(
                "MISMATCH {}: native {=u32:#x} AoT {=u32:#x} wasmi {=u32:#x} wasmtime {=u32:#x} p3 {=u32:#x} wasm2c {=u32:#x} multi {=u32:#x} wamr-interp {=u32:#x} wamr-xip {=u32:#x} wamr-ram {=u32:#x} wt-native {=u32:#x}",
                op, res[NATIVE], res[AOT], res[WASMI], res[WASMTIME], res[P3], res[W2C], res[MULTI], res[WAMR_INTERP], res[WAMR_XIP], res[WAMR_RAM], res[WASMTIME_NATIVE]
            );
        }
        res[AOT]
    }

    fn reset(&mut self) {
        for e in self.engines.iter_mut().flatten() {
            e.reset();
        }
    }
}

/// Feed all engines the same deterministic temperature/door trace.
/// Returns the average cycles per temperature call per engine.
fn benchmark(r: &mut Runners<'_>, base_cc: i32) -> [u32; ENGINES] {
    let mut sum = [0u64; ENGINES];
    let mut alerts = 0;
    for i in 0..BENCH_ROUNDS {
        // A sawtooth with occasional jumps: exercises thresholds, rate detection and dedup.
        let cc = base_cc + ((i * 37) % 900) as i32 - 300 + if i % 97 == 0 { 600 } else { 0 };
        let t = START_OF_DAY_S + i * 5;
        alerts |= r.run(Op::Temp { cc, t });
        for (s, c) in sum.iter_mut().zip(r.cycles) {
            *s += c as u64;
        }
        if i % 50 == 0 {
            r.run(Op::Door { open: (i / 50) % 2 == 0, t });
        }
        r.run(Op::Tick { t });
    }
    let avg = sum.map(|s| (s / BENCH_ROUNDS as u64) as u32);
    info!("benchmark: {} temperature readings; alerts seen: {}", BENCH_ROUNDS, Alerts(alerts));
    for (e, name) in ENGINE_NAMES.iter().enumerate() {
        if r.engines[e].is_some() {
            let x100 = avg[e] as u64 * 100 / avg[NATIVE].max(1) as u64;
            info!("  {}: avg {} cycles/call (x{}.{:02})", name, avg[e], x100 / 100, x100 % 100);
        }
    }
    avg
}

/// Results of engines that are benchmarked on their own (next to the native code and synth's
/// AoT code, which show how the phase compares with the main benchmark).
#[derive(Default)]
struct Alone {
    cycles: [u32; ENGINES],
    calls: u32,
    mismatches: u32,
}

#[cfg(any(feature = "wamr-interp", feature = "wamr-aot"))]
impl Alone {
    fn bench(&mut self, native: &mut Monitors, aot: &mut WasmMonitors, index: usize, settings: &str, new: fn() -> wamr::Wamr, configure: Op, base_cc: i32) {
        let (heap, t0) = (HEAPS.sram.used(), DWT::cycle_count());
        let mut engine = new();
        info!(
            "{} up ({}): load+instantiate {} cycles, SRAM heap used {} B, linear memory {} B",
            ENGINE_NAMES[index],
            settings,
            DWT::cycle_count().wrapping_sub(t0),
            HEAPS.sram.used() - heap,
            engine.memory_bytes()
        );
        Engine::reset(native);
        Engine::reset(aot);
        let mut engines: [Option<&mut dyn Engine>; ENGINES] = [const { None }; ENGINES];
        engines[NATIVE] = Some(native);
        engines[AOT] = Some(aot);
        engines[index] = Some(&mut engine);
        let mut r = Runners { engines, cycles: [0; ENGINES], calls: 0, mismatches: 0 };
        r.run(configure);
        self.cycles[index] = benchmark(&mut r, base_cc)[index];
        self.calls += r.calls;
        self.mismatches += r.mismatches;
        info!("{}: {} calls, {} mismatches", ENGINE_NAMES[index], r.calls, r.mismatches);
        drop(engine);
        if HEAPS.sram.used() != heap {
            warn!("{}: {} B not freed", ENGINE_NAMES[index], HEAPS.sram.used() - heap);
        }
    }
}

fn clock_config() -> embassy_stm32::Config {
    use embassy_stm32::rcc::*;
    let mut config = embassy_stm32::Config::default();
    // 16 MHz HSI -> PLL -> 168 MHz SYSCLK. HSI instead of HSE because on this board revision the
    // ST-LINK's 8 MHz MCO does not reach the F429's OSC_IN (HSERDY never sets with HSE bypass).
    config.rcc.hsi = true;
    config.rcc.pll_src = PllSource::Hsi;
    config.rcc.pll = Some(Pll {
        prediv: PllPreDiv::Div16,
        mul: PllMul::Mul336,
        divp: Some(PllPDiv::Div2),
        divq: Some(PllQDiv::Div7),
        divr: None,
    });
    config.rcc.ahb_pre = AHBPrescaler::Div1;
    config.rcc.apb1_pre = APBPrescaler::Div4;
    config.rcc.apb2_pre = APBPrescaler::Div2;
    config.rcc.sys = Sysclk::Pll1P;
    // LCD pixel clock: PLLSAI shares the PLL input divider (1 MHz) -> 192 MHz / R4 = 48 MHz,
    // / 8 = 6 MHz dot clock.
    config.rcc.pllsai = Some(Pll {
        prediv: PllPreDiv::Div16,
        mul: PllMul::Mul192,
        divp: None,
        divq: None,
        divr: Some(PllRDiv::Div4),
    });
    config.rcc.lcd_div = Some(ltdc::LcdClockDiv::Div8);
    config
}

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let p = embassy_stm32::init(clock_config());
    let mut cp = cortex_m::Peripherals::take().unwrap();
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();
    // SAFETY: called once, before any allocation.
    unsafe { heap::init_sram() };

    // SDRAM first: the framebuffers and Wasmtime's heap live there.
    let _sdram = sdram_init!(p);
    // SAFETY: called once, the SDRAM is up.
    unsafe { heap::init_sdram() };
    let (ltdc, spi, cs, dc) = lcd_peripherals!(p, Irqs);
    let mut display = Display::new(ltdc, spi, cs, dc).await;

    let mut green = Output::new(p.PG13, Level::Low, Speed::Low);
    let mut red = Output::new(p.PG14, Level::Low, Speed::Low);
    let button = Input::new(p.PA0, Pull::None); // external pull-down on the board

    let mut adc = Adc::new_blocking(p.ADC1, Default::default());
    let mut ts = adc.enable_temperature();
    let mut vref = adc.enable_vrefint();
    Timer::after_micros(20).await; // t_START of the internal channels
    let mut read_cc = move || adc.blocking_read_temperature_mc(&mut ts, &mut vref, SampleTime::Cycles480) / 10;

    static NATIVE_MON: StaticCell<Monitors> = StaticCell::new();
    let native = NATIVE_MON.init(Monitors::new());
    let mut aot = WasmMonitors::instantiate().unwrap();
    let (lo, hi) = aot.linmem_range();
    info!(
        "AoT wasm instance up: linear memory {=u32:#x}..{=u32:#x}; module {} B, {} bulk-memory ops, Thumb-2 {} B",
        lo,
        hi,
        synth_abi::WASM_BYTES,
        synth_abi::BULK_MEMORY_OPS,
        synth_abi::AOT_TEXT_BYTES
    );
    let base_cc = read_cc();
    info!("internal temperature at boot: {} cC", base_cc);
    let (freeze, overheat, rate) = (500, base_cc + 300, 150);
    let configure = Op::Configure { freeze, overheat, rate };

    // WAMR first, one mode at a time on the still empty heap: its instances and wasmi's don't fit
    // into internal SRAM together. Same inputs and same check against the native code as the
    // other engines, but boot benchmark only.
    #[allow(unused_mut)]
    let mut alone = Alone::default();
    #[cfg(feature = "wamr-interp")]
    alone.bench(native, &mut aot, WAMR_INTERP, env!("WAMR_SETTINGS"), wamr::Wamr::interp, configure, base_cc);
    #[cfg(feature = "wamr-aot")]
    alone.bench(native, &mut aot, WAMR_XIP, env!("WAMRC_SETTINGS"), wamr::Wamr::aot_xip, configure, base_cc);
    #[cfg(feature = "wamr-aot")]
    alone.bench(native, &mut aot, WAMR_RAM, env!("WAMRC_SETTINGS"), wamr::Wamr::aot_ram, configure, base_cc);

    #[cfg(feature = "wasmi")]
    let mut interp = {
        let t0 = DWT::cycle_count();
        let interp = match Interp::new() {
            Ok(i) => i,
            Err(e) => defmt::panic!("wasmi: {}", defmt::Display2Format(&e)),
        };
        info!(
            "wasmi instance up: compile+instantiate {} cycles, SRAM heap used {} of {} B",
            DWT::cycle_count().wrapping_sub(t0),
            HEAPS.sram.used(),
            heap::SRAM_SIZE
        );
        interp
    };
    #[cfg(feature = "wasmtime")]
    let mut pulley = {
        let t0 = DWT::cycle_count();
        let pulley = match pulley::Pulley::new() {
            Ok(p) => p,
            Err(e) => defmt::panic!("wasmtime: {}", defmt::Display2Format(&e)),
        };
        info!(
            "wasmtime instance up: load+instantiate {} cycles, .cwasm {} B in flash, SDRAM heap used {} B",
            DWT::cycle_count().wrapping_sub(t0),
            pulley::CWASM_BYTES,
            HEAPS.sdram.used()
        );
        pulley
    };

    #[cfg(feature = "wasmtime-native")]
    let mut native_wt = {
        let t0 = DWT::cycle_count();
        let n = match native::Native::new() {
            Ok(p) => p,
            Err(e) => defmt::panic!("wasmtime-native: {}", defmt::Display2Format(&e)),
        };
        info!(
            "wasmtime-native instance up: load+instantiate {} cycles, .cwasm {} B in flash, SDRAM heap used {} B",
            DWT::cycle_count().wrapping_sub(t0),
            native::CWASM_BYTES,
            HEAPS.sdram.used()
        );
        n
    };
    // Float self-test of the single-precision-only configuration (has_fp64=false).
    #[cfg(feature = "wasmtime-native")]
    fptest::run();
    #[cfg(feature = "wasmtime-native")]
    simdtest::run();

    #[cfg(feature = "p3")]
    let mut p3_hub = {
        let t0 = DWT::cycle_count();
        let parts = p3::P3Parts::instantiate().unwrap();
        info!(
            "p3 instance up (wohl's own async components): {} cycles; module {} B, Thumb-2 {} B",
            DWT::cycle_count().wrapping_sub(t0),
            p3::P3Parts::wasm_bytes(),
            p3::P3Parts::aot_text_bytes()
        );
        monitors_core::Hub(parts)
    };

    #[cfg(feature = "wasm2c")]
    let mut w2c = {
        let t0 = DWT::cycle_count();
        let w2c = w2c::W2c::instantiate().unwrap();
        info!("wasm2c instance up (clang {}): {} cycles", env!("W2C_OPT_LEVEL"), DWT::cycle_count().wrapping_sub(t0));
        w2c
    };

    #[cfg(feature = "multi")]
    let mut multi = {
        let m = multi::Multi::instantiate().unwrap();
        info!(
            "multi instance up: one memory per component, {} B in total; Thumb-2 {} B",
            multi::Multi::memory_bytes(),
            multi::Multi::aot_text_bytes()
        );
        m
    };

    let mut dash = Dash::new(overheat, rate);
    let mut r = Runners {
        engines: [
            Some(native),
            Some(&mut aot),
            #[cfg(feature = "wasmi")]
            Some(&mut interp),
            #[cfg(not(feature = "wasmi"))]
            None,
            #[cfg(feature = "wasmtime")]
            Some(&mut pulley),
            #[cfg(not(feature = "wasmtime"))]
            None,
            #[cfg(feature = "p3")]
            Some(&mut p3_hub),
            #[cfg(not(feature = "p3"))]
            None,
            #[cfg(feature = "wasm2c")]
            Some(&mut w2c),
            #[cfg(not(feature = "wasm2c"))]
            None,
            #[cfg(feature = "multi")]
            Some(&mut multi),
            #[cfg(not(feature = "multi"))]
            None,
            // WAMR ran on its own in the boot benchmark above (see `Alone`).
            None,
            None,
            None,
            #[cfg(feature = "wasmtime-native")]
            Some(&mut native_wt),
            #[cfg(not(feature = "wasmtime-native"))]
            None,
        ],
        cycles: [0; ENGINES],
        calls: alone.calls,
        mismatches: alone.mismatches,
    };
    r.reset(); // the WAMR phases leave state behind in the native and AoT instances
    r.run(configure);
    dash.bench_cycles = benchmark(&mut r, base_cc);
    for e in [WAMR_INTERP, WAMR_XIP, WAMR_RAM] {
        dash.bench_cycles[e] = alone.cycles[e];
    }

    #[cfg(feature = "p3")]
    if !p3::P3Parts::tables_intact() {
        defmt::panic!("p3: a component's stack ran into the funcref tables at the bottom of memory 0");
    }

    // Fresh state for the live demo.
    r.reset();
    let cfg = r.run(configure);
    if cfg != 0 {
        warn!("configure failed: {=u32:#x}", cfg);
    }
    info!("live: overheat at {} cC, rapid rise > {} cC; USER button toggles the door", overheat, rate);

    let mut door_open = false;
    let mut last_button = false;
    let mut last_alert: Option<Instant> = None;
    let mut ticks = 0u32;
    loop {
        let t = now_s();
        let mut mask = 0;
        let mut redraw = false;

        let pressed = button.is_high();
        if pressed && !last_button {
            door_open = !door_open;
            redraw = true;
            dash.door_open = door_open;
            dash.door_since = t;
            mask |= r.run(Op::Door { open: door_open, t });
            let c = r.cycles;
            info!("door {} -> {} [cycles native {} / AoT {} / wasmi {} / wasmtime {} / p3 {} / wasm2c {} / multi {}]",
                if door_open { "opened" } else { "closed" }, Alerts(mask), c[NATIVE], c[AOT], c[WASMI], c[WASMTIME], c[P3], c[W2C], c[MULTI]);
        }
        last_button = pressed;

        if ticks % 5 == 0 {
            let cc = read_cc();
            mask |= r.run(Op::Temp { cc, t });
            let c = r.cycles;
            dash.push_temp(cc);
            dash.live_cycles = c;
            redraw = true;
            mask |= r.run(Op::Tick { t });
            info!("{=u32:02}:{=u32:02}:{=u32:02} temp {} cC -> {} [cycles native {} / AoT {} / wasmi {} / wasmtime {} / p3 {} / wasm2c {} / multi {}] mismatches {}",
                (t / 3600) % 24, (t / 60) % 60, t % 60, cc, Alerts(mask), c[NATIVE], c[AOT], c[WASMI], c[WASMTIME], c[P3], c[W2C], c[MULTI], r.mismatches);
            green.toggle();
        }

        if redraw {
            dash.clock_s = t;
            dash.record(mask, t);
            dash.calls = r.calls;
            dash.mismatches = r.mismatches;
            dash.draw(&mut display.back());
            display.present().await;
        }

        if mask & A_SENT != 0 {
            last_alert = Some(Instant::now());
        }
        match last_alert {
            Some(at) if at.elapsed() < Duration::from_secs(5) => red.set_high(),
            _ => red.set_low(),
        }

        ticks = ticks.wrapping_add(1);
        Timer::after_millis(200).await;
    }
}

/// A wasm trap (`--safety-bounds software` emits UDF on an out-of-bounds access) or any other
/// fault ends up here; report where it happened.
#[exception]
unsafe fn HardFault(ef: &ExceptionFrame) -> ! {
    error!("HardFault at pc={=u32:#x} lr={=u32:#x} (wasm trap if pc is inside monitors.o)", ef.pc(), ef.lr());
    loop {
        cortex_m::asm::bkpt();
    }
}
