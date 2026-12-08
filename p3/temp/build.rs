//! Shadow-stack size of this component: 16384 bytes. wohl-temp's monitor state is built on the stack (peak frame about 10 KiB in the scalar component).
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        println!("cargo:rustc-link-arg=-zstack-size=16384");
    }
}
