use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=OPUS_LIB_DIR");
    println!("cargo:rerun-if-env-changed=OPUS_LINK_DYNAMIC");

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("OPUS_LIB_DIR") {
        if !dir.trim().is_empty() {
            search_dirs.push(PathBuf::from(dir));
        }
    } else {
        for candidate in [
            "/opt/homebrew/opt/opus/lib",
            "/opt/homebrew/lib",
            "/usr/local/opt/opus/lib",
            "/usr/local/lib",
        ] {
            let p = Path::new(candidate);
            if p.exists() {
                search_dirs.push(p.to_path_buf());
            }
        }
    }

    let mut found_static_dir: Option<PathBuf> = None;
    for dir in &search_dirs {
        println!("cargo:rustc-link-search=native={}", dir.display());
        if found_static_dir.is_none() && dir.join("libopus.a").is_file() {
            found_static_dir = Some(dir.clone());
        }
    }

    let force_dynamic = std::env::var("OPUS_LINK_DYNAMIC")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false);

    if !force_dynamic && found_static_dir.is_some() {
        // Static-link libopus.a so distributed macOS .app/.dmg bundles never
        // depend on a machine-local /opt/homebrew/opt/opus/lib/libopus.0.dylib.
        println!("cargo:rustc-link-lib=static=opus");
    } else {
        println!("cargo:rustc-link-lib=opus");
    }
}
