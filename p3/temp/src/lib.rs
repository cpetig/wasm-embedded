//! wohl's own `wohl-temp` component: its glue `wasm_component.rs` is included unchanged, with the
//! WIT from `p3/wit/temp` (the functions marked `async`) and `p3-rt` standing in for `std`.
#![no_std]

extern crate alloc;
use alloc::{string::String, vec::Vec};
use p3_rt as _;

/// wohl's glue does `use std::sync::{Mutex, OnceLock};`.
mod std {
    pub mod sync {
        pub use p3_rt::{Mutex, OnceLock};
    }
}

pub mod wohl_temp_bindings {
    wit_bindgen::generate!({
        path: "../wit/temp",
        world: "wohl-temperature",
        pub_export_macro: true,
        default_bindings_module: "crate::wohl_temp_bindings",
    });
}

include!("../../../third_party/wohl/crates/wohl-temp/src/wasm_component.rs");
