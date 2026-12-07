//! Component `temp`: wohl-temp behind the `temp` interface.
#![no_std]

extern crate monitors_cm_rt;

use core::ptr::addr_of_mut;
use exports::wasm_embedded::monitors::temp::Guest;
use monitors_core::TempPart;

wit_bindgen::generate!({ world: "temp-monitor", path: "../../wit" });

static mut STATE: Option<TempPart> = None;

fn state() -> &'static mut TempPart {
    // SAFETY: components are single-threaded and not reentrant.
    unsafe { (*addr_of_mut!(STATE)).get_or_insert_with(TempPart::default) }
}

struct Component;

impl Guest for Component {
    fn configure(freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> bool {
        state().configure(freeze_cc, overheat_cc, rate_cc)
    }
    fn reading(value_cc: i32, time_s: u32) -> u32 {
        state().reading(value_cc, time_s)
    }
}

export!(Component);

