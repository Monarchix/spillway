# <img src="assets/logo.svg" width="36" height="36" align="top" alt=""> Installation guide

This takes about 15 minutes the first time: 2 minutes to install, the rest to connect
your Google account. You only do it once.

- [1. Install the app](#1-install-the-app)
- [2. Connect to Google Drive](#2-connect-to-google-drive)
  - [Option A: public links only (2 minutes)](#option-a-public-links-only-2-minutes)
  - [Option B: full access (10 minutes)](#option-b-full-access-10-minutes)
- [3. Optional: the command-line tool](#3-optional-the-command-line-tool)
- [Uninstall](#uninstall)
- [Build from source](#build-from-source)

---

## 1. Install the app

**You need:** Windows 10 or 11, 64-bit.

1. Open the [latest release](../../../releases/latest).
2. Under **Assets**, download `Spillway_x.y.z_x64-setup.exe`.
3. Run it. It installs for your user only, so it does not ask for admin rights.
4. **"Windows protected your PC"?** The installer is not code-signed yet (a signing
   certificate costs money every year). Click **More info → Run anyway**. If you would
   rather not, [build it yourself](#build-from-source) from the source code.
5. Start **Spillway** from the Start menu.

Spillway uses Microsoft Edge WebView2 to draw its window. It is already part of
Windows 11 and most Windows 10 PCs; if it is missing, the installer downloads it.

## 2. Connect to Google Drive

Google does not allow an app to read Drive without permission, and Spillway does not
run its own servers. So you create your own free "key" in Google Cloud, and Spillway
talks to Google directly on your behalf. Your files and passwords never go through
anyone else.

The app opens the **Connect to Google Drive** screen on first launch (you can come
back to it from **Settings**). It has buttons that open each Google page for you.
Pick one option:

| | Option A: API key | Option B: Google sign-in |
|---|---|---|
| Time | 2 minutes | 10 minutes |
| Folders shared as "Anyone with the link" | ✅ | ✅ |
| Folders shared with you privately | ❌ | ✅ |
| Your own Drive and Shared Drives | ❌ | ✅ |
| Uploads | ❌ | ✅ |

You can set up both. You can also start with A and add B later.

### Option A: public links only (2 minutes)

1. Open [Google Cloud: create a project](https://console.cloud.google.com/projectcreate).
   Sign in with any Google account, give the project a name (e.g. `spillway`), press **Create**.
2. Open [Enable the Drive API](https://console.cloud.google.com/apis/library/drive.googleapis.com),
   make sure your new project is selected at the top, press **Enable**.
3. Open [Credentials](https://console.cloud.google.com/apis/credentials) →
   **Create credentials → API key**. Copy the key.
4. Recommended: click the new key → **API restrictions → Restrict key** → tick
   **Google Drive API** → **Save**. Then the key can't be used for anything else.
5. In Spillway, paste it into **API key** and press **Save**.

Done. Any "anyone with the link" folder now works.

### Option B: full access (10 minutes)

1. **Create a project** and **enable the Drive API**: steps 1 and 2 of Option A (skip if you already did them).
2. Open **[Google Auth Platform](https://console.cloud.google.com/auth/overview)** and press **Get started**.
   - App name: `Spillway` (anything works). Support email: your email.
   - Audience: **External**. Contact email: your email. Agree and **Create**.
3. Go to **[Audience](https://console.cloud.google.com/auth/audience)** and press **Publish app**, then **Confirm**,
   so the status says **In production**.

   > ⚠️ **This is the step people miss.** In "Testing" status, Google signs you out
   > every 7 days. "In production" here only means "not in testing"; nobody reviews it
   > and nobody else can use it.

4. Go to **[Clients](https://console.cloud.google.com/auth/clients)** → **Create client**.
   - Application type: **Desktop app**. Name: anything. **Create**.
   - Copy the **Client ID** and **Client secret**.
5. In Spillway, paste both and press **Sign in**. Your browser opens.
6. Google shows **"Google hasn't verified this app"**. That is expected: the "app" is
   the project you just made, and you are its only user. Click **Advanced → Go to
   Spillway (unsafe) → Continue**.
7. Google asks for two permissions:
   - **See and download your Google Drive files** is needed to download.
   - **See, edit, create and delete your Google Drive files** is needed only for
     **uploads**. Untick it if you only want to download; you can sign in again later
     from the Uploads screen. Spillway never edits or deletes anything in your Drive;
     it only creates new files when you upload.
8. The browser says **"Spillway is connected"**. Close the tab and go back to the app.

**Where your keys are kept:** the API key, client secret and sign-in token are stored
in the **Windows Credential Manager** (encrypted for your Windows user), never in a
plain file. To remove them, use **Sign out** in the app, or delete the entries named
`spillway.drive` in Windows Credential Manager.

## 3. Optional: the command-line tool

`spillway-cli.exe` does everything the app does, from a terminal: handy for scripts
and scheduled tasks. Download it from the same release page and put it anywhere
(for example next to the app). It shares the app's settings, sign-in and job list.

```powershell
spillway-cli jobs
```

See the [usage guide](USAGE.md#command-line-tool) for every command.

## Uninstall

**Settings → Apps → Installed apps → Spillway → Uninstall.**

Your downloaded files are never touched. To remove everything else as well:

- the job database and logs: delete `%APPDATA%\Spillway`
- the saved keys: delete the `spillway.drive` entries in Windows Credential Manager
- in each download folder, the hidden `.spillway` folder (used for resume), if any is left

---

## Build from source

You need:

- [Node.js](https://nodejs.org) 20 or newer
- [Rust](https://rustup.rs) (stable, with the default MSVC toolchain)
- [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the **Desktop development with C++** workload

```powershell
git clone https://github.com/Monarchix/spillway.git
```

```powershell
cd spillway
```

```powershell
npm install
```

```powershell
npm run tauri build
```

The installer is written to `src-tauri\target\release\bundle\nsis\`, and the command-line
tool to `src-tauri\target\release\spillway-cli.exe`.

To run it in development mode with live reload instead:

```powershell
npm run tauri dev
```
