# Installing Spillway on a Mac

Spillway also runs on macOS. This guide covers getting it onto your Mac, opening
it the first time, and removing it again. Once it is open, connecting your Google
account works the same as on Windows: see
[Connect to Google Drive](INSTALL.md#2-connect-to-google-drive).

**You need:** macOS 10.15 (Catalina) or newer.

- [1. Download](#1-download)
- [2. Install](#2-install)
- [3. Open it the first time](#3-open-it-the-first-time)
- [4. Sign in and the Keychain question](#4-sign-in-and-the-keychain-question)
- [Where Spillway keeps its files](#where-spillway-keeps-its-files)
- [Uninstall](#uninstall)
- [Known differences from Windows](#known-differences-from-windows)

---

## 1. Download

**For now**, the Mac version is built automatically on GitHub rather than
published as a release:

1. Open the repository's **Actions** tab and choose the **macOS build** workflow.
2. Click the most recent run with a green tick.
3. At the bottom of the page, under **Artifacts**, download
   `spillway-macos-universal`. You need to be signed in to GitHub to see it.
4. Double-click the downloaded `.zip` to unpack it. Inside is
   `Spillway_x.y.z_universal.dmg` (and a zipped copy of the app, which you can ignore).

**Later**, the `.dmg` will be attached to each version on the
[Releases page](../../../releases), next to the Windows installer.

### Apple silicon or Intel?

It doesn't matter. There is one download, and it is a *universal* app: the same
file runs natively on Macs with Apple silicon (M1, M2, M3, M4 and later) and on
older Intel Macs.

## 2. Install

1. Double-click the `.dmg` file. A window opens showing the Spillway icon and an
   **Applications** folder.
2. Drag the **Spillway** icon onto the **Applications** folder.
3. Close the window, then eject the disk image: in Finder's sidebar, click the
   eject arrow next to **Spillway**. You can then delete the `.dmg`.

## 3. Open it the first time

Spillway is not yet signed with an Apple Developer ID, so macOS will not open it
with a plain double-click the first time. You only need to do this once.

**On macOS 14 (Sonoma) or older:**

1. Open your **Applications** folder.
2. **Right-click** (or Control-click) **Spillway** and choose **Open**.
3. In the message that appears, click **Open**.

**On macOS 15 (Sequoia) or newer** the right-click trick no longer works:

1. Double-click **Spillway**. macOS says it can't check the app. Click **Done**
   (not *Move to Trash*).
2. Open **System Settings → Privacy & Security**.
3. Scroll down to the message about Spillway being blocked and click
   **Open Anyway**. Enter your Mac password if asked.
4. Double-click **Spillway** again and click **Open Anyway** once more.

After that, Spillway opens normally, like any other app.

### If macOS says the app "is damaged"

This message means macOS still has the "downloaded from the internet" mark on
the app and will not offer *Open Anyway*. You can clear that mark yourself:

1. Open **Terminal** (in Applications → Utilities).
2. Paste this line and press Return:

   ```
   xattr -dr com.apple.quarantine /Applications/Spillway.app
   ```

3. Open Spillway again.

Only do this for a copy you downloaded from this project's own GitHub page.

## 4. Sign in and the Keychain question

Spillway keeps your Google sign-in and keys in the macOS **Keychain**, the same
safe place Safari keeps your passwords. They are never written to a normal file.

When you sign in, or the first time Spillway starts after you have installed a
newer version, macOS may ask:

> *Spillway wants to use your confidential information stored in "spillway.drive" in your keychain.*

Type your Mac password and click **Always Allow**. If you click *Deny*,
Spillway cannot read your sign-in and will ask you to sign in again.

Because the app is not signed with a Developer ID, macOS treats every new
version as a new app, so this question can come back after each update.
That is expected.

## Where Spillway keeps its files

Your downloads go wherever you choose. Spillway's own files are in:

```
~/Library/Application Support/Spillway
```

That folder holds the job list (`spillway.db`) and the daily log files
(`spillway.log.<date>`). It is readable by your Mac account only.

To open it: in Finder choose **Go → Go to Folder…** (Shift-Command-G) and paste
the path above. Spillway's **Settings** screen also has a button that opens it.

## Uninstall

1. Quit Spillway: press Command-Q, or right-click its icon in the menu bar and choose **Quit**.
2. Drag **Spillway** from **Applications** to the **Trash**.

Your downloaded files are never touched. To remove everything else as well:

- **The job list and logs:** delete the folder
  `~/Library/Application Support/Spillway` (see above for how to find it).
- **The saved keys:** open **Keychain Access** (in Applications → Utilities),
  search for `spillway.drive`, and delete each entry it finds.
- **Resume data:** in each download folder, a hidden `.spillway` folder may be
  left behind. Press Shift-Command-. (period) in Finder to show hidden files,
  then delete it.

## Known differences from Windows

The Mac version is new. A few things work differently from Windows:

- **No SSD/HDD detection.** On Windows, Spillway notices when you download to a
  slow hard drive and suggests settings for it. On a Mac it can't tell, so it
  uses the normal settings. You can still pick a fast temp folder in Settings.
- **Moving a job's folder to another disk copies it.** A move within the same
  disk is instant. A move to a different disk (an external drive, for example)
  copies every file and then deletes the old copy, so it takes a while and needs
  enough free space on the new disk.
- **Some screens still mention Windows**, for example sample paths like
  `D:\Downloads` or "Windows Credential Manager". On a Mac read them as your own
  folders and the Keychain.
- **Very long file names are shortened.** A Mac allows shorter file names than
  Windows, especially for names in Persian, Arabic, Chinese and similar scripts.
  Spillway shortens such names (keeping the extension) instead of failing.
- **AI assistant control** works on a Mac for status, starting and pausing jobs,
  but it can't yet create a job or pick any folder there (new downloads, changing
  or moving a destination, uploads, the temp folder). Do those in the app itself.
- **Command-line tool:** it is inside the app, at
  `/Applications/Spillway.app/Contents/MacOS/spillway-cli`.
