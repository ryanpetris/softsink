fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/windows/softsink.rc");
    println!("cargo:rerun-if-changed=packaging/windows/softsink.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for(
            "packaging/windows/softsink.rc",
            ["softsink"],
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("Could not embed the Softsink icon");
    }
}
