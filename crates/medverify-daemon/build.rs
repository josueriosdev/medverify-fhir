//! Records the target, profile and a SHA-256 of the verifier's sources in the engine build
//! string that receipts sign, so two different verifier revisions never share an identity.
//! Line endings are normalized so Windows and Linux checkouts of one revision agree.

use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

fn collect(path: &Path, files: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut entries: Vec<_> = fs::read_dir(path)
            .expect("readable source directory")
            .map(|entry| entry.expect("directory entry").path())
            .collect();
        entries.sort();
        for entry in entries {
            collect(&entry, files);
        }
    } else if path.is_file() {
        files.push(path.to_path_buf());
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let root = manifest.join("../..");
    let inputs = [
        "Cargo.lock",
        "Cargo.toml",
        "crates/medverify-core/Cargo.toml",
        "crates/medverify-core/src",
        "crates/medverify-daemon/Cargo.toml",
        "crates/medverify-daemon/build.rs",
        "crates/medverify-daemon/src",
        "data/eval/index_pins.json",
        "policy",
    ];
    let mut files = Vec::new();
    for input in inputs {
        let path = root.join(input);
        println!("cargo:rerun-if-changed={}", path.display());
        collect(&path, &mut files);
    }
    let mut hash = Sha256::new();
    for file in &files {
        let name = file
            .strip_prefix(&root)
            .expect("input under the workspace")
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let bytes = fs::read(file).expect("readable source file");
        let mut normalized = Vec::with_capacity(bytes.len());
        let mut iter = bytes.iter().peekable();
        while let Some(&byte) = iter.next() {
            if byte == b'\r' && iter.peek() == Some(&&b'\n') {
                continue;
            }
            normalized.push(byte);
        }
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name.as_bytes());
        hash.update((normalized.len() as u64).to_be_bytes());
        hash.update(&normalized);
    }
    let digest: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".to_owned());
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "unknown".to_owned());
    println!(
        "cargo:rustc-env=MEDVERIFY_ENGINE_BUILD=medverify-daemon {} {target} {profile} src-sha256:{digest}",
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default()
    );
}
