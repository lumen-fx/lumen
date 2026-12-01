//! Whether a runtime taken from outside this build reads what this `lumenc`
//! writes.
//!
//! A runtime refuses an artifact in a format other than its own, and finds out
//! only once the app starts: in a browser, or on the machine a package for
//! another platform is shipped to. Every runtime carries the format it reads
//! (see [`lumen_ir::format_marker`]), so a build reads it off the files it
//! found and stops before writing anything when the two disagree. A runtime
//! with no marker predates the marker, and so reads an older format.

use std::path::Path;

use lumen_ir::artifact::FORMAT_VERSION;
use lumen_ir::format_marker;

use crate::package::release;

/// Which kind of runtime was found, for the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Runtime {
    /// The browser runtime `lumenc web` copies beside a site.
    Web,
    /// The shared library a package for another platform ships.
    Library,
    /// The link kit `lumenc package --static` replays.
    LinkKit,
}

impl Runtime {
    fn describe(self) -> &'static str {
        match self {
            Runtime::Web => "the web runtime",
            Runtime::Library => "the runtime library",
            Runtime::LinkKit => "the link kit",
        }
    }
}

/// Check the web runtime's wasm module at `wasm`.
pub(crate) fn check_web(wasm: &Path) -> Result<(), String> {
    let bytes = std::fs::read(wasm).map_err(|e| format!("read {}: {e}", wasm.display()))?;
    check(Runtime::Web, format_marker::read_wasm(&bytes), wasm)
}

/// Check the shared library at `library`.
pub(crate) fn check_library(library: &Path) -> Result<(), String> {
    let bytes = std::fs::read(library).map_err(|e| format!("read {}: {e}", library.display()))?;
    check(
        Runtime::Library,
        format_marker::read_library(&bytes),
        library,
    )
}

/// Compare the format a runtime at `place` reads, `found`, with the one this
/// `lumenc` writes.
pub(crate) fn check(runtime: Runtime, found: Option<u16>, place: &Path) -> Result<(), String> {
    if found == Some(FORMAT_VERSION) {
        return Ok(());
    }
    Err(mismatch(runtime, found, place))
}

/// The refusal: what each side reads, and the ways to supply a runtime that
/// matches.
fn mismatch(runtime: Runtime, found: Option<u16>, place: &Path) -> String {
    let what = runtime.describe();
    let reads = match found {
        Some(format) => format!("reads artifact format {format}"),
        None => "carries no artifact format marker, so it was built before runtimes recorded \
                 the format they read"
            .to_string(),
    };
    let kit = if runtime == Runtime::LinkKit {
        ", point LUMEN_LINK_KIT_DIR at a kit recorded from this build"
    } else {
        ""
    };
    let version = match release::built_release() {
        Some(built) => built.cache_name().to_string(),
        None => "<version>".to_string(),
    };
    format!(
        "this lumenc ({}) writes artifact format {FORMAT_VERSION}, and {what} at {} {reads}. \
         It could not run what this lumenc builds, so nothing was written. Use {what} from the \
         same release or build as this lumenc: pass --lib-dir at a directory holding it, set \
         LUMEN_LIB_DIR to one{kit}, or install a toolchain whose lumenc and runtime come from \
         one release with `install.sh --version {version}`.",
        release::current(),
        place.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runtime_in_this_format_passes() {
        assert_eq!(
            check(Runtime::Web, Some(FORMAT_VERSION), Path::new("x")),
            Ok(())
        );
    }

    /// The refusal names both formats and every way round it.
    #[test]
    fn a_runtime_in_another_format_is_refused_with_the_ways_round_it() {
        let error = check(
            Runtime::Library,
            Some(FORMAT_VERSION - 1),
            Path::new("/cache/0.0.12/linux-aarch64/liblumen.so"),
        )
        .expect_err("another format");
        for needle in [
            &format!("writes artifact format {FORMAT_VERSION}"),
            &format!("reads artifact format {}", FORMAT_VERSION - 1),
            "/cache/0.0.12/linux-aarch64/liblumen.so",
            "--lib-dir",
            "LUMEN_LIB_DIR",
            "install.sh --version",
            "nothing was written",
        ] {
            assert!(error.contains(needle), "{needle:?} missing from {error}");
        }
    }

    /// A runtime from before the marker reads an older format, and says why
    /// it was refused.
    #[test]
    fn a_runtime_with_no_marker_is_refused() {
        let error = check(Runtime::Web, None, Path::new("lumen-web.wasm")).expect_err("no marker");
        assert!(error.contains("no artifact format marker"), "{error}");
    }

    /// A kit can also be named by its own variable, so its refusal says so.
    #[test]
    fn a_kit_refusal_names_the_kit_variable() {
        let error = check(Runtime::LinkKit, Some(1), Path::new("kit")).expect_err("old kit");
        assert!(error.contains("LUMEN_LINK_KIT_DIR"), "{error}");
        let error = check(Runtime::Web, Some(1), Path::new("web")).expect_err("old runtime");
        assert!(!error.contains("LUMEN_LINK_KIT_DIR"), "{error}");
    }

    /// The marker a stand-in library carries is the marker the check reads.
    #[test]
    fn a_library_file_is_read_for_its_marker() {
        let dir = std::env::temp_dir().join(format!("lumenc-format-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch");
        let good = dir.join("good.so");
        let mut bytes = b"stand-in ".to_vec();
        bytes.extend_from_slice(&format_marker::LIBRARY_MARKER);
        std::fs::write(&good, &bytes).expect("write");
        assert_eq!(check_library(&good), Ok(()));
        let old = dir.join("old.so");
        std::fs::write(&old, b"stand-in").expect("write");
        assert!(check_library(&old).is_err());
        let wasm = dir.join("lumen-web.wasm");
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.extend_from_slice(&format_marker::wasm_section(FORMAT_VERSION));
        std::fs::write(&wasm, &module).expect("write");
        assert_eq!(check_web(&wasm), Ok(()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
