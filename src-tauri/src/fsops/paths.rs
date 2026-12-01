//! Windows-safe path component naming and stable collision suffixes.
//!
//! Security-critical: Drive filenames are attacker-controlled. A file named
//! `..\..\Windows\System32\x` must never escape the output root. Both separators
//! are in `ILLEGAL`, so every component collapses to a single flat name. Pure — no I/O.

use std::collections::HashSet;

const ILLEGAL: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Windows reserves these regardless of extension: `NUL.txt` is still the null device.
const RESERVED: [&str; 30] = [
    "CONIN$", "CONOUT$", "COM¹", "COM²", "COM³", "LPT¹", "LPT²", "LPT³", "CON", "PRN", "AUX",
    "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
    "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Make one path component safe for NTFS. Never returns an empty string.
pub fn sanitize_component(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| {
            if ILLEGAL.contains(&c) || (c as u32) < 0x20 {
                '_'
            } else {
                c
            }
        })
        .collect();

    // Windows silently strips trailing dots and spaces, so a name ending in one
    // would not round-trip: what we wrote is not what we could later look up.
    let trimmed = replaced.trim_end_matches([' ', '.']).trim_start();
    if trimmed.is_empty() {
        return "_".to_string();
    }

    let stem = trimmed
        .split_once('.')
        .map_or(trimmed, |(s, _)| s)
        .trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        return format!("{trimmed}_");
    }
    trimmed.to_string()
}

/// Turn a stored relative path (always `/`-separated) into the local spelling.
///
/// Windows wants `\`; macOS and Linux already use `/`, and a `\` there would
/// be part of the file name rather than a folder break.
pub fn native_rel(rel: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(windows) {
        std::borrow::Cow::Owned(rel.replace('/', "\\"))
    } else {
        std::borrow::Cow::Borrowed(rel)
    }
}

/// Tracks names already claimed within a single folder so re-syncs stay deterministic.
///
/// Drive permits two files with the same name in one folder, and separately permits
/// a file literally named `a (2).txt` next to `a.txt`. The generated suffix therefore
/// has to skip past names that were genuinely claimed, not just count occurrences.
#[derive(Default)]
pub struct Taken {
    seen: HashSet<String>,
}

impl Taken {
    pub fn claim(&mut self, name: &str) -> String {
        let mut candidate = name.to_string();
        let mut n = 1u32;
        // NTFS is case-insensitive, so collisions are detected case-insensitively.
        while !self.seen.insert(candidate.to_lowercase()) {
            n += 1;
            candidate = match name.rsplit_once('.') {
                Some((stem, ext)) => format!("{stem} ({n}).{ext}"),
                None => format!("{name} ({n})"),
            };
        }
        candidate
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn replaces_illegal_characters() {
        assert_eq!(sanitize_component("a/b:c*d?"), "a_b_c_d_");
    }

    #[test]
    fn neutralizes_traversal_attempts() {
        // The separators are stripped, so this can never escape the output root.
        assert_eq!(
            sanitize_component(r"..\..\Windows\System32"),
            ".._.._Windows_System32"
        );
        assert_eq!(sanitize_component(".."), "_");
    }

    #[test]
    fn escapes_reserved_device_names_case_insensitively() {
        assert_eq!(sanitize_component("CON"), "CON_");
        assert_eq!(sanitize_component("com1"), "com1_");
        assert_eq!(sanitize_component("CONIN$"), "CONIN$_");
        assert_eq!(sanitize_component("COM¹.txt"), "COM¹.txt_");
        assert_eq!(sanitize_component("CONSOLE"), "CONSOLE"); // only exact matches are reserved
        assert_eq!(sanitize_component("NUL.txt"), "NUL.txt_"); // reserved even with an extension
    }

    #[test]
    fn strips_trailing_dots_and_spaces() {
        assert_eq!(sanitize_component("report. "), "report");
    }

    #[test]
    fn empty_or_all_illegal_gets_placeholder() {
        assert_eq!(sanitize_component("   "), "_");
    }

    #[test]
    fn dedupe_suffixes_collisions_preserving_extension() {
        let mut taken = Taken::default();
        assert_eq!(taken.claim("a.txt"), "a.txt");
        assert_eq!(taken.claim("a.txt"), "a (2).txt");
        assert_eq!(taken.claim("a.txt"), "a (3).txt");
        assert_eq!(taken.claim("noext"), "noext");
        assert_eq!(taken.claim("noext"), "noext (2)");
    }

    #[test]
    fn dedupe_is_case_insensitive_like_windows() {
        let mut taken = Taken::default();
        taken.claim("A.txt");
        assert_eq!(taken.claim("a.txt"), "a (2).txt");
    }

    #[test]
    fn dedupe_skips_names_drive_already_used() {
        // Drive really can hold both "a.txt" and "a (2).txt" in one folder.
        // The generated suffix must not collide with the real second file.
        let mut taken = Taken::default();
        assert_eq!(taken.claim("a.txt"), "a.txt");
        assert_eq!(taken.claim("a (2).txt"), "a (2).txt");
        assert_eq!(taken.claim("a.txt"), "a (3).txt");
    }
}
