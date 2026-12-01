//! The artifact format a runtime reads, written into the runtime's own files.
//!
//! A runtime refuses an artifact whose [`FORMAT_VERSION`] is not its own, and
//! it only finds out once the app starts: in a browser, on a machine the
//! developer may never run the package on. So every runtime carries the number
//! it reads where `lumenc` can see it without running anything, and a build
//! that would pair an artifact with a runtime that cannot read it stops before
//! it writes a file.
//!
//! Each kind of runtime carries it the way its file format allows:
//!
//! - The web runtime's wasm module carries a custom section named
//!   [`WASM_SECTION`] whose payload is the number as two little-endian bytes,
//!   the same encoding the artifact header uses.
//! - The shared library (`liblumen`) carries [`LIBRARY_MARKER`], a
//!   NUL-terminated `lumen-artifact-format <N>` string, the way it carries its
//!   engine build id: returned by an exported function, so no link drops it,
//!   and found by scanning the file's bytes, so no loader is needed to read a
//!   file built for another platform.
//! - A link kit records the number in its manifest when `lumenc kit` writes
//!   it.
//!
//! A runtime that carries no marker predates this check and is read as one
//! that cannot read today's artifacts.

use crate::artifact::FORMAT_VERSION;

/// The name of the wasm custom section that holds the format number.
pub const WASM_SECTION: &str = "lumen-artifact-format";

/// The text ahead of the number in [`LIBRARY_MARKER`].
pub const LIBRARY_PREFIX: &[u8] = b"lumen-artifact-format ";

/// How many bytes [`LIBRARY_MARKER`] takes: the prefix, up to five digits,
/// and at least one NUL.
const LIBRARY_MARKER_LEN: usize = LIBRARY_PREFIX.len() + 6;

/// `lumen-artifact-format <FORMAT_VERSION>` followed by NULs, built from the
/// constant so the two cannot disagree.
pub const LIBRARY_MARKER: [u8; LIBRARY_MARKER_LEN] = library_marker(FORMAT_VERSION);

/// The wasm custom section payload: [`FORMAT_VERSION`] as little-endian
/// bytes.
pub const WASM_PAYLOAD: [u8; 2] = FORMAT_VERSION.to_le_bytes();

