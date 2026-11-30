//! Core Drive value types.

use serde::Deserialize;

/// A Google Drive file or folder id.
///
/// A newtype rather than a bare `String`: ids get passed alongside resource keys,
/// job ids, and local paths constantly, and the compiler should reject a mix-up.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DriveId(String);

impl DriveId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for DriveId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a shortcut points.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutDetails {
    pub target_id: Option<String>,
    pub target_mime_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    #[serde(default)]
    pub can_download: Option<bool>,
}

/// One entry as returned by `files.list` / `files.get`.
///
/// `size` and `md5_checksum` arrive as strings or absent; Google omits both for
/// native docs, so they are optional rather than defaulted to zero — a zero size
/// and an unknown size mean very different things to the planner.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DriveFile {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default, deserialize_with = "de_opt_u64_from_str")]
    pub size: Option<u64>,
    #[serde(default)]
    pub md5_checksum: Option<String>,
    #[serde(default)]
    pub modified_time: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub shortcut_details: Option<ShortcutDetails>,
    #[serde(default)]
    pub capabilities: Option<Capabilities>,
    #[serde(default)]
    pub resource_key: Option<String>,
}

impl DriveFile {
    pub fn drive_id(&self) -> DriveId {
        DriveId::new(&self.id)
    }

    /// Drive reports `canDownload: false` for files the caller may only see metadata
    /// for. Treated as downloadable when absent, which is how the API behaves.
    pub fn can_download(&self) -> bool {
        self.capabilities
            .as_ref()
            .and_then(|c| c.can_download)
            .unwrap_or(true)
    }
}

/// One page of `files.list`.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ListPage {
    #[serde(default)]
    pub files: Vec<DriveFile>,
    #[serde(default)]
    pub next_page_token: Option<String>,
}

/// Drive sends numbers as JSON strings. Accept string, number, or null.
fn de_opt_u64_from_str<'de, D>(d: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(s) => s.parse::<u64>().map(Some).map_err(D::Error::custom),
        serde_json::Value::Number(n) => Ok(n.as_u64()),
        other => Err(D::Error::custom(format!("invalid size: {other}"))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_binary_file_entry() {
        let json = r#"{
            "id": "abc", "name": "clip.mp4", "mimeType": "video/mp4",
            "size": "1048576", "md5Checksum": "d41d8", "modifiedTime": "2026-01-01T00:00:00.000Z"
        }"#;
        let f: DriveFile = serde_json::from_str(json).unwrap();
        assert_eq!(f.size, Some(1_048_576));
        assert_eq!(f.md5_checksum.as_deref(), Some("d41d8"));
        assert!(f.can_download());
    }

    #[test]
    fn parses_a_google_doc_with_no_size_or_checksum() {
        let json = r#"{
            "id": "doc1", "name": "Notes",
            "mimeType": "application/vnd.google-apps.document"
        }"#;
        let f: DriveFile = serde_json::from_str(json).unwrap();
        assert_eq!(f.size, None);
        assert_eq!(f.md5_checksum, None);
    }

    #[test]
    fn honors_explicit_can_download_false() {
        let json = r#"{"id":"x","capabilities":{"canDownload":false}}"#;
        let f: DriveFile = serde_json::from_str(json).unwrap();
        assert!(!f.can_download());
    }

    #[test]
    fn accepts_size_as_a_json_number_too() {
        let json = r#"{"id":"x","size":42}"#;
        let f: DriveFile = serde_json::from_str(json).unwrap();
        assert_eq!(f.size, Some(42));
    }

    #[test]
    fn parses_a_list_page_with_a_continuation_token() {
        let json = r#"{"files":[{"id":"a"},{"id":"b"}],"nextPageToken":"tok"}"#;
        let p: ListPage = serde_json::from_str(json).unwrap();
        assert_eq!(p.files.len(), 2);
        assert_eq!(p.next_page_token.as_deref(), Some("tok"));
    }
}
