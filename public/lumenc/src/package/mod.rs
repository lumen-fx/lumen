//! Assembling a shippable app, and the registry client + release channel
//! that back it.

/// Lumen's directory under the platform cache directory, which every
/// download and remembered answer lives under.
pub(crate) mod cache_root;
/// The native libraries behind candela's standard library: fetched from the
/// candela release the compiler was pinned at, installed where a compile opens
/// them, and shipped in a package when the app imports them.
#[cfg(all(feature = "runtime-parse", feature = "dev-run", feature = "package"))]
pub(crate) mod candela_natives;
/// `lumenc package` - assemble a shippable app folder from the launcher stub,
/// the app's compiled artifact, the shared runtime library, and the app's own
/// files. Gated with the compile path it uses (`runtime-parse` + `dev-run`)
/// and with `package`, which carries the release-channel fetch `--target`
/// needs.
#[cfg(all(feature = "runtime-parse", feature = "dev-run", feature = "package"))]
pub mod cli;
/// Which kind of library a declared dependency is, read off its export table,
/// for the package shapes that carry one kind and refuse the other.
#[cfg(feature = "package")]
pub mod library;
/// `lpm`, the registry client. A `version` source in `[dependencies]` or
/// `[[plugins]]` names a registry package, and this is what asks `lpm` to
/// resolve, download, and lock it. Gated with the shape that compiles an app
/// from source and can fetch: a compiler that only loads a prebuilt artifact
/// resolves nothing.
#[cfg(all(feature = "runtime-parse", feature = "dev-run"))]
pub mod lpm;
/// The file names Lumen's shared libraries take on each operating system.
pub(crate) mod platform;
/// Which published release this toolchain draws its files from. Every download
/// location and cache directory is keyed by the answer.
pub mod release;
/// Whether a runtime found outside this build reads the artifact format this
/// `lumenc` writes, checked before a site or package is written.
#[cfg(all(feature = "runtime-parse", feature = "dev-run", feature = "package"))]
pub(crate) mod runtime_format;
/// The daily "a newer release exists" notice an installed toolchain prints.
pub mod update_check;
