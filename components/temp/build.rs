//! Shadow-stack size of this wasm module: 13312 bytes.
//!
//! The temperature component itself needs up to 12 KiB (peak frame 10224 B: wohl-temp's monitor
//! state is built on the stack). meld's `--share-stack` gives all components ONE stack region,
//! sized by the largest declaration, while the hub (1 KiB budget) calls into this component. So
//! this declaration also covers the hub's budget: 12288 + 1024.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        println!("cargo:rustc-link-arg=-zstack-size=13312");
        // meld needs the final addresses with their relocations to rebase this component.
        println!("cargo:rustc-link-arg=--emit-relocs");
    }
}
