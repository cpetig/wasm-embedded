//! Shadow-stack size of this wasm module: 12288 bytes (peak frame 10224 B: wohl-temp's monitor state is built on the stack).
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        println!("cargo:rustc-link-arg=-zstack-size=12288");
        // meld needs the final addresses with their relocations to rebase this component.
        println!("cargo:rustc-link-arg=--emit-relocs");
    }
}
