//! Embeds the application manifest and the files to install.
//!
//! The payload is whatever lies under `dist/payload` (or `VCAM_PAYLOAD`), laid out exactly as it
//! should land inside the OBS folder. `tools/build.ps1` fills that directory before building the
//! installer; without it the installer still compiles, with an empty payload, so `cargo check`
//! and the tests work on a fresh checkout.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use embed_manifest::manifest::{ActiveCodePage, DpiAwareness, ExecutionLevel, SupportedOS};
use embed_manifest::{embed_manifest, new_manifest};

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect(root, &path, out);
        } else if let Ok(relative) = path.strip_prefix(root) {
            out.push((relative.to_string_lossy().replace('\\', "/"), path));
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=VCAM_PAYLOAD");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let manifest = new_manifest("OXOPOHA.ObsVirtualCam.Setup")
            .requested_execution_level(ExecutionLevel::RequireAdministrator)
            .dpi_awareness(DpiAwareness::PerMonitorV2)
            .active_code_page(ActiveCodePage::Utf8)
            .supported_os(SupportedOS::Windows10..=SupportedOS::Windows10);
        embed_manifest(manifest).expect("embed manifest");
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let payload = std::env::var_os("VCAM_PAYLOAD").map(PathBuf::from).unwrap_or_else(|| manifest_dir.join("../../dist/payload"));
    println!("cargo:rerun-if-changed={}", payload.display());

    let mut files = Vec::new();
    if let Ok(root) = payload.canonicalize() {
        collect(&root, &root, &mut files);
    }
    if files.is_empty() {
        println!("cargo:warning=no payload at {}; this installer build will have nothing to install", payload.display());
    }

    let mut code = String::from("/// Files to install: (path inside the OBS folder, contents).\npub static FILES: &[(&str, &[u8])] = &[\n");
    for (relative, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        writeln!(code, "    ({relative:?}, include_bytes!(r#\"{}\"#)),", path.display()).unwrap();
    }
    code.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("payload.rs");
    std::fs::write(out, code).expect("write payload.rs");
}
