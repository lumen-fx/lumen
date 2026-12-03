//! The file names Lumen's shared libraries take on each operating system, in
//! one table: packaging, bundling and the launcher's library search all read
//! them from here. The names only packaging needs build with it.

/// The operating system a build runs on. Everything platform-specific about a
/// library's file name follows from this, not from the architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Os {
    Linux,
    Macos,
    Windows,
}

impl Os {
    /// The system this `lumenc` was built for.
    pub(crate) const fn host() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        }
    }

    /// The prefix and the extension around a shared library's name:
    /// `lib<name>.so`, `lib<name>.dylib`, `<name>.dll`.
    #[cfg(all(feature = "runtime-parse", feature = "dev-run", feature = "package"))]
    pub(crate) const fn library_affixes(self) -> (&'static str, &'static str) {
        match self {
            Os::Linux => ("lib", ".so"),
            Os::Macos => ("lib", ".dylib"),
            Os::Windows => ("", ".dll"),
        }
    }

    /// The C library an app opens, which is the `lumen` crate's.
    pub(crate) const fn c_library(self) -> &'static str {
        match self {
            Os::Linux => "liblumen.so",
            Os::Macos => "liblumen.dylib",
            Os::Windows => "lumen.dll",
        }
    }

    /// The shared engine the C library links on Linux and macOS. Windows has
    /// the engine inside the C library and never asks, but the name is the
    /// one cargo would write.
    #[cfg(all(feature = "runtime-parse", feature = "dev-run", feature = "package"))]
    pub(crate) const fn engine_library(self) -> &'static str {
        match self {
            Os::Linux => "liblumen_engine.so",
            Os::Macos => "liblumen_engine.dylib",
            Os::Windows => "lumen_engine.dll",
        }
    }

    /// What the shared Rust standard library's file name starts and ends with
    /// around the hash rustc puts in it: `libstd-` and `.so` for
    /// `libstd-<hash>.so`.
    #[cfg(all(feature = "runtime-parse", feature = "dev-run", feature = "package"))]
    pub(crate) fn std_library_affixes(self) -> (String, &'static str) {
        let (prefix, extension) = self.library_affixes();
        (format!("{prefix}std-"), extension)
    }
}

#[cfg(all(
    test,
    feature = "runtime-parse",
    feature = "dev-run",
    feature = "package"
))]
mod tests {
    use super::*;

    #[test]
    fn the_names_follow_the_affixes() {
        for os in [Os::Linux, Os::Macos, Os::Windows] {
            let (prefix, extension) = os.library_affixes();
            assert_eq!(os.c_library(), format!("{prefix}lumen{extension}"));
            assert_eq!(
                os.engine_library(),
                format!("{prefix}lumen_engine{extension}")
            );
        }
        assert_eq!(
            Os::Windows.std_library_affixes(),
            ("std-".to_string(), ".dll")
        );
    }
}
