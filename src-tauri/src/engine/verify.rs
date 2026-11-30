//! Checksum verification.
//!
//! Drive exposes `md5Checksum` for binary files, which is what makes "re-sync
//! downloads nothing" provable rather than assumed.

use std::path::Path;

use md5::{Digest, Md5};
use tokio::io::AsyncReadExt;

const READ_BUF: usize = 1024 * 1024;

/// Stream a file through MD5 without loading it into memory.
pub async fn md5_file(path: &Path) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; READ_BUF];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// `md5_file` that stops when `cancel` fires, returning `None`. A 50 GB file
/// takes minutes to read, and Pause has to mean now, not after the checksum.
pub async fn md5_file_cancellable(
    path: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> std::io::Result<Option<String>> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; READ_BUF];
    loop {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(Some(hex(&hasher.finalize())))
}

pub fn md5_bytes(data: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(data);
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn matches_known_md5_vectors() {
        assert_eq!(md5_bytes(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_bytes(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[tokio::test]
    async fn hashes_a_file_identically_to_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.bin");
        // Larger than the read buffer, so the chunked path is exercised.
        let data: Vec<u8> = (0..(READ_BUF + 12345)).map(|i| (i % 251) as u8).collect();
        tokio::fs::write(&path, &data).await.unwrap();
        assert_eq!(md5_file(&path).await.unwrap(), md5_bytes(&data));
    }
}
