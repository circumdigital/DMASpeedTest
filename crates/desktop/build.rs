fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=../../assets/images/logo-windows.ico");
    println!("cargo:rerun-if-changed=../../assets/images/logo.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for("app.rc", ["dma-speed-test"], embed_resource::NONE)
            .manifest_required()
            .expect("Failed to embed the application icon");
    }
}
