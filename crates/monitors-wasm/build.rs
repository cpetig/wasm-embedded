//! Shadow-stack size of this wasm module: 16384 bytes (one module, all three engines).
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        println!("cargo:rustc-link-arg=-zstack-size=16384");
    }
}
