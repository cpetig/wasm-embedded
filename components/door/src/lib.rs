//! Component `door`: wohl-door behind the `door` interface.
#![no_std]

extern crate monitors_cm_rt;

use core::ptr::addr_of_mut;
use exports::wasm_embedded::monitors::door::Guest;
use monitors_core::DoorPart;

wit_bindgen::generate!({ world: "door-monitor", path: "../../wit" });

static mut STATE: Option<DoorPart> = None;

fn state() -> &'static mut DoorPart {
    // SAFETY: components are single-threaded and not reentrant.
    unsafe { (*addr_of_mut!(STATE)).get_or_insert_with(DoorPart::default) }
}

struct Component;

impl Guest for Component {
    fn configure(max_open_s: u32) -> bool {
        state().configure(max_open_s)
    }
    fn event(open: bool, time_s: u32) -> u32 {
        state().event(open, time_s)
    }
    fn check_timeouts(time_s: u32) -> u32 {
        state().check_timeouts(time_s)
    }
}

export!(Component);

