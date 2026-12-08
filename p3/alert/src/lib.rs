//! wohl's own `wohl-alert` component: its glue `wasm_component.rs` is included unchanged, with the
//! WIT from `p3/wit/alert` (the functions marked `async`) and `p3-rt` standing in for `std`.
#![no_std]

extern crate alloc;
use alloc::string::String;
use p3_rt as _;

/// wohl's glue does `use std::sync::{Mutex, OnceLock};`.
mod std {
    pub mod sync {
        pub use p3_rt::{Mutex, OnceLock};
    }
}

pub mod wohl_alert_bindings {
    wit_bindgen::generate!({
        path: "../wit/alert",
        world: "wohl-alert-dispatcher",
        pub_export_macro: true,
        default_bindings_module: "crate::wohl_alert_bindings",
    });
}

include!("../../../third_party/wohl/crates/wohl-alert/src/wasm_component.rs");
