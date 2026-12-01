//! What kind of drive a folder is on.
//!
//! A spinning or USB drive turns many parallel writes into seeking: sixteen
//! segment streams on a USB hard drive measured 20 MB/s on a drive that copies
//! at 120. Knowing the kind lets the app point at the temp folder, which turns
//! those writes into one straight copy per file.
//!
//! Asked of Windows' storage cmdlets rather than through `DeviceIoControl`,
//! which this crate cannot call (`unsafe_code = forbid`). Every answer is
//! cached per drive letter for the session, "unknown" included: the query
//! takes a second or more, and a drive letter that never answers (a mapped or
//! RAM drive) must not cost that on every screen change and every run.

use std::collections::HashMap;
use std::path::{Component, Path, Prefix};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveKind {
    Ssd,
    /// A spinning hard drive, however it is connected.
    Hdd,
    /// A USB drive Windows cannot classify. External drives in this state
    /// are usually spinning: USB bridges rarely pass the answer through.
    Usb,
    Unknown,
}

impl DriveKind {
    /// Whether parallel writes straight to this drive are likely to crawl.
    pub fn is_slow_for_parallel_writes(self) -> bool {
        matches!(self, Self::Hdd | Self::Usb)
    }
}

/// How long to wait for Windows to answer before calling the drive unknown.
#[cfg_attr(not(windows), allow(dead_code))]
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// The kind of drive `path` is on. Blocks for up to `QUERY_TIMEOUT` the first
/// time a drive letter is asked about, so call it off the async workers.
pub fn drive_kind(path: &Path) -> DriveKind {
    let Some(letter) = drive_letter(path) else {
        return DriveKind::Unknown;
    };
    static CACHE: OnceLock<Mutex<HashMap<char, DriveKind>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(kind) = cache.lock().ok().and_then(|c| c.get(&letter).copied()) {
        return kind;
    }
    let kind = query(letter);
    if let Ok(mut c) = cache.lock() {
        c.insert(letter, kind);
    }
    kind
}

fn drive_letter(path: &Path) -> Option<char> {
    match path.components().next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::Disk(l) | Prefix::VerbatimDisk(l) => Some((l as char).to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(windows)]
fn query(letter: char) -> DriveKind {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // The letter is a single A-Z character, so nothing user-typed reaches the
    // script. Only the one disk is looked up: listing every physical disk can
    // spin up sleeping hard drives and blow the time limit on exactly the
    // machines this is for.
    let script = format!(
        "$p = Get-Partition -DriveLetter {letter} -ErrorAction Stop; \
         $d = Get-Disk -Number $p.DiskNumber; \
         $pd = Get-CimInstance -Namespace root/Microsoft/Windows/Storage \
             -ClassName MSFT_PhysicalDisk -Filter \"DeviceId='$($p.DiskNumber)'\"; \
         \"$($pd.MediaType)|$($d.BusType)|$($pd.SpindleSpeed)\""
    );
    let Ok(mut child) = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return DriveKind::Unknown;
    };
    // Killed at the deadline rather than abandoned: a hung storage stack is
    // exactly when this would stall, and each stuck query used to stay behind.
    let deadline = std::time::Instant::now() + QUERY_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return DriveKind::Unknown;
            }
        }
    }
    match child.wait_with_output() {
        Ok(out) if out.status.success() => parse(&String::from_utf8_lossy(&out.stdout)),
        _ => DriveKind::Unknown,
    }
}

#[cfg(not(windows))]
fn query(_letter: char) -> DriveKind {
    DriveKind::Unknown
}

/// Read `MediaType|BusType|SpindleSpeed` as the cmdlets print it.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse(line: &str) -> DriveKind {
    let mut parts = line.trim().split('|');
    let media = parts.next().unwrap_or_default().trim();
    let bus = parts.next().unwrap_or_default().trim();
    let spindle: u64 = parts.next().unwrap_or_default().trim().parse().unwrap_or(0);
    // Unknown spindle speed is reported as u32::MAX, so only a plausible rpm
    // counts. MediaType is a name as printed here, or its number (3 HDD, 4 SSD).
    if media.eq_ignore_ascii_case("HDD") || media == "3" || (1..=20_000).contains(&spindle) {
        DriveKind::Hdd
    } else if media.eq_ignore_ascii_case("SSD") || media == "4" {
        DriveKind::Ssd
    } else if bus.eq_ignore_ascii_case("USB") {
        DriveKind::Usb
    } else {
        DriveKind::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_cmdlets_print() {
        assert_eq!(parse("HDD|SATA|7200\r\n"), DriveKind::Hdd);
        assert_eq!(parse("SSD|NVMe|0"), DriveKind::Ssd);
        // The ADATA HV620S on USB, exactly as this machine reports it.
        assert_eq!(parse("Unspecified|USB|0"), DriveKind::Usb);
        assert_eq!(parse("Unspecified|USB|4294967295"), DriveKind::Usb);
        assert_eq!(parse("Unspecified|SATA|5400"), DriveKind::Hdd);
        assert_eq!(
            parse("SSD|USB|0"),
            DriveKind::Ssd,
            "a USB SSD is still an SSD"
        );
        assert_eq!(parse("3|SATA|0"), DriveKind::Hdd);
        assert_eq!(parse("4|NVMe|0"), DriveKind::Ssd);
        assert_eq!(parse(""), DriveKind::Unknown);
    }

    #[cfg(windows)]
    #[test]
    fn only_drive_letters_are_asked_about() {
        assert_eq!(drive_letter(Path::new(r"f:\Project")), Some('F'));
        assert_eq!(drive_letter(Path::new(r"\\?\F:\Project")), Some('F'));
        assert_eq!(drive_letter(Path::new(r"\\nas\share")), None);
        assert_eq!(drive_kind(Path::new(r"\\nas\share\x")), DriveKind::Unknown);
    }
}
