//! The one bincode call site for both sides of the plugin boundary.
//!
//! Mirrors the artifact codec in `lumen_ir::artifact` exactly: plain
//! `bincode::serialize` to encode, `DefaultOptions` with fixint encoding and
//! a size limit to decode. `DefaultOptions` alone defaults to *varint*, which
//! would mis-decode fixint bytes; the limit keeps a corrupt length prefix
//! from triggering an enormous pre-allocation.

use bincode::Options;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Upper bound on any single payload crossing the boundary. Matches the
/// artifact body cap in `lumen_ir::artifact`.
pub const MAX_PAYLOAD: u64 = 512 * 1024 * 1024;

/// Encode a payload for the boundary.
pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    bincode::serialize(value).map_err(|e| e.to_string())
}

/// Encode a payload straight into `region`, for a hook answering into a
/// caller's buffer. The bytes are the ones [`encode`] produces. Returns how
/// many were written, or `None` when the payload does not fit or does not
/// encode, which leaves `region` holding garbage the caller must not read.
pub fn encode_into<T: Serialize>(region: &mut [u8], value: &T) -> Option<usize> {
    let total = region.len();
    let mut rest = region;
    bincode::serialize_into(&mut rest, value).ok()?;
    Some(total - rest.len())
}

/// Decode a payload from the boundary.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_PAYLOAD)
        .deserialize(bytes)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let v: Vec<String> = vec!["a".into(), "bc".into()];
        let bytes = encode(&v).unwrap();
        let back: Vec<String> = decode(&bytes).unwrap();
        assert_eq!(v, back);
    }

    #[test]
    fn encoding_into_a_region_writes_the_same_bytes_or_says_it_did_not_fit() {
        let v: Vec<String> = vec!["a".into(), "bc".into()];
        let bytes = encode(&v).unwrap();
        let mut region = vec![0xaa_u8; bytes.len() + 8];
        let n = encode_into(&mut region, &v).unwrap();
        assert_eq!(&region[..n], &bytes[..]);
        let mut exact = vec![0_u8; bytes.len()];
        assert_eq!(encode_into(&mut exact, &v), Some(bytes.len()));
        let mut short = vec![0_u8; bytes.len() - 1];
        assert_eq!(encode_into(&mut short, &v), None);
    }

    #[test]
    fn truncated_is_an_error_not_a_panic() {
        let bytes = encode(&vec![1u64, 2, 3]).unwrap();
        let err = decode::<Vec<u64>>(&bytes[..bytes.len() - 3]).unwrap_err();
        assert!(!err.is_empty());
    }

    #[test]
    fn oversized_length_prefix_is_rejected() {
        // A u64 length prefix claiming more elements than the cap allows.
        let bytes = (u64::MAX).to_le_bytes().to_vec();
        assert!(decode::<Vec<u8>>(&bytes).is_err());
    }
}
