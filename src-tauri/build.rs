use std::fs;
use std::path::{Path, PathBuf};

fn verify_no_python_bytecode(dir: &Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let entries = fs::read_dir(dir).unwrap_or_else(|err| {
        panic!("failed to read platform directory {}: {err}", dir.display());
    });
    for entry in entries {
        let entry = entry.unwrap_or_else(|err| {
            panic!(
                "failed to read entry in platform directory {}: {err}",
                dir.display()
            );
        });
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).unwrap_or_else(|err| {
            panic!("failed to stat platform entry {}: {err}", path.display());
        });
        if meta.file_type().is_symlink() {
            panic!(
                "platform/ contains forbidden symlink {}; remove it before building",
                path.display()
            );
        }
        if meta.is_dir() {
            if path.file_name().is_some_and(|name| name == "__pycache__") {
                panic!(
                    "platform/ contains Python bytecode directory {}; remove __pycache__ before building",
                    path.display()
                );
            }
            verify_no_python_bytecode(&path);
        } else if meta.is_file()
            && matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("pyc" | "pyo")
            )
        {
            panic!(
                "platform/ contains Python bytecode artifact {}; remove it before building",
                path.display()
            );
        }
    }
}

fn verify_platform_has_no_python_bytecode() {
    if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
        let platform_dir = PathBuf::from(manifest_dir).join("../platform");
        if platform_dir.is_dir() {
            verify_no_python_bytecode(&platform_dir);
        }
    }
}

fn main() {
    verify_platform_has_no_python_bytecode();
    tauri_build::build();

    // Windows: Embed Common Controls v6 manifest for test binaries
    //
    // When running `cargo test`, the generated test executables don't include
    // the standard Tauri application manifest. Without Common Controls v6,
    // `tauri::test` calls fail with STATUS_ENTRYPOINT_NOT_FOUND.
    //
    // This workaround:
    // 1. Embeds the manifest into test binaries via /MANIFEST:EMBED
    // 2. Uses /MANIFEST:NO for the main binary to avoid duplicate resources
    //    (Tauri already handles manifest embedding for the app binary)
    #[cfg(target_os = "windows")]
    {
        let manifest_path = std::path::PathBuf::from(
            std::env::var("CARGO_MANIFEST_DIR").expect("missing CARGO_MANIFEST_DIR"),
        )
        .join("common-controls.manifest");
        let manifest_arg = format!("/MANIFESTINPUT:{}", manifest_path.display());

        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg={}", manifest_arg);
        // Avoid duplicate manifest resources in binary builds.
        println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
        println!("cargo:rerun-if-changed={}", manifest_path.display());
    }
}
