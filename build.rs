fn main() {
    println!("cargo:rerun-if-changed=windows/lynx-stream.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc") {
        let manifest = format!("{}/windows/lynx-stream.manifest", env!("CARGO_MANIFEST_DIR"));
        println!("cargo:rustc-link-arg-bin=lynx-stream=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=lynx-stream=/MANIFESTINPUT:{manifest}");
    }
}
