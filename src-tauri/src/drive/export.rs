//! Google-native MIME handling.
//!
//! Docs/Sheets/Slides have no byte content to download — they must be exported,
//! which is a conversion, not a copy. Exports cannot be range-resumed and carry
//! no md5, so the sync planner falls back to `modifiedTime` for them.

pub const FOLDER: &str = "application/vnd.google-apps.folder";
pub const SHORTCUT: &str = "application/vnd.google-apps.shortcut";

const GOOGLE_PREFIX: &str = "application/vnd.google-apps.";

/// How a Google-native file is exported: the target MIME type and file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportTarget {
    pub mime: &'static str,
    pub extension: &'static str,
}

pub fn is_folder(mime: &str) -> bool {
    mime == FOLDER
}

pub fn is_shortcut(mime: &str) -> bool {
    mime == SHORTCUT
}

/// Any `application/vnd.google-apps.*` type — these never have downloadable bytes.
pub fn is_google_native(mime: &str) -> bool {
    mime.starts_with(GOOGLE_PREFIX)
}

/// The Office export for a Google-native type, or `None` if it cannot be exported
/// (folders and shortcuts are structural, not documents).
pub fn export_target(mime: &str) -> Option<ExportTarget> {
    let t = match mime {
        "application/vnd.google-apps.document" => ExportTarget {
            mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            extension: "docx",
        },
        "application/vnd.google-apps.spreadsheet" => ExportTarget {
            mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            extension: "xlsx",
        },
        "application/vnd.google-apps.presentation" => ExportTarget {
            mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            extension: "pptx",
        },
        "application/vnd.google-apps.drawing" => ExportTarget {
            mime: "image/png",
            extension: "png",
        },
        "application/vnd.google-apps.script" => ExportTarget {
            mime: "application/vnd.google-apps.script+json",
            extension: "json",
        },
        _ => return None,
    };
    Some(t)
}

/// PDF export, offered as a per-job alternative to the Office formats.
pub fn pdf_target() -> ExportTarget {
    ExportTarget {
        mime: "application/pdf",
        extension: "pdf",
    }
}

/// Append the export extension unless the name already ends with it.
pub fn with_extension(name: &str, ext: &str) -> String {
    if name
        .to_lowercase()
        .ends_with(&format!(".{}", ext.to_lowercase()))
    {
        name.to_string()
    } else {
        format!("{name}.{ext}")
    }
}

/// Replace the extension the scanner chose with the one actually exported.
///
/// The scan names a Doc `Notes.docx` because Office is the default, but the PDF
/// setting is only read later, at download time. Without this, PDF bytes are
/// written into a `.docx` name and the file opens as a corrupt Word document.
pub fn swap_extension(rel_path: &str, ext: &str) -> String {
    match rel_path.rsplit_once('.') {
        // Only the final segment, and only when it really is an extension rather
        // than a dot inside a folder name.
        Some((stem, old)) if !old.contains('/') && !old.is_empty() => format!("{stem}.{ext}"),
        _ => format!("{rel_path}.{ext}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn classifies_structural_types() {
        assert!(is_folder(FOLDER));
        assert!(is_shortcut(SHORTCUT));
        assert!(is_google_native(FOLDER));
        assert!(!is_folder("video/mp4"));
        assert!(!is_google_native("video/mp4"));
    }

    #[test]
    fn maps_docs_to_office_formats() {
        assert_eq!(
            export_target("application/vnd.google-apps.document")
                .unwrap()
                .extension,
            "docx"
        );
        assert_eq!(
            export_target("application/vnd.google-apps.spreadsheet")
                .unwrap()
                .extension,
            "xlsx"
        );
        assert_eq!(
            export_target("application/vnd.google-apps.presentation")
                .unwrap()
                .extension,
            "pptx"
        );
    }

    #[test]
    fn folders_and_shortcuts_have_no_export() {
        assert!(export_target(FOLDER).is_none());
        assert!(export_target(SHORTCUT).is_none());
    }

    #[test]
    fn ordinary_media_has_no_export_and_downloads_directly() {
        assert!(export_target("video/mp4").is_none());
        assert!(!is_google_native("image/jpeg"));
    }

    #[test]
    fn swapping_replaces_only_the_final_extension() {
        assert_eq!(swap_extension("Notes.docx", "pdf"), "Notes.pdf");
        assert_eq!(swap_extension("A/B/Sheet.xlsx", "pdf"), "A/B/Sheet.pdf");
        // A dot in a folder name must not be mistaken for the extension.
        assert_eq!(swap_extension("v1.2/Report", "pdf"), "v1.2/Report.pdf");
        assert_eq!(swap_extension("Plain", "pdf"), "Plain.pdf");
    }

    #[test]
    fn extension_is_not_doubled() {
        assert_eq!(with_extension("Report", "docx"), "Report.docx");
        assert_eq!(with_extension("Report.docx", "docx"), "Report.docx");
        assert_eq!(with_extension("Report.DOCX", "docx"), "Report.DOCX");
    }
}
