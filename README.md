<div align="center">

<img src="docs/assets/logo.svg" alt="Spillway logo" width="112" height="112">

# Spillway

A free, open-source **Google Drive downloader** for Windows.<br>
**Download whole Google Drive folders to Windows as real files.**<br>
Fast, resumable, never zipped.

[![Latest release](https://img.shields.io/github/v/release/Monarchix/spillway?style=flat-square&color=0a84ff&label=release)](https://github.com/Monarchix/spillway/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/Monarchix/spillway/total?style=flat-square&color=ff9f0a)](https://github.com/Monarchix/spillway/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/Monarchix/spillway/ci.yml?branch=main&style=flat-square&label=tests)](https://github.com/Monarchix/spillway/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/github/license/Monarchix/spillway?style=flat-square&color=30d158)](LICENSE)
<br>
[![Windows 10 | 11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?style=flat-square&logo=windows&logoColor=white)](docs/INSTALL.md)
[![Built with Tauri](https://img.shields.io/badge/built%20with-Tauri%202-24C8DB?style=flat-square&logo=tauri&logoColor=white)](https://tauri.app)
[![Rust](https://img.shields.io/badge/Rust-safe%20code%20only-dea584?style=flat-square&logo=rust&logoColor=white)](CONTRIBUTING.md)
[![No telemetry](https://img.shields.io/badge/telemetry-none-555?style=flat-square)](SECURITY.md)

<br>

[![Download for Windows](https://img.shields.io/badge/Download%20for%20Windows-0a84ff?style=for-the-badge&logo=windows&logoColor=white)](https://github.com/Monarchix/spillway/releases/latest)

[Install guide](docs/INSTALL.md) · [Usage guide](docs/USAGE.md) · [Troubleshooting](docs/USAGE.md#troubleshooting) · [Report a bug](https://github.com/Monarchix/spillway/issues/new/choose)

</div>

---

## Why Spillway?

Google Drive's **Download** button zips the whole folder on Google's side first. On big
folders it is slow, it can't resume, and it often fails without saying why.

Spillway skips the zip. It downloads every file straight to your disk, many at once,
keeps the folder structure, picks up at the exact byte if anything stops it, and on the
next run fetches only what changed.

<p align="center">
  <b>🔗 Paste a Drive link</b> &nbsp;→&nbsp; <b>📊 See files &amp; size</b> &nbsp;→&nbsp; <b>⚡ Parallel, resumable download</b> &nbsp;→&nbsp; <b>📁 Real files in your folder</b>
</p>

## Features

| | |
|---|---|
| 📁 **Real files, never zipped** | Every folder, subfolder and video lands on disk exactly as it is in Drive |
| ⚡ **Fast** | Many files at once, big files split into parallel pieces |
| ⏯️ **Pause & resume anywhere** | Pause instantly, close the app, restart the PC: it continues from the exact byte |
| 🔄 **Smart sync** | Re-runs fetch only what changed; moved files are moved on disk, not downloaded again |
| 🛡️ **Never deletes your files** | Files deleted in Drive stay on your disk; changed files keep the old copy |
| ⬆️ **Uploads too** | Send a local folder into a Drive folder, resumable |
| 📄 **Google Docs** | Docs, Sheets and Slides saved as `.docx`, `.xlsx`, `.pptx` or PDF |
| 🌙 **Runs your way** | Speed limit, overnight-only schedule, proxy, keep-awake, tray icon, notifications |
| ⌨️ **Command line** | `spillway-cli` for scripts and scheduled tasks |
| 🤖 **AI assistant control** | Optional: let Claude or any MCP assistant run downloads for you |

## Get started

1. **Install.** Download `Spillway_x.y.z_x64-setup.exe` from the [latest release](https://github.com/Monarchix/spillway/releases/latest) and run it.
   → [Install guide](docs/INSTALL.md#1-install-the-app)
2. **Connect Google Drive.** The app's setup screen walks you through it: 2 minutes for public links, about 10 for full access.
   → [Connect guide](docs/INSTALL.md#2-connect-to-google-drive)
3. **Download.** Paste a Drive link, choose a folder, press **Download**.
   → [Usage guide](docs/USAGE.md)

> [!TIP]
> **"Windows protected your PC"?** The installer isn't code-signed yet. Click
> **More info → Run anyway**, or [build it from source](docs/INSTALL.md#build-from-source).

**On a Mac?** See the [macOS install guide](docs/install-macos.md).

## Documentation

| Guide | What's inside |
|---|---|
| 📦 [Installation](docs/INSTALL.md) | Install, connect your Google account, uninstall, build from source |
| 📘 [Usage](docs/USAGE.md) | Downloading, syncing, uploads, settings, command line, AI control |
| 🩺 [Troubleshooting](docs/USAGE.md#troubleshooting) | Fixes for the common problems |
| 🔒 [Security](SECURITY.md) | How your data and keys are protected, and how to report a problem |
| 🤝 [Contributing](CONTRIBUTING.md) | Dev setup, tests and ground rules |

## Good to know

> [!NOTE]
> These limits come from Google, not from Spillway. The app works within them and
> tells you when you hit one.

- **About 1 TB a day of downloads** per Google Cloud project. Long jobs slow down; Spillway backs off automatically.
- **750 GB a day of uploads** per Google account.
- **Very popular public files can lock for 24 hours.** That file is reported; the rest of the job continues.

Your files and keys never go through anyone else: Spillway talks only to Google, using
credentials from your own Google Cloud project, and keeps them in the Windows Credential
Manager. More in [SECURITY.md](SECURITY.md).

<details>
<summary><b>🛠️ How it's built</b></summary>
<br>

A [Tauri 2](https://tauri.app) desktop app. Rust does all the network, disk and database
work; the React interface only shows state and sends commands.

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

</details>

## Contributing

Bug reports, ideas and pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md).
For security issues, please use [private reporting](SECURITY.md) instead of a public issue.

## License

[MIT](LICENSE). Spillway is an independent project, not made by or affiliated with Google.
