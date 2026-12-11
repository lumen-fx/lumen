//! Which candela this `lumenc` links, read from the `Cargo.lock` the build
//! resolved against. `build.rs` reads it and hands two answers to the crate:
//! the version as `LUMENC_CANDELA_VERSION`, which is what `lumenc` tells `lpm`
//! it hosts, and the release the compiler was pinned at as
//! `LUMENC_CANDELA_RELEASE`, which is where candela's prebuilt standard
//! library natives are fetched from.
//!
//! The lock is the record of what cargo built: the workspace's in a checkout,
//! the one the published package carries beside its manifest otherwise. A
//! version written by hand beside the pin would drift the first time the pin
//! moves without it.

use std::path::{Path, PathBuf};

/// The crate whose version is candela's: the runtime every app's scripts run
/// on, which this `lumenc` links whatever else it carries.
pub const CANDELA_CRATE: &str = "candela-vm";

/// The crate whose pin names the release the standard library natives come
/// from: the compiler, since the natives only load into the compiler built
/// beside them.
pub const COMPILER_CRATE: &str = "candela-lang";

/// The nearest `Cargo.lock` at or above `dir`.
pub fn find_lock(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .map(|d| d.join("Cargo.lock"))
        .find(|lock| lock.is_file())
}

/// One package as a lock records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locked {
    /// The resolved version.
    pub version: String,
    /// Where it came from, when the lock says (`git+...?tag=v0.3.1#<sha>`).
    pub source: Option<String>,
}

impl Locked {
    /// The candela release this package was pinned at: the tag a git source
    /// names, and otherwise the tag candela publishes its version under, which
    /// is what a registry or path source carries.
    pub fn release(&self) -> String {
        let tag = self
            .source
            .as_deref()
            .and_then(|s| s.split_once("?tag="))
            .map(|(_, rest)| rest.split(['#', '&']).next().unwrap_or_default())
            .filter(|tag| !tag.is_empty());
        match tag {
            Some(tag) => tag.to_string(),
            None => format!("v{}", self.version),
        }
    }
}

/// What `lock` records for `package`. A lock that records none, or more than
/// one version of it, has no single answer and says so.
pub fn locked(lock: &str, package: &str) -> Result<Locked, String> {
    let mut found: Vec<Locked> = Vec::new();
    let mut name: Option<&str> = None;
    let mut entry: Option<Locked> = None;
    let close = |name: Option<&str>, entry: Option<Locked>, found: &mut Vec<Locked>| {
        if name == Some(package)
            && let Some(entry) = entry
            && !found.iter().any(|f| f.version == entry.version)
        {
            found.push(entry);
        }
    };
    for line in lock.lines().map(str::trim) {
        if line == "[[package]]" {
            close(name.take(), entry.take(), &mut found);
        } else if let Some(value) = field(line, "name") {
            name = Some(value);
        } else if let Some(value) = field(line, "version") {
            entry = Some(Locked {
                version: value.to_string(),
                source: None,
            });
        } else if let Some(value) = field(line, "source")
            && let Some(entry) = entry.as_mut()
        {
            entry.source = Some(value.to_string());
        }
    }
    close(name, entry, &mut found);
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!("the lock records no {package}")),
        many => Err(format!(
            "the lock records {package} at {}, so which one is linked is not one answer",
            many.iter()
                .map(|l| l.version.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The version `lock` records for `package`; see [`locked`].
pub fn locked_version(lock: &str, package: &str) -> Result<String, String> {
    locked(lock, package).map(|l| l.version)
}

/// The quoted value of a `key = "value"` line.
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.strip_prefix(key)?
        .trim_start()
        .strip_prefix('=')?
        .trim()
        .strip_prefix('"')?
        .strip_suffix('"')
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "\
version = 4

[[package]]
name = \"candela-lang\"
version = \"0.2.0\"
dependencies = [
 \"candela-vm\",
]

[[package]]
name = \"candela-vm\"
version = \"0.2.0\"
source = \"git+https://github.com/lumen-fx/candela?tag=v0.2.0#5e4f6c2\"
";

    /// The lock this crate builds against is found from the crate's own
    /// directory, and names one candela.
    #[test]
    fn this_builds_lock_names_one_candela() {
        let lock = find_lock(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("a lock above");
        let text = std::fs::read_to_string(&lock).expect("read the lock");
        assert_eq!(
            locked_version(&text, CANDELA_CRATE).as_deref(),
            Ok(env!("LUMENC_CANDELA_VERSION"))
        );
    }

    #[test]
    fn the_locked_version_is_the_packages_own() {
        assert_eq!(locked_version(LOCK, "candela-vm").as_deref(), Ok("0.2.0"));
    }

    #[test]
    fn a_git_pin_releases_under_its_tag() {
        let locked = locked(LOCK, "candela-vm").expect("in the lock");
        assert_eq!(locked.release(), "v0.2.0");
        let pinned = Locked {
            version: "0.3.1".to_string(),
            source: Some("git+https://github.com/lumen-fx/candela?tag=v0.3.0-rc.1#7eaeafc0".into()),
        };
        assert_eq!(pinned.release(), "v0.3.0-rc.1");
    }

    #[test]
    fn a_package_without_a_tag_releases_under_its_version() {
        let locked = locked(LOCK, "candela-lang").expect("in the lock");
        assert_eq!(locked.source, None);
        assert_eq!(locked.release(), "v0.2.0");
        let registry = Locked {
            version: "0.3.1".to_string(),
            source: Some("registry+https://github.com/rust-lang/crates.io-index".into()),
        };
        assert_eq!(registry.release(), "v0.3.1");
    }

    /// The release the build hands the crate is the compiler's, read from the
    /// lock this crate builds against.
    #[test]
    fn this_builds_lock_names_the_compilers_release() {
        let lock = find_lock(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("a lock above");
        let text = std::fs::read_to_string(&lock).expect("read the lock");
        let compiler = locked(&text, COMPILER_CRATE).expect("one compiler");
        assert_eq!(compiler.release(), env!("LUMENC_CANDELA_RELEASE"));
    }

    #[test]
    fn a_lock_without_the_package_has_no_answer() {
        let err = locked_version(LOCK, "candela-web").expect_err("not in the lock");
        assert!(err.contains("no candela-web"), "{err}");
    }

    #[test]
    fn two_versions_of_the_package_are_not_one_answer() {
        let lock = format!("{LOCK}\n[[package]]\nname = \"candela-vm\"\nversion = \"0.3.1\"\n");
        let err = locked_version(&lock, "candela-vm").expect_err("two versions");
        assert!(err.contains("0.2.0, 0.3.1"), "{err}");
    }
}
