use std::{env, path::PathBuf, process::Command};

const REVISION: &str = "0c7be696371069e0baa2515ed7aa08d5a5473aa6";

fn main() {
    println!("cargo:rerun-if-env-changed=FEDER_WHISPER_DIR");
    println!("cargo:rerun-if-changed=native/whisper_bridge.cpp");
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .file("native/whisper_bridge.cpp");
    if let Some(directory) = env::var_os("FEDER_WHISPER_DIR") {
        let directory = PathBuf::from(directory);
        let revision = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&directory)
            .output()
            .expect("inspect configured whisper.cpp revision");
        assert!(
            revision.status.success()
                && String::from_utf8_lossy(&revision.stdout).trim() == REVISION,
            "FEDER_WHISPER_DIR must contain exact pinned whisper.cpp revision {REVISION}"
        );
        let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        if target_os == "windows" {
            let candidates = [
                directory.join("build/src/Release"),
                directory.join("build/ggml/src/Release"),
                directory.join("build/ggml/src/ggml-vulkan/Release"),
                directory.join("build/bin/Release"),
                directory.join("build/bin"),
            ];
            let has_whisper = candidates.iter().any(|d| d.join("whisper.lib").exists());
            assert!(
                has_whisper,
                "configured whisper.cpp needs built Windows libraries under build/"
            );
            let is_static = !candidates.iter().any(|d| d.join("whisper.dll").exists());
            build
                .define("FEDER_HAS_WHISPER", None)
                .include(directory.join("include"))
                .include(directory.join("ggml/include"));
            build.compile("feder_whisper_bridge");
            for dir in candidates.iter().filter(|d| d.exists()) {
                println!("cargo:rustc-link-search=native={}", dir.display());
            }
            if is_static {
                for name in ["whisper", "ggml", "ggml-base", "ggml-cpu", "ggml-vulkan"] {
                    println!("cargo:rustc-link-lib=static={name}");
                }
                if let Some(vulkan_sdk) = env::var_os("VULKAN_SDK") {
                    let lib_dir = PathBuf::from(vulkan_sdk).join("Lib");
                    if lib_dir.exists() {
                        println!("cargo:rustc-link-search=native={}", lib_dir.display());
                    }
                }
                println!("cargo:rustc-link-lib=dylib=vulkan-1");
            } else {
                for name in ["whisper", "ggml", "ggml-base", "ggml-vulkan"] {
                    println!("cargo:rustc-link-lib=dylib={name}");
                }
            }
        } else {
            let library = directory.join("build/bin");
            assert!(
                library.join("libwhisper.so").exists()
                    && library.join("libggml-vulkan.so").exists(),
                "configured whisper.cpp needs matching shared Vulkan build/bin libraries"
            );
            build
                .define("FEDER_HAS_WHISPER", None)
                .include(directory.join("include"))
                .include(directory.join("ggml/include"));
            // cc emits the bridge first so downstream native symbols follow it in link order.
            build.compile("feder_whisper_bridge");
            println!("cargo:rustc-link-search=native={}", library.display());
            for name in ["whisper", "ggml", "ggml-base", "ggml-vulkan"] {
                println!("cargo:rustc-link-lib=dylib={name}");
            }
            if env::var("PROFILE").as_deref() == Ok("release") {
                println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/runtime/build/bin");
            } else {
                println!("cargo:rustc-link-arg=-Wl,-rpath,{}", library.display());
            }
        }
    } else {
        // Builds and public transport/audio tests remain possible without a native install.
        // Starting recognition reports an explicit unavailable-runtime failure.
        println!(
            "cargo:warning=FEDER_WHISPER_DIR unset; worker reports native runtime unavailable"
        );
        build.compile("feder_whisper_bridge");
    }
}
