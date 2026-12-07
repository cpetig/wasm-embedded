//! Shadow-stack size of this wasm module: 1024 bytes (the module touches no shadow stack today).
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        println!("cargo:rustc-link-arg=-zstack-size=1024");
        // meld needs the final addresses with their relocations to rebase this component.
        println!("cargo:rustc-link-arg=--emit-relocs");
    }
}
