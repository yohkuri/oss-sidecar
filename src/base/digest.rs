//! SHA-256 digests as the tool writes them: 64 lowercase hex digits.

use std::fmt::Write;

use sha2::{Digest, Sha256};

/// The digest of `data`.
pub fn sha256(data: &[u8]) -> String {
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(data) {
        write!(digest, "{byte:02x}").expect("a string takes any text");
    }
    digest
}

/// Whether `text` is a digest in that form.
pub fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_is_64_lowercase_hex_digits() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(sha256(b""), empty);
        assert!(is_sha256(empty));
        assert!(!is_sha256(&empty.to_uppercase()));
        assert!(!is_sha256(&empty[1..]));
        assert!(!is_sha256(&empty.replace('e', "g")));
    }
}
