# Spillway

**Download whole Google Drive folders to your Windows PC as real files: fast, resumable, and never zipped.**

Google Drive's own "Download" button zips the folder on Google's side first. On big
folders that is slow, it can't resume, and it often fails without saying why. Spillway
walks the folder instead and downloads every file directly, many at once, with every
subfolder kept. If a download stops halfway, it carries on from the byte where it
stopped. The next time you sync, it fetches only what changed.

It also works the other way: send a local folder **up** to Google Drive, with resume.

> Spillway is an independent open-source project. It is not made by, or affiliated
> with, Google.

## Features

| | |
|---|---|
| **Real files, never zipped** | Folders, subfolders, videos, everything lands on disk as it is in Drive |
| **Fast** | Many files at once, and big files split into parallel pieces, so it can fill a fast connection |
| **Resume anywhere** | Close the app, lose Wi-Fi, restart the PC: it picks up at the exact byte |
| **Instant pause** | Pause stops right away, not "after this 4 GB file" |
| **Sync without duplicates** | A second run downloads nothing new. Files moved in Drive are moved on disk, not downloaded again |
| **Never deletes your files** | Files deleted in Drive stay on your disk. A changed file keeps the old copy as `name (superseded).ext` |
| **Size check first** | See how many files and how many GB a link holds before you download |
| **Uploads** | Send a folder (or picked files) into a Drive folder, resumable |
| **Google Docs** | Docs, Sheets and Slides are saved as `.docx` / `.xlsx` / `.pptx` (or PDF) |
| **Extras** | Speed limit, overnight-only schedule, proxy support, keep-awake, tray icon, notifications, command-line tool |

## Get started

1. **Install:** download `Spillway_x.y.z_x64-setup.exe` from the
   [Releases page](../../releases/latest) and run it.
   Full steps: **[Installation guide](docs/INSTALL.md)**
2. **Connect to Google Drive:** the app's setup screen walks you through it
   (2 minutes for public links, about 10 minutes for full access).
3. **Paste a Drive link, choose a folder, press Download.**
   Full walkthrough: **[Usage guide](docs/USAGE.md)**

Requires Windows 10 or 11 (64-bit).

## Documentation

- [Installation guide](docs/INSTALL.md): install the app, connect your Google account, or build from source
- [Usage guide](docs/USAGE.md): downloading, syncing, uploads, settings, the command-line tool and AI-assistant control
- [Troubleshooting](docs/USAGE.md#troubleshooting)
- [Security policy](SECURITY.md)
- [Contributing](CONTRIBUTING.md)

## Limits worth knowing

These limits come from Google, not from the app. Spillway works within them and tells
you when you hit one.

- **About 1 TB a day of downloads** per Google Cloud project, plus a per-minute request quota. Long jobs will slow down; the app backs off automatically.
- **750 GB a day of uploads** per Google account.
- **Very popular public files can lock for 24 hours** ("download quota exceeded"). That file is reported; the rest of the job continues.

## How it is built

A [Tauri 2](https://tauri.app) desktop app. Rust does all the network, disk and
database work; the React interface only shows state and sends commands.

```
src-tauri/src/
├─ drive/     link parsing, HTTP client with retry, folder walking, Docs export
├─ engine/    parallel range downloads, scheduling, checksum verification
├─ store/     SQLite database, sync decisions
├─ fsops/     Windows-safe file names, moving the output folder
├─ upload/    resumable uploads to Drive
├─ auth/      Google sign-in (OAuth with PKCE), Windows Credential Manager
├─ control/   optional local endpoint for AI assistants (off by default)
└─ bin/cli.rs the command-line tool
src/          React screens: Library, Add link, Transfers, Uploads, Settings, Setup
mcp/          MCP bridge so Claude and other assistants can drive the app
```

Developer setup, tests and conventions are in [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
