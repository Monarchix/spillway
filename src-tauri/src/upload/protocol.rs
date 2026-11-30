//! The arithmetic of Drive's resumable upload protocol, kept free of I/O.
//!
//! The protocol is simple but unforgiving: chunks must be multiples of 256 KiB,
//! `Content-Range` is inclusive at both ends, and the server reports what it has
//! as `Range: bytes=0-N` — meaning the *next* byte to send is N+1, not N. Every
//! one of those is an off-by-one that corrupts a file silently, so they live
//! here where they can be tested without a network.

/// Drive rejects any chunk that is not a multiple of this, except the last.
pub const CHUNK_ALIGN: u64 = 256 * 1024;

/// Default chunk: large enough that per-request overhead is negligible on a fast
/// line, small enough that a dropped connection costs seconds, not minutes, and
/// that three files in flight hold under 100 MB of buffers between them.
pub const DEFAULT_CHUNK: u64 = 32 * 1024 * 1024;

/// What the server said after a chunk or a status query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkOutcome {
    /// More is expected, starting at this byte.
    Incomplete { next: u64 },
    /// The file exists in Drive now.
    Done { id: String, size: Option<u64> },
}

/// Round a requested chunk size down to what Drive accepts, never below one unit.
pub fn aligned_chunk(requested: u64) -> u64 {
    (requested / CHUNK_ALIGN).max(1) * CHUNK_ALIGN
}

/// `Content-Range` for sending `len` bytes starting at `start` of a `total`-byte
/// file.
///
/// An empty body — a zero-byte file, or a status query — has no first and last
/// byte to name, and the protocol spells that `bytes */total`.
pub fn content_range(start: u64, len: u64, total: u64) -> String {
    if len == 0 {
        return format!("bytes */{total}");
    }
    format!("bytes {start}-{}/{total}", start + len - 1)
}

/// The next byte to send, from the `Range` header of a 308 response.
///
/// No header means the server holds nothing yet, which is a real and common
/// answer — not an error — right after a session is opened.
pub fn next_offset(range_header: Option<&str>) -> Option<u64> {
    let Some(value) = range_header else {
        return Some(0);
    };
    let spec = value.trim().strip_prefix("bytes=")?;
    let (_, last) = spec.split_once('-')?;
    last.trim().parse::<u64>().ok().map(|n| n + 1)
}

/// How many bytes to send next, given where the server is and the chunk limit.
pub fn next_len(offset: u64, total: u64, chunk: u64) -> u64 {
    total.saturating_sub(offset).min(aligned_chunk(chunk))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_round_down_to_256_kib() {
        assert_eq!(aligned_chunk(CHUNK_ALIGN * 3 + 17), CHUNK_ALIGN * 3);
        assert_eq!(aligned_chunk(DEFAULT_CHUNK), DEFAULT_CHUNK);
    }

    #[test]
    fn a_tiny_chunk_request_still_sends_one_unit() {
        // Zero would loop forever sending nothing.
        assert_eq!(aligned_chunk(0), CHUNK_ALIGN);
        assert_eq!(aligned_chunk(10), CHUNK_ALIGN);
    }

    #[test]
    fn content_range_is_inclusive_at_both_ends() {
        assert_eq!(content_range(0, 100, 1000), "bytes 0-99/1000");
        assert_eq!(content_range(900, 100, 1000), "bytes 900-999/1000");
    }

    #[test]
    fn an_empty_body_uses_the_star_form() {
        assert_eq!(content_range(0, 0, 0), "bytes */0");
        assert_eq!(content_range(500, 0, 1000), "bytes */1000");
    }

    #[test]
    fn the_server_range_names_the_last_byte_held_not_the_next() {
        // "bytes=0-99" means 100 bytes arrived, so byte 100 is next. Resuming at
        // 99 would duplicate a byte and shift the rest of the file by one.
        assert_eq!(next_offset(Some("bytes=0-99")), Some(100));
        assert_eq!(next_offset(Some("bytes=0-0")), Some(1));
    }

    #[test]
    fn no_range_header_means_nothing_received_yet() {
        assert_eq!(next_offset(None), Some(0));
    }

    #[test]
    fn a_garbled_range_header_is_rejected_rather_than_guessed() {
        assert_eq!(next_offset(Some("items=0-99")), None);
        assert_eq!(next_offset(Some("bytes=0-")), None);
        assert_eq!(next_offset(Some("bytes=nonsense")), None);
    }

    #[test]
    fn the_last_chunk_is_whatever_remains() {
        let chunk = CHUNK_ALIGN * 4;
        assert_eq!(next_len(0, CHUNK_ALIGN * 10, chunk), chunk);
        assert_eq!(
            next_len(CHUNK_ALIGN * 8, CHUNK_ALIGN * 10, chunk),
            CHUNK_ALIGN * 2
        );
        assert_eq!(next_len(CHUNK_ALIGN * 10 - 5, CHUNK_ALIGN * 10, chunk), 5);
    }

    #[test]
    fn nothing_left_means_a_zero_length_send() {
        assert_eq!(next_len(1000, 1000, CHUNK_ALIGN), 0);
        // A server claiming more than the file holds must not underflow.
        assert_eq!(next_len(2000, 1000, CHUNK_ALIGN), 0);
    }
}
