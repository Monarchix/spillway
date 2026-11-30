# <img src="assets/logo.svg" width="36" height="36" align="top" alt=""> Usage guide

Not installed yet? Start with the [installation guide](INSTALL.md).

- [The screens](#the-screens)
- [Download a Drive folder](#download-a-drive-folder)
- [Watch, pause and resume](#watch-pause-and-resume)
- [Sync it again later](#sync-it-again-later)
- [Move the download folder](#move-the-download-folder)
- [Upload a folder to Drive](#upload-a-folder-to-drive)
- [Settings](#settings)
- [Command-line tool](#command-line-tool)
- [Let an AI assistant control Spillway](#let-an-ai-assistant-control-spillway)
- [Troubleshooting](#troubleshooting)

---

## The screens

| Screen | What it is for |
|---|---|
| **Library** | Every Drive folder you are tracking, with size, progress and the last sync |
| **Add link** | Paste a Drive link, check its size, choose where it goes |
| **Transfers** | Live progress, speed, time left, and every file's state |
| **Uploads** | Send local folders or files into Google Drive |
| **Settings** | Speed, schedule, proxy, notifications, and AI control |

## Download a Drive folder

1. Copy the folder's link in Google Drive (**Share → Copy link**), or copy it from
   wherever someone sent it. If a Drive link is already on your clipboard, Spillway
   offers to use it.
2. Open **Add link** and paste it into **Google Drive link**.
3. Spillway counts what is inside: **Folders**, **Files**, **Total size**, and how many
   **Google Docs** need converting. On a huge folder this can take a minute; the
   numbers climb as it goes.
4. Optional: **Choose what to download** to untick subfolders or files you don't want.
5. Set **Save to**: the folder on your PC the files go into. The Drive folder's
   structure is recreated inside it.
6. Press **Download**.

Tips:

- **Download to an SSD if you can.** On a slow USB or hard drive Spillway warns you,
  and suggests a fast **temp folder** (Settings) where files are assembled before
  being moved into place.
- A link to a **single file** works too.
- Old links that include `resourcekey=` in them work as they are.

## Watch, pause and resume

The **Transfers** screen shows the total, speed and time remaining, plus every file
grouped by folder. You can filter by state, search for a file, and sort folders.

- **Pause** stops immediately. Nothing is lost: each file resumes from the exact byte
  it reached.
- You can also **close the app or shut down the PC**. Next time, press **Resume**
  (or **Sync**) and it carries on.
- Right-click-style row actions let you **cancel** one file (it stays out of future
  syncs until you retry it) or bump it to the front.
- Files that fail (for example a file Google has locked for 24 hours) are listed
  with the reason. **Retry** requeues them all.
- With **Notify me when a job finishes** on, you get a Windows notification at the end,
  and the tray icon keeps working while the window is closed.

## Sync it again later

Open **Library** and press **Sync** on a job. Spillway checks Drive and fetches only
what is missing or changed:

| In Drive | On your PC |
|---|---|
| New file | Downloaded |
| File unchanged | Nothing happens |
| File changed | New version downloaded; the old one is kept as `name (superseded).ext` |
| File moved or renamed | Moved or renamed on disk, not downloaded again |
| File deleted | **Kept** on your disk (Spillway never deletes your files) |
| Same file in two places | Stored once (hard link), so it doesn't use the space twice |

**Verify** (on a job) checks the files on disk; **deep verify** also compares every
file's checksum against Google's and re-downloads anything damaged.

## Move the download folder

Choose **Move output folder** on a job and pick the new location. On the same drive
it is instant; to another drive the files are copied safely and resume if
interrupted. The job keeps working from the new place.

To delete a job from the list without touching any files, use **Remove from library**.

## Upload a folder to Drive

Needs Option B sign-in with the upload permission (see the
[installation guide](INSTALL.md#option-b-full-access-10-minutes)). If you didn't
grant it, the Uploads screen shows **Sign in with Google to upload**.

1. Open **Uploads → New upload**.
2. **What to upload**: a folder, or individual files.
3. **Destination in Google Drive**: paste the link of the Drive folder to upload into.
4. Press **Start**. You can pause, resume or **Stop upload** at any time. Pausing keeps
   progress; stopping discards the half-sent part of the current files.

Running the same upload again sends only what Drive doesn't already have.

## Settings

| Setting | What it does | Default advice |
|---|---|---|
| **Files at once** | How many files download in parallel | Raise for many small files |
| **Parallel chunks per large file** | How many pieces one big file is split into | Raise if one big file is slow |
| **Chunk size** / **Split files larger than** | When and how finely big files are split | Leave as is |
| **Peak simultaneous connections** | Hard cap on total connections | Lower if your router struggles |
| **Download order** | e.g. big files first, or folder order | Personal preference |
| **Limit (Mbps)** | Speed cap so others on your network can still browse | Off |
| **Only run between set hours** | e.g. only overnight; jobs pause and resume on their own | Off |
| **Keep the computer awake** | Stops sleep during a transfer | On |
| **Notify me when a job finishes** | Windows notification | On |
| **Connection** | System proxy, a SOCKS5 proxy, or connect directly | System |
| **Temp folder for downloads** | Where files are assembled before being moved into place | None |
| **Allow Claude control** | Lets an AI assistant operate the app ([see below](#let-an-ai-assistant-control-spillway)) | Off |

Press **Save settings** after changing anything.

## Command-line tool

`spillway-cli.exe` uses the same jobs, settings and sign-in as the app. The app does
not need to be open (but don't run the same job in both at once).

```powershell
spillway-cli add "https://drive.google.com/drive/folders/XXXX" "D:\Downloads\Course"
```

```powershell
spillway-cli sync 1
```

| Command | What it does |
|---|---|
| `jobs` | List every job with size and progress |
| `add <drive-url> <folder> [name]` | Track a Drive folder, downloading into `<folder>` |
| `sync <job-id>` | Fetch whatever is missing (resumable; Ctrl+C pauses) |
| `status <job-id>` | Per-folder progress and anything stuck |
| `retry <job-id>` | Requeue every cancelled or failed file |
| `cancel <job-id> <rel-path>` | Stop one file and keep it out of future runs |
| `relocate <job-id> <folder>` | Move a job's output folder, files and all |
| `verify <job-id> [--deep]` | Check files on disk; `--deep` compares checksums |
| `rm <job-id>` | Forget a job (never deletes downloaded files) |
| `uploads` | List uploads |
| `upload-add <folder> <drive-url> [name]` | Send a local folder into a Drive folder |
| `upload <upload-id>` | Send whatever Drive is missing |
| `settings` / `settings key=value ...` | Show or change transfer settings |
| `auth` | Show which credentials are stored (never prints them) |
| `parse <drive-url>` | Show how a link is understood |
| `scan <drive-url>` | Count a link's files and size without downloading |
| `diagnose <drive-url>` | Make one real request and print Google's raw reply |

## Let an AI assistant control Spillway

Spillway can be operated by Claude (or any assistant that supports the
[Model Context Protocol](https://modelcontextprotocol.io)), so you can say things like
*"download this Drive link to D:\Course and tell me when it's done"*.

It is **off by default** and stays local to your PC:

1. In **Settings**, switch on **Allow Claude control**. Spillway starts a small
   endpoint that only accepts connections from this computer, protected by a random
   key that changes every time the app starts.
2. Install [Node.js](https://nodejs.org) 22.18 or newer.
3. Add the bridge to your assistant. For Claude Code:

   ```powershell
   claude mcp add spillway -- node "C:\path\to\spillway\mcp\spillway-mcp.ts"
   ```

   For Claude Desktop or other clients, add a server with command `node` and the path
   to `mcp\spillway-mcp.ts` as its argument.

The assistant can list jobs, add links, start, pause, retry and watch progress.
Actions that remove or overwrite things (deleting a job, stopping an upload) need a
second switch, **Allow destructive actions**, which resets every time the app
restarts, *and* your explicit yes in the chat. The assistant can never read your
keys or passwords, and it can't save into system folders such as Windows,
Program Files or AppData.

## Troubleshooting

| Problem | Fix |
|---|---|
| **Signed out every week** | Your Google Cloud app is still in "Testing". Open [Audience](https://console.cloud.google.com/auth/audience) → **Publish app**, then sign in again |
| **"Google hasn't verified this app"** | Expected for your own project. **Advanced → Go to Spillway** |
| **"File not found" on a link that opens in the browser** | The folder is private: an API key only reads "anyone with the link" folders. Use Google sign-in (Option B) |
| **One file says "quota exceeded" / locked** | Google limits very popular public files for 24 hours. Retry the next day; the rest of the job is unaffected. Making your own copy of the file in Drive and downloading that also works |
| **Everything slows down after many hours** | You have hit Google's daily limit for your project. It resets within 24 hours; the app backs off by itself |
| **Slow on a USB / hard drive** | Set a **Temp folder for downloads** on an SSD in Settings |
| **Behind a company proxy or VPN** | Settings → **Connection** → system proxy or SOCKS5 |
| **Something else** | Run `spillway-cli diagnose <link>` and look at the logs in `%APPDATA%\Spillway` (`spillway.log.*`). When opening an issue, remove any links or names you don't want public |
