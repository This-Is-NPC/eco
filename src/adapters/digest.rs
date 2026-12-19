//! SHA-256 of downloaded files, written and checked as the pinned hex digits.

use sha2::{Digest, Sha256};

/// The digest bytes as their lowercase hex digits.
pub fn written(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SHA-256 of `bytes` as its 64 lowercase hex digits.
pub fn hex(bytes: &[u8]) -> String {
    written(&Sha256::digest(bytes))
}

/// Whether `bytes` have the SHA-256 `digest` names.
pub fn matches(bytes: &[u8], digest: &str) -> bool {
    crate::installer::checksum(digest)
        .is_some_and(|expected| Sha256::digest(bytes).as_slice() == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SHA-256 of `abc`.
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn a_digest_is_written_as_lowercase_hex_and_checked_whole() {
        assert_eq!(hex(b"abc"), ABC);
        assert_eq!(
            hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(matches(b"abc", ABC));
        assert!(!matches(b"abd", ABC));
        // Not 64 hex digits: nothing matches.
        assert!(!matches(b"abc", "abc"));
    }
}
