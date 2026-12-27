//! SHA-256 digests in the lowercase hex form used by manifests, fingerprints, and identities.

use sha2::{Digest as _, Sha256};

#[must_use]
pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    finalize_hex(Sha256::new_with_prefix(bytes))
}

/// The digest of everything `reader` yields, giving each part read to `part` on the way, so a
/// large file is never held whole.
pub fn sha256_hex_of(
    mut reader: impl std::io::Read,
    mut part: impl FnMut(&[u8]),
) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => return Ok(finalize_hex(hasher)),
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        hasher.update(&buffer[..read]);
        part(&buffer[..read]);
    }
}

#[must_use]
pub fn finalize_hex(hasher: Sha256) -> String {
    format!("{:x}", hasher.finalize())
}

#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

#[must_use]
pub fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    value
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let text = std::str::from_utf8(pair).ok()?;
            u8::from_str_radix(text, 16).ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_and_refuses_signs_and_odd_lengths() {
        assert_eq!(encode_hex(&[0, 0xab, 0xff]), "00abff");
        assert_eq!(decode_hex("00ABff"), Some(vec![0, 0xab, 0xff]));
        for refused in ["+1", "-1", "0", " 1", "zz"] {
            assert_eq!(decode_hex(refused), None, "{refused}");
        }
    }

    #[test]
    fn formats_known_vectors_as_lowercase_hex() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut hasher = Sha256::new();
        hasher.update("a");
        hasher.update("bc");
        assert_eq!(finalize_hex(hasher), sha256_hex(b"abc"));
    }
}
