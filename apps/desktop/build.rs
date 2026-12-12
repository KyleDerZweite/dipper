fn main() {
    println!("cargo:rerun-if-env-changed=FEDER_BUILD_REVISION");
    let revision = std::env::var("FEDER_BUILD_REVISION").unwrap_or_else(|_| "unknown".into());
    println!("cargo:rustc-env=FEDER_BUILD_REVISION={revision}");
    tauri_build::build();
}
