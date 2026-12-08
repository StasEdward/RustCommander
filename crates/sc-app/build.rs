fn main() {
    println!("cargo:rerun-if-changed=../../resources/app.rc");
    println!("cargo:rerun-if-changed=../../resources/app.manifest");
    println!("cargo:rerun-if-changed=../../resources/app.ico");
    // The manifest is mandatory on Windows: without it we silently get Common Controls v5
    // and no Per-Monitor V2 DPI awareness. Fail the build instead of shipping that.
    embed_resource::compile("../../resources/app.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