/// The library marker for `version`.
const fn library_marker(version: u16) -> [u8; LIBRARY_MARKER_LEN] {
    let mut out = [0u8; LIBRARY_MARKER_LEN];
    let mut i = 0;
    while i < LIBRARY_PREFIX.len() {
        out[i] = LIBRARY_PREFIX[i];
        i += 1;
    }
    let mut digits = [0u8; 5];
    let mut count = 0;
    let mut rest = version;
    loop {
        digits[count] = b'0' + (rest % 10) as u8;
        count += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    let mut d = 0;
    while d < count {
        out[LIBRARY_PREFIX.len() + d] = digits[count - 1 - d];
        d += 1;
    }
    out
}

/// The format number a shared library's bytes carry, if any.
///
/// The prefix can turn up in other places in a binary (an error message
/// quoting it, say), so a match only counts when digits follow it and a NUL
/// ends them.
#[must_use]
pub fn read_library(bytes: &[u8]) -> Option<u16> {
    let mut from = 0;
    while let Some(at) = find(&bytes[from..], LIBRARY_PREFIX) {
        let start = from + at + LIBRARY_PREFIX.len();
        if let Some(version) = parse_digits(&bytes[start..]) {
            return Some(version);
        }
        from = from + at + 1;
    }
    None
}

/// The digits at the start of `bytes`, ended by a NUL.
fn parse_digits(bytes: &[u8]) -> Option<u16> {
    let len = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if len == 0 || len > 5 || bytes.get(len) != Some(&0) {
        return None;
    }
    std::str::from_utf8(&bytes[..len]).ok()?.parse().ok()
}

/// The first position of `needle` in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The format number a wasm module's [`WASM_SECTION`] custom section holds,
/// if it has one.
///
/// Only the section headers are walked; nothing in the module is decoded.
/// A file that is not a wasm module, or is cut short, reads as carrying no
/// marker.
#[must_use]
pub fn read_wasm(bytes: &[u8]) -> Option<u16> {
    let mut at = wasm_body(bytes)?;
    while at < bytes.len() {
        let id = bytes[at];
        at += 1;
        let size = read_leb(bytes, &mut at)? as usize;
        let end = at.checked_add(size).filter(|end| *end <= bytes.len())?;
        if id == 0 {
            let mut name_at = at;
            let name_len = read_leb(bytes, &mut name_at)? as usize;
            let name_end = name_at.checked_add(name_len).filter(|e| *e <= end)?;
            if &bytes[name_at..name_end] == WASM_SECTION.as_bytes() {
                let payload = &bytes[name_end..end];
                return (payload.len() == 2).then(|| u16::from_le_bytes([payload[0], payload[1]]));
            }
        }
        at = end;
    }
    None
}

/// Where the sections start: past the magic and the version.
fn wasm_body(bytes: &[u8]) -> Option<usize> {
    (bytes.len() >= 8 && &bytes[..4] == b"\0asm").then_some(8)
}

/// An unsigned LEB128 number at `at`, moving `at` past it.
fn read_leb(bytes: &[u8], at: &mut usize) -> Option<u32> {
    let mut value: u32 = 0;
    for shift in (0..35).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// The custom section [`read_wasm`] looks for, encoded for appending to a
/// module: what the web runtime's build puts there, for a tool or a test
/// that writes a module by hand.
#[must_use]
pub fn wasm_section(version: u16) -> Vec<u8> {
    let name = WASM_SECTION.as_bytes();
    let mut content = Vec::new();
    write_leb(&mut content, name.len() as u32);
    content.extend_from_slice(name);
    content.extend_from_slice(&version.to_le_bytes());
    let mut out = vec![0u8];
    write_leb(&mut out, content.len() as u32);
    out.extend_from_slice(&content);
    out
}

fn write_leb(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// The library marker for `version`, for a test that writes a stand-in
/// library carrying another format than this build's.
#[must_use]
pub fn library_marker_for(version: u16) -> Vec<u8> {
    library_marker(version).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The empty module: magic and version, no sections.
    const EMPTY: &[u8] = b"\0asm\x01\0\0\0";

    #[test]
    fn the_library_marker_names_this_build_s_format() {
        let text = std::str::from_utf8(&LIBRARY_MARKER)
            .expect("ascii")
            .trim_end_matches('\0');
        assert_eq!(text, format!("lumen-artifact-format {FORMAT_VERSION}"));
        assert_eq!(LIBRARY_MARKER.last(), Some(&0), "NUL-terminated");
    }

    #[test]
    fn a_library_marker_round_trips_through_a_binary() {
        for version in [0, 7, 26, 999, u16::MAX] {
            let mut bytes = b"\x7fELF some code".to_vec();
            bytes.extend_from_slice(&library_marker_for(version));
            bytes.extend_from_slice(b"more code");
            assert_eq!(read_library(&bytes), Some(version), "{version}");
        }
    }

    /// An error message that quotes the prefix is not a marker; the real one
    /// after it still is.
    #[test]
    fn a_quoted_prefix_is_skipped() {
        let mut bytes = b"says lumen-artifact-format N here\0".to_vec();
        bytes.extend_from_slice(&LIBRARY_MARKER);
        assert_eq!(read_library(&bytes), Some(FORMAT_VERSION));
        assert_eq!(read_library(b"lumen-artifact-format 12x\0"), None);
        assert_eq!(read_library(b"lumen-artifact-format 12"), None);
    }

    #[test]
    fn a_library_without_a_marker_reads_as_none() {
        assert_eq!(read_library(b"stand-in toolchain file"), None);
        assert_eq!(read_library(b""), None);
    }

    #[test]
    fn a_wasm_section_round_trips_through_a_module() {
        let mut module = EMPTY.to_vec();
        // A type section ahead of it, which the walk steps over.
        module.extend_from_slice(&[1, 4, 1, 0x60, 0, 0]);
        // Another custom section first.
        module.extend_from_slice(&[0, 5, 4, b'n', b'a', b'm', b'e']);
        module.extend_from_slice(&wasm_section(FORMAT_VERSION));
        assert_eq!(read_wasm(&module), Some(FORMAT_VERSION));

        let mut other = EMPTY.to_vec();
        other.extend_from_slice(&wasm_section(25));
        assert_eq!(read_wasm(&other), Some(25));
    }

    #[test]
    fn the_payload_the_runtime_writes_is_the_section_s_payload() {
        let section = wasm_section(FORMAT_VERSION);
        assert!(section.ends_with(&WASM_PAYLOAD));
    }

    #[test]
    fn a_module_without_the_section_reads_as_none() {
        assert_eq!(read_wasm(EMPTY), None);
        assert_eq!(read_wasm(b"not wasm at all"), None);
        // A section that claims more bytes than the file has.
        let mut cut = EMPTY.to_vec();
        cut.extend_from_slice(&[0, 40, 3]);
        assert_eq!(read_wasm(&cut), None);
    }
}
