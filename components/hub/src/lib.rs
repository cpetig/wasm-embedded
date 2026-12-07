//! Component `hub`: the stateless glue of `monitors-core`, with the three monitors as imports.
#![no_std]

extern crate monitors_cm_rt;

use exports::wasm_embedded::monitors::monitors::Guest;
use monitors_core::{DOOR_MAX_OPEN_S, Hub, Parts};
use wasm_embedded::monitors::{alert, door, temp};

wit_bindgen::generate!({ world: "hub", path: "../../wit" });

/// Every part is an import of this component.
#[derive(Default)]
struct Imports;

impl Parts for Imports {
    fn temp_configure(&mut self, f: i32, o: i32, r: i32) -> bool {
        temp::configure(f, o, r)
    }
    fn temp_reading(&mut self, v: i32, t: u32) -> u32 {
        temp::reading(v, t)
    }
    fn door_configure(&mut self, m: u32) -> bool {
        door::configure(m)
    }
    fn door_event(&mut self, open: bool, t: u32) -> u32 {
        door::event(open, t)
    }
    fn door_check_timeouts(&mut self, t: u32) -> u32 {
        door::check_timeouts(t)
    }
    fn alert_subscribe(&mut self, z: u32, a: u8, c: u8) -> bool {
        alert::subscribe(z, a, c)
    }
    fn alert_dispatch(&mut self, z: u32, a: u8, t: u32) -> bool {
        alert::dispatch(z, a, t)
    }
    fn alert_clear_expired(&mut self, t: u32) {
        alert::clear_expired(t)
    }
}

struct Component;

impl Guest for Component {
    /// The door timeout is the fixed `DOOR_MAX_OPEN_S`, keeping every export within the
    /// firmware's three-argument trampoline.
    fn configure(freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> u32 {
        Hub(Imports).configure(freeze_cc, overheat_cc, rate_cc, DOOR_MAX_OPEN_S)
    }
    fn temp(value_cc: i32, time_s: u32) -> u32 {
        Hub(Imports).temp_reading(value_cc, time_s)
    }
    fn door(open: bool, time_s: u32) -> u32 {
        Hub(Imports).door_event(open, time_s)
    }
    fn tick(time_s: u32) -> u32 {
        Hub(Imports).tick(time_s)
    }
}

export!(Component);

