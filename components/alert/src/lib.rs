//! Component `alert`: wohl-alert's dispatcher behind the `alert` interface.
#![no_std]

extern crate monitors_cm_rt;

use core::ptr::addr_of_mut;
use exports::wasm_embedded::monitors::alert::Guest;
use monitors_core::AlertPart;

wit_bindgen::generate!({ world: "alert-dispatcher", path: "../../wit" });

static mut STATE: Option<AlertPart> = None;

fn state() -> &'static mut AlertPart {
    // SAFETY: components are single-threaded and not reentrant.
    unsafe { (*addr_of_mut!(STATE)).get_or_insert_with(AlertPart::default) }
}

struct Component;

impl Guest for Component {
    fn subscribe(zone: u32, alert_type: u8, channel: u8) -> bool {
        state().subscribe(zone, alert_type, channel)
    }
    fn dispatch(zone: u32, alert_type: u8, time_s: u32) -> bool {
        state().dispatch(zone, alert_type, time_s)
    }
    fn clear_expired(time_s: u32) {
        state().clear_expired(time_s)
    }
}

export!(Component);

