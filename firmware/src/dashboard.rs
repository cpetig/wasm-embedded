//! The LCD dashboard: live monitor state on top, the native / AoT-wasm / wasmi comparison below.

use core::fmt::Write;

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::iso_8859_1::{FONT_6X10, FONT_9X15_BOLD, FONT_10X20};
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line, PrimitiveStyle, Rectangle, RoundedRectangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use heapless::String;
use monitors_core::*;

use crate::display::{Canvas, Pal, W};
use crate::synth_abi::{AOT_TEXT_BYTES, WASM_BYTES};
use crate::{AOT, ENGINES, NATIVE, P3, WAMR_INTERP, WAMR_RAM, WAMR_XIP, WASMI, WASMTIME};

const HISTORY: usize = 110;
/// An alert indicator stays lit this long after the alert fired.
const ALERT_HOLD_S: u32 = 10;
const CPU_MHZ: u32 = 168;

const ALERTS: [(u32, &str); 6] = [
    (A_FREEZE, "freeze"),
    (A_OVERHEAT, "overheat"),
    (A_RAPID_DROP, "rapid drop"),
    (A_RAPID_RISE, "rapid rise"),
    (A_DOOR_OPEN_TOO_LONG, "door too long"),
    (A_DOOR_OPENED_AT_NIGHT, "door at night"),
];

pub struct Dash {
    history: [i32; HISTORY],
    len: usize,
    pub temp_cc: i32,
    pub overheat_cc: i32,
    pub rate_cc: i32,
    pub clock_s: u32,
    pub door_open: bool,
    pub door_since: u32,
    last_seen: [Option<u32>; ALERTS.len()],
    last_event: Option<(u32, u32)>,
    /// Cycles of the last live temperature call, indexed by NATIVE / AOT / WASMI.
    pub live_cycles: [u32; ENGINES],
    /// Average cycles per temperature call in the boot benchmark, same indexing.
    pub bench_cycles: [u32; ENGINES],
    pub calls: u32,
    pub mismatches: u32,
}

impl Dash {
    pub fn new(overheat_cc: i32, rate_cc: i32) -> Self {
        Dash {
            history: [0; HISTORY],
            len: 0,
            temp_cc: 0,
            overheat_cc,
            rate_cc,
            clock_s: 0,
            door_open: false,
            door_since: 0,
            last_seen: [None; ALERTS.len()],
            last_event: None,
            live_cycles: [0; ENGINES],
            bench_cycles: [0; ENGINES],
            calls: 0,
            mismatches: 0,
        }
    }

    pub fn push_temp(&mut self, cc: i32) {
        self.temp_cc = cc;
        if self.len == HISTORY {
            self.history.copy_within(1.., 0);
            self.len -= 1;
        }
        self.history[self.len] = cc;
        self.len += 1;
    }

    /// Record the alert mask returned by the monitors at time `t`.
    pub fn record(&mut self, mask: u32, t: u32) {
        let mut any = false;
        for (i, (bit, _)) in ALERTS.iter().enumerate() {
            if mask & bit != 0 {
                self.last_seen[i] = Some(t);
                any = true;
            }
        }
        if any {
            self.last_event = Some((t, mask));
        }
    }

    pub fn draw(&self, c: &mut Canvas<'_>) {
        c.clear(Pal::BG).unwrap();
        self.header(c);
        self.temperature(c, 30);
        self.door(c, 132);
        self.alerts(c, 158);
        self.performance(c, 228);
    }

    fn header(&self, c: &mut Canvas<'_>) {
        fill(c, 0, 0, W as u32, 24, Pal::WASM);
        text(c, "wohl monitors", 6, 5, &FONT_9X15_BOLD, Pal::FG);
        let t = self.clock_s;
        let mut s: String<16> = String::new();
        let _ = write!(s, "{:02}:{:02}:{:02}", (t / 3600) % 24, (t / 60) % 60, t % 60);
        text_right(c, &s, W as i32 - 6, 5, &FONT_9X15_BOLD, Pal::FG);
    }

