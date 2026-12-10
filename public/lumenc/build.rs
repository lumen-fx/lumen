//! Puts the candela standard library beside a `lumenc` installed from
//! crates.io; see `src/script_library_install.rs`. In a checkout it does
//! nothing.
//!
//! Also records which candela the build links, read from the lock it resolved
//! against (`src/linked_candela.rs`): its version as `LUMENC_CANDELA_VERSION`
//! and the release its compiler was pinned at as `LUMENC_CANDELA_RELEASE`.
//!
//! The published `lumenc` runs the candela host's build script ahead of this
//! one (tools/release/bundle-crate.py), so the tree is staged by the time this
//! looks for it.

use std::path::PathBuf;

#[path = "src/linked_candela.rs"]
mod linked_candela;
#[path = "src/script_library_install.rs"]
mod script_library_install;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_INSTALL_ROOT");

    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("cargo always sets CARGO_MANIFEST_DIR"),
    );
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("cargo always sets OUT_DIR"));

    let lock = linked_candela::find_lock(&manifest_dir).unwrap_or_else(|| {
        panic!(
            "lumenc: no Cargo.lock at or above {}, so which candela this build links \
             cannot be read",
            manifest_dir.display()
        )
    });
    println!("cargo:rerun-if-changed={}", lock.display());
    let text = std::fs::read_to_string(&lock)
        .unwrap_or_else(|e| panic!("lumenc: read {}: {e}", lock.display()));
    let version = linked_candela::locked_version(&text, linked_candela::CANDELA_CRATE)
        .unwrap_or_else(|why| panic!("lumenc: {}: {why}", lock.display()));
    println!("cargo:rustc-env=LUMENC_CANDELA_VERSION={version}");
    let compiler = linked_candela::locked(&text, linked_candela::COMPILER_CRATE)
        .unwrap_or_else(|why| panic!("lumenc: {}: {why}", lock.display()));
    println!(
        "cargo:rustc-env=LUMENC_CANDELA_RELEASE={}",
        compiler.release()
    );
    if let Err(cause) =
        script_library_install::place(&manifest_dir, &out_dir, |key: &str| std::env::var_os(key))
    {
        println!(
            "cargo:warning=lumenc: {}",
            script_library_install::not_placed(&cause)
        );
    }
}
