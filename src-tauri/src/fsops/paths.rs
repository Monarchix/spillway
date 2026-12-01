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
        return fit_length(format!("{trimmed}_"));
    }
    fit_length(trimmed.to_string())
}

/// The longest name, in UTF-8 bytes, written on macOS (and Linux).
///
/// Their file systems allow 255 bytes per name, while Windows counts 255 UTF-16
/// units, so a name in Persian, Arabic or Chinese (two or three bytes a letter)
/// that Windows takes can be too long on a Mac, and that file would fail every
/// sync. The margin leaves room for a ` (12)` duplicate suffix, an export
/// extension such as `.docx` and the `.spillway-part` staging suffix.
#[cfg(not(windows))]
const MAX_NAME_BYTES: usize = 200;

/// Shorten an over-long name, keeping its extension so it still opens with the
/// right app. Deterministic, so a re-sync finds the same name again.
#[cfg(not(windows))]
fn fit_length(name: String) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() && e.len() <= 16 => (s, Some(e)),
        _ => (name.as_str(), None),
    };
    let room = MAX_NAME_BYTES - ext.map_or(0, |e| e.len() + 1);
    let mut cut = room.min(stem.len());
    while !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    // Same rule as above: no trailing dot or space where the cut landed.
    let short = stem[..cut].trim_end_matches([' ', '.']);
    let short = if short.is_empty() { "_" } else { short };
    match ext {
        Some(e) => format!("{short}.{e}"),
        None => short.to_string(),
    }
}

/// Windows names are left exactly as they always were.
#[cfg(windows)]
fn fit_length(name: String) -> String {
    name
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

/// The reverse of [`native_rel`]: a relative path on disk in the stored,
/// `/`-separated spelling.
///
/// Only Windows has `\` as a separator. On macOS a `\` is an ordinary
/// character in a file name, so turning it into `/` would invent a subfolder
/// that is not there and the file could never be read back.
pub fn stored_rel(rel: &std::path::Path) -> String {
    let s = rel.to_string_lossy();
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s.into_owned()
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
    fn stored_paths_round_trip_through_the_native_spelling() {
        let rel = "Season 1/ep01.mp4";
        let native = std::path::PathBuf::from(&*native_rel(rel));
        assert_eq!(stored_rel(&native), rel);
    }

    #[cfg(not(windows))]
    #[test]
    fn a_backslash_in_a_unix_file_name_is_not_a_folder_break() {
        assert_eq!(
            stored_rel(std::path::Path::new("Clips/a\\b.mp4")),
            "Clips/a\\b.mp4"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn long_names_are_shortened_to_fit_a_mac_keeping_the_extension() {
        // 150 Persian letters: 300 bytes, too long for APFS.
        let long = format!("{}.mp4", "ب".repeat(150));
        let short = sanitize_component(&long);
        assert!(short.len() <= MAX_NAME_BYTES, "{} bytes", short.len());
        assert!(short.ends_with(".mp4"));
        assert!(short.starts_with('ب'));
        // Stable, so the next sync finds the same file.
        assert_eq!(sanitize_component(&long), short);
        // Room is left for a duplicate suffix and the staging suffix.
        let mut taken = Taken::default();
        taken.claim(&short);
        let second = taken.claim(&short);
        assert!(second.len() + ".spillway-part".len() <= 255);

        // No extension, or one too long to be real: just cut, on a char boundary.
        let plain = sanitize_component(&"日".repeat(120));
        assert!(plain.len() <= MAX_NAME_BYTES);
        assert!(plain.chars().all(|c| c == '日'));

        // Short names are untouched.
        assert_eq!(sanitize_component("report.pdf"), "report.pdf");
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