    fn temperature(&self, c: &mut Canvas<'_>, y: i32) {
        text(c, "TEMPERATURE  MCU sensor", 8, y + 4, &FONT_6X10, Pal::DIM);
        let mut s: String<16> = String::new();
        let _ = write!(s, "{}", Centi(self.temp_cc));
        let _ = s.push_str("°C");
        let hot = self.temp_cc >= self.overheat_cc;
        text_right(c, &s, W as i32 - 8, y, &FONT_10X20, if hot { Pal::RED } else { Pal::FG });

        // Graph of the last HISTORY readings, auto-scaled to include the overheat threshold.
        let (gx, gy, gw, gh) = (8, y + 24, 224, 56);
        fill(c, gx, gy, gw as u32, gh as u32, Pal::PANEL);
        let samples = &self.history[..self.len];
        let lo = samples.iter().copied().min().unwrap_or(0).min(self.overheat_cc) - 40;
        let hi = samples.iter().copied().max().unwrap_or(0).max(self.overheat_cc) + 40;
        let y_of = |v: i32| gy + gh - 2 - (v - lo) * (gh - 4) / (hi - lo).max(1);
        let ty = y_of(self.overheat_cc);
        for x in (gx..gx + gw).step_by(6) {
            Line::new(Point::new(x, ty), Point::new(x + 2, ty)).into_styled(PrimitiveStyle::with_stroke(Pal::RED, 1)).draw(c).unwrap();
        }
        for (i, pair) in samples.windows(2).enumerate() {
            let x = gx + 2 + i as i32 * 2;
            Line::new(Point::new(x, y_of(pair[0])), Point::new(x + 2, y_of(pair[1])))
                .into_styled(PrimitiveStyle::with_stroke(Pal::CYAN, 1))
                .draw(c)
                .unwrap();
        }
        let mut s: String<48> = String::new();
        let _ = write!(s, "overheat {}°C   rapid rise >{}°C", Centi(self.overheat_cc), Centi(self.rate_cc));
        text(c, &s, 8, gy + gh + 3, &FONT_6X10, Pal::DIM);
    }

    fn door(&self, c: &mut Canvas<'_>, y: i32) {
        text(c, "DOOR  (USER button)", 8, y + 6, &FONT_6X10, Pal::DIM);
        let mut s: String<24> = String::new();
        let color = if self.door_open {
            let _ = write!(s, "OPEN {} s", self.clock_s.saturating_sub(self.door_since));
            Pal::AMBER
        } else {
            let _ = s.push_str("CLOSED");
            Pal::GREEN
        };
        RoundedRectangle::with_equal_corners(Rectangle::new(Point::new(140, y), Size::new(92, 20)), Size::new(6, 6))
            .into_styled(PrimitiveStyle::with_fill(color))
            .draw(c)
            .unwrap();
        text_center(c, &s, 186, y + 5, &FONT_6X10, Pal::BG);
    }

    fn alerts(&self, c: &mut Canvas<'_>, y: i32) {
        text(c, "ALERTS", 8, y, &FONT_6X10, Pal::DIM);
        for (i, (_, name)) in ALERTS.iter().enumerate() {
            let (x, yy) = (8 + (i as i32 % 2) * 116, y + 14 + (i as i32 / 2) * 16);
            let active = self.last_seen[i].is_some_and(|t| self.clock_s.saturating_sub(t) < ALERT_HOLD_S);
            Circle::new(Point::new(x, yy), 10)
                .into_styled(PrimitiveStyle::with_fill(if active { Pal::RED } else { Pal::GRID }))
                .draw(c)
                .unwrap();
            text(c, name, x + 16, yy, &FONT_6X10, if active { Pal::FG } else { Pal::DIM });
        }
        let mut s: String<48> = String::new();
        match self.last_event {
            Some((t, mask)) => {
                let _ = write!(s, "last {:02}:{:02}:{:02}", (t / 3600) % 24, (t / 60) % 60, t % 60);
                if let Some((_, name)) = ALERTS.iter().find(|(b, _)| mask & b != 0) {
                    let _ = write!(s, " {}", name);
                }
                let _ = s.push_str(if mask & A_SENT != 0 { " -> sent" } else { " (dedup)" });
            }
            None => {
                let _ = s.push_str("no alerts yet");
            }
        }
        text(c, &s, 8, y + 62, &FONT_6X10, Pal::DIM);
    }

