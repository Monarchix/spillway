//! Parse any Google Drive link shape into a `DriveRef`.
//!
//! Pure — no I/O. Handles the `resourcekey` query parameter, which links shared
//! before September 2021 require; omitting it yields an otherwise inexplicable 404.

use crate::drive::model::DriveId;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum UrlError {
    #[error("not a recognizable Google Drive link")]
    NotADriveLink,
}

/// Whether a link points at a folder, a file, or something only the API can tell us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Folder,
    File,
    /// `?id=` and bare ids carry no type hint; resolved with a `files.get` mimeType check.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveRef {
    pub id: DriveId,
    pub kind: RefKind,
    pub resource_key: Option<String>,
}

/// Path prefixes that identify the target type, longest-first so `/file/d/` is
/// tested before any shorter overlapping marker.
const MARKERS: [(&str, RefKind); 5] = [
    ("/folders/", RefKind::Folder),
    ("/file/d/", RefKind::File),
    ("/document/d/", RefKind::File),
    ("/spreadsheets/d/", RefKind::File),
    ("/presentation/d/", RefKind::File),
];

/// A bare Drive id: alphanumerics plus `-` and `_`, long enough not to be a stray word.
fn looks_like_id(s: &str) -> bool {
    s.len() >= 10
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn query_param(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.to_string())
}

/// Take the path segment immediately following `marker`, stripped of any query string.
fn segment_after(url: &str, marker: &str) -> Option<String> {
    let rest = url.split_once(marker)?.1;
    let seg = rest.split(['/', '?', '#']).next()?;
    (!seg.is_empty()).then(|| seg.to_string())
}

pub fn parse(input: &str) -> Result<DriveRef, UrlError> {
    let input = input.trim();
    let resource_key = query_param(input, "resourcekey");

    if looks_like_id(input) {
        return Ok(DriveRef {
            id: DriveId::new(input),
            kind: RefKind::Unknown,
            resource_key,
        });
    }

    let found = MARKERS
        .iter()
        .find_map(|(marker, kind)| segment_after(input, marker).map(|id| (id, *kind)))
        .or_else(|| query_param(input, "id").map(|id| (id, RefKind::Unknown)));

    match found {
        Some((id, kind)) => Ok(DriveRef {
            id: DriveId::new(id),
            kind,
            resource_key,
        }),
        None => Err(UrlError::NotADriveLink),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_folder_url_with_sharing_suffix() {
        let r = parse("https://drive.google.com/drive/folders/1AbC-dEf_123?usp=sharing").unwrap();
        assert_eq!(r.id.as_str(), "1AbC-dEf_123");
        assert_eq!(r.kind, RefKind::Folder);
        assert_eq!(r.resource_key, None);
    }

    #[test]
    fn parses_account_scoped_folder_url_and_resource_key() {
        let r = parse("https://drive.google.com/drive/u/0/folders/1AbC?resourcekey=0-xyz").unwrap();
        assert_eq!(r.id.as_str(), "1AbC");
        assert_eq!(r.kind, RefKind::Folder);
        assert_eq!(r.resource_key.as_deref(), Some("0-xyz"));
    }

    #[test]
    fn parses_file_url() {
        let r = parse("https://drive.google.com/file/d/1XyZ/view?usp=drive_link").unwrap();
        assert_eq!(r.id.as_str(), "1XyZ");
        assert_eq!(r.kind, RefKind::File);
    }

    #[test]
    fn open_query_form_is_kind_unknown() {
        // `?id=` gives no hint whether the target is a file or a folder;
        // resolved later with a files.get mimeType check.
        let r = parse("https://drive.google.com/open?id=1QqQ").unwrap();
        assert_eq!(r.id.as_str(), "1QqQ");
        assert_eq!(r.kind, RefKind::Unknown);
    }

    #[test]
    fn parses_bare_id() {
        assert_eq!(parse("1AbC-dEf_123").unwrap().id.as_str(), "1AbC-dEf_123");
    }

    #[test]
    fn rejects_non_drive_url() {
        assert!(matches!(
            parse("https://example.com/foo"),
            Err(UrlError::NotADriveLink)
        ));
    }
}
