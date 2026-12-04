//! Which candela this `lumenc` links, read from the `Cargo.lock` the build
//! resolved against. `build.rs` reads it and hands the version to the crate as
//! `LUMENC_CANDELA_VERSION`, which is what `lumenc` tells `lpm` it hosts.
//!
//! The lock is the record of what cargo built: the workspace's in a checkout,
//! the one the published package carries beside its manifest otherwise. A
//! version written by hand beside the pin would drift the first time the pin
//! moves without it.

use std::path::{Path, PathBuf};

/// The crate whose version is candela's: the runtime every app's scripts run
/// on, which this `lumenc` links whatever else it carries.
pub const CANDELA_CRATE: &str = "candela-vm";

/// The nearest `Cargo.lock` at or above `dir`.
pub fn find_lock(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .map(|d| d.join("Cargo.lock"))
        .find(|lock| lock.is_file())
}

/// The version `lock` records for `package`. A lock that records none, or
/// more than one, has no single answer and says so.
pub fn locked_version(lock: &str, package: &str) -> Result<String, String> {
    let mut versions: Vec<String> = Vec::new();
    let mut name: Option<&str> = None;
    for line in lock.lines().map(str::trim) {
        if line == "[[package]]" {
            name = None;
        } else if let Some(value) = field(line, "name") {
            name = Some(value);
        } else if let Some(value) = field(line, "version")
            && name == Some(package)
            && !versions.iter().any(|v| v == value)
        {
            versions.push(value.to_string());
        }
    }
    match versions.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!("the lock records no {package}")),
        many => Err(format!(
            "the lock records {package} at {}, so which one is linked is not one answer",
            many.join(", ")
        )),
    }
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
