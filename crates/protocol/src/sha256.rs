//! Shared SHA-256 digest helpers backed by `sha2`.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256 as RawSha256};

const CHUNK_BYTES: usize = 256 * 1024;

/// Streaming SHA-256 hasher producing lowercase hex digests.
#[derive(Clone, Default)]
pub struct Sha256(RawSha256);

impl Sha256 {
    pub fn new() -> Self {
        Self(RawSha256::new())
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    pub fn update_reader(&mut self, mut reader: impl Read) -> io::Result<u64> {
        let mut buf = vec![0u8; CHUNK_BYTES];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                return Ok(total);
            }
            self.0.update(&buf[..n]);
            total += n as u64;
        }
    }

    pub fn finish(self) -> String {
        hex::encode(self.0.finalize())
    }
}

/// Computes the lowercase hex SHA-256 digest of a byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(RawSha256::digest(bytes))
}

/// Computes the lowercase hex SHA-256 digest and byte length of `path`.
pub fn sha256_file(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let size = hasher.update_reader(&mut file)?;
    Ok((hasher.finish(), size))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn sha256_streaming_bytes_and_file_match_nist_vector() {
        let payload = b"abc";
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let mut hasher = Sha256::new();
        hasher.update(&payload[..1]);
        hasher.update(&payload[1..]);
        let streamed = hasher.finish();
        assert_eq!(streamed, expected);
        assert_eq!(sha256_hex(payload), expected);

        let dir = std::env::temp_dir().join(format!("protocol-sha256-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("sample.bin");
        let mut file = std::fs::File::create(&file_path).unwrap();
        file.write_all(payload).unwrap();
        let (file_digest, size) = sha256_file(&file_path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(file_digest, expected);
        assert_eq!(size, payload.len() as u64);
    }
}
