//! wohl's verified home monitors, compiled wasm -> (synth AoT) -> Thumb-2, running under Embassy
//! on an STM32F429I-DISC1 — side by side with the very same Rust code compiled natively.
//!
//! * Temperature: the MCU's internal sensor (warm it with a finger to trip "overheat"/"rapid rise").
//! * Door contact: the blue USER button toggles the door open/closed.
//! * The clock starts at 21:59:00, so a door opened after one minute triggers "opened at night";
//!   a door left open > 10 s triggers "open too long".
//! * Green LED (LD3): heartbeat. Red LED (LD4): an alert was dispatched in the last 5 s.
//! * The LCD shows a live dashboard: temperature graph, door, alerts, AoT-vs-native cycles.
//!
//! Every input is fed to both the AoT-compiled wasm instance and the native instance; the
//! results are compared live (an on-target differential test) and both are timed with DWT CYCCNT.
#![no_std]
#![no_main]

mod dashboard;
mod display;
mod synth_abi;

use cortex_m::peripheral::DWT;
use cortex_m_rt::{ExceptionFrame, exception};
use defmt::{Format, error, info, warn};
use embassy_executor::Spawner;
use embassy_stm32::adc::{Adc, SampleTime};
use embassy_stm32::gpio::{Input, Level, Output, Pull, Speed};
use embassy_stm32::{bind_interrupts, ltdc, peripherals};
use embassy_time::{Duration, Instant, Timer};
use monitors_core::*;
use static_cell::StaticCell;
use synth_abi::WasmMonitors;
use dashboard::Dash;
use display::Display;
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

/// Run `op` on both instances, time each, and check they agree.
struct Dual<'a> {
    wasm: &'a mut WasmMonitors,
    native: &'a mut Monitors,
    mismatches: u32,
    calls: u32,
    last_cycles: (u32, u32),
}

impl Dual<'_> {
    fn run(&mut self, what: &str, w: impl FnOnce(&mut WasmMonitors) -> u32, n: impl FnOnce(&mut Monitors) -> u32) -> u32 {
        let t0 = DWT::cycle_count();
        let rw = w(self.wasm);
        let t1 = DWT::cycle_count();
        let rn = n(self.native);
        let t2 = DWT::cycle_count();
        self.last_cycles = (t1.wrapping_sub(t0), t2.wrapping_sub(t1));
        self.calls += 1;
        if rw != rn {
            self.mismatches += 1;
            error!("MISMATCH in {}: wasm={=u32:#x} native={=u32:#x}", what, rw, rn);
        }
        rw
    }
}

/// Feed both instances the same deterministic temperature/door trace and compare.
/// Returns the average cycles per temperature call: (AoT wasm, native).
fn benchmark(d: &mut Dual<'_>, base_cc: i32) -> (u32, u32) {
    let (mut cw, mut cn, mut alerts) = (0u64, 0u64, 0u32);
    for i in 0..BENCH_ROUNDS {
        // A sawtooth with occasional jumps: exercises thresholds, rate detection and dedup.
        let cc = base_cc + ((i * 37) % 900) as i32 - 300 + if i % 97 == 0 { 600 } else { 0 };
        let t = START_OF_DAY_S + i * 5;
        alerts |= d.run("bench temp", |w| w.temp_reading(cc, t), |n| n.temp_reading(cc, t));
        cw += d.last_cycles.0 as u64;
        cn += d.last_cycles.1 as u64;
        if i % 50 == 0 {
            let open = (i / 50) % 2 == 0;
            d.run("bench door", |w| w.door_event(open, t), |n| n.door_event(open, t));
        }
        d.run("bench tick", |w| w.tick(t), |n| n.tick(t));
    }
    info!(
        "benchmark: {} temperature readings, avg cycles/call: AoT-wasm {} vs native {} ({}.{:02}x), alerts seen: {}",
        BENCH_ROUNDS,
        cw / BENCH_ROUNDS as u64,
        cn / BENCH_ROUNDS as u64,
        cw / cn.max(1),
        (cw * 100 / cn.max(1)) % 100,
        Alerts(alerts)
    );
    ((cw / BENCH_ROUNDS as u64) as u32, (cn / BENCH_ROUNDS as u64) as u32)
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

    static NATIVE: StaticCell<Monitors> = StaticCell::new();
    let native = NATIVE.init(Monitors::new());
    let mut wasm = WasmMonitors::instantiate().unwrap();
    let (lo, hi) = wasm.linmem_range();
    info!("wasm instance up: linear memory {=u32:#x}..{=u32:#x}", lo, hi);

    let base_cc = read_cc();
    info!("internal temperature at boot: {} cC", base_cc);
    let (freeze, overheat, rate) = (500, base_cc + 300, 150);

    let mut dash = Dash::new(overheat, rate);
    let mut d = Dual { wasm: &mut wasm, native, mismatches: 0, calls: 0, last_cycles: (0, 0) };
    d.run("configure", |w| w.configure(freeze, overheat, rate), |n| n.configure(freeze, overheat, rate, 10));
    dash.bench_cycles = benchmark(&mut d, base_cc);

    // Fresh state for the live demo.
    d.wasm.reset();
    *d.native = Monitors::new();
    let cfg = d.run("configure", |w| w.configure(freeze, overheat, rate), |n| n.configure(freeze, overheat, rate, 10));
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
            mask |= d.run("door", |w| w.door_event(door_open, t), |n| n.door_event(door_open, t));
            info!("door {} -> {} [cycles wasm {} / native {}]",
                if door_open { "opened" } else { "closed" }, Alerts(mask), d.last_cycles.0, d.last_cycles.1);
        }
        last_button = pressed;

        if ticks % 5 == 0 {
            let cc = read_cc();
            let m = d.run("temp", |w| w.temp_reading(cc, t), |n| n.temp_reading(cc, t));
            let (cw, cn) = d.last_cycles;
            dash.push_temp(cc);
            dash.live_cycles = (cw, cn);
            redraw = true;
            mask |= d.run("tick", |w| w.tick(t), |n| n.tick(t)) | m;
            info!("{=u32:02}:{=u32:02}:{=u32:02} temp {} cC -> {} [cycles wasm {} / native {}] mismatches {}",
                (t / 3600) % 24, (t / 60) % 60, t % 60, cc, Alerts(mask), cw, cn, d.mismatches);
            green.toggle();
        }

        if redraw {
            dash.clock_s = t;
            dash.record(mask, t);
            dash.calls = d.calls;
            dash.mismatches = d.mismatches;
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