    fn performance(&self, c: &mut Canvas<'_>, y: i32) {
        fill(c, 0, y - 4, W as u32, 1, Pal::GRID);
        text(c, "CYCLES / TEMPERATURE CALL", 8, y, &FONT_6X10, Pal::DIM);
        let cyc = self.live_cycles;
        let max = cyc.iter().copied().max().unwrap_or(1).max(1);
        let rows = [
            ("native", NATIVE, Pal::RUST),
            ("AoT wasm", AOT, Pal::WASM),
            ("wasmi", WASMI, Pal::CYAN),
            ("wasmtime", WASMTIME, Pal::AMBER),
            ("wohl P3", P3, Pal::GREEN),
        ];
        for (row, (label, e, color)) in rows.into_iter().enumerate() {
            let yy = y + 11 + row as i32 * 10;
            text(c, label, 8, yy, &FONT_6X10, Pal::FG);
            if cyc[e] == 0 {
                text_right(c, "not built in", W as i32 - 8, yy, &FONT_6X10, Pal::DIM);
                continue;
            }
            // Linear scale: the slowest engine sets the width.
            fill(c, 62, yy, 1 + (cyc[e] as u64 * 112 / max as u64) as u32, 8, color);
            let mut s: String<24> = String::new();
            let _ = write!(s, "{} us", cyc[e] / CPU_MHZ);
            text_right(c, &s, W as i32 - 8, yy, &FONT_6X10, Pal::FG);
        }
        let b = self.bench_cycles;
        let mut s: String<48> = String::new();
        let _ = s.push_str("x nat.");
        for (name, e) in [("AoT", AOT), ("wasmi", WASMI), ("wt", WASMTIME), ("P3", P3)] {
            if b[e] != 0 {
                let x10 = b[e] as u64 * 10 / b[NATIVE].max(1) as u64;
                if x10 >= 100 {
                    let _ = write!(s, " {} {}", name, x10 / 10);
                } else {
                    let _ = write!(s, " {} {}.{}", name, x10 / 10, x10 % 10);
                }
            }
        }
        text(c, &s, 8, y + 61, &FONT_6X10, Pal::DIM);
        // WAMR (boot benchmark only, no live bar) takes the place of the code sizes.
        let mut s: String<48> = String::new();
        if [WAMR_XIP, WAMR_RAM, WAMR_INTERP].iter().any(|&e| b[e] != 0) {
            let _ = s.push_str("WAMR");
            for (name, e) in [("xip", WAMR_XIP), ("ram", WAMR_RAM), ("interp", WAMR_INTERP)] {
                if b[e] != 0 {
                    let x10 = b[e] as u64 * 10 / b[NATIVE].max(1) as u64;
                    let _ = write!(s, " {} {}.{}", name, x10 / 10, x10 % 10);
                }
            }
        } else {
            let _ = write!(s, "wasm {} B -> Thumb-2 {} B (synth)", WASM_BYTES, AOT_TEXT_BYTES);
        }
        text(c, &s, 8, y + 71, &FONT_6X10, Pal::DIM);
        let mut s: String<48> = String::new();
        let _ = write!(s, "diff-check {} calls, {} mismatch", self.calls, self.mismatches);
        text(c, &s, 8, y + 81, &FONT_6X10, if self.mismatches == 0 { Pal::GREEN } else { Pal::RED });
    }
}

/// Centidegrees formatted as degrees with two decimals.
struct Centi(i32);
impl core::fmt::Display for Centi {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let v = self.0.unsigned_abs();
        write!(f, "{}{}.{:02}", sign, v / 100, v % 100)
    }
}

fn fill(c: &mut Canvas<'_>, x: i32, y: i32, w: u32, h: u32, color: Pal) {
    c.fill_solid(&Rectangle::new(Point::new(x, y), Size::new(w, h)), color).unwrap();
}

fn text_aligned(c: &mut Canvas<'_>, s: &str, x: i32, y: i32, font: &'static embedded_graphics::mono_font::MonoFont<'static>, color: Pal, alignment: Alignment) {
    let style = TextStyleBuilder::new().baseline(Baseline::Top).alignment(alignment).build();
    Text::with_text_style(s, Point::new(x, y), MonoTextStyle::new(font, color), style).draw(c).unwrap();
}

fn text(c: &mut Canvas<'_>, s: &str, x: i32, y: i32, font: &'static embedded_graphics::mono_font::MonoFont<'static>, color: Pal) {
    text_aligned(c, s, x, y, font, color, Alignment::Left);
}

fn text_right(c: &mut Canvas<'_>, s: &str, x: i32, y: i32, font: &'static embedded_graphics::mono_font::MonoFont<'static>, color: Pal) {
    text_aligned(c, s, x, y, font, color, Alignment::Right);
}

fn text_center(c: &mut Canvas<'_>, s: &str, x: i32, y: i32, font: &'static embedded_graphics::mono_font::MonoFont<'static>, color: Pal) {
    text_aligned(c, s, x, y, font, color, Alignment::Center);
}
