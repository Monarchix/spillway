# Security policy

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Use GitHub's
[private vulnerability reporting](../../security/advisories/new) instead
(**Security → Report a vulnerability** on the repository page). You'll get a reply as
soon as possible, and credit in the fix's release notes if you want it.

Only the latest release is supported with fixes.

## How Spillway protects you

- **No servers in between.** The app talks only to Google's APIs, with credentials you
  create in your own Google Cloud project. Nothing is sent anywhere else, and there is
  no telemetry.
- **Secrets stay in the Windows Credential Manager** (API key, OAuth client secret,
  refresh token, proxy password), never in a file, the database or the logs. The API
  key is sent in a request header, so it never appears in a URL or an error message.
  A saved proxy password is only ever sent to the proxy it was saved for.
- **Google sign-in** uses OAuth 2.0 with PKCE and a `state` check, in your normal
  browser (never an embedded window), on a random loopback port.
- **Drive file names are untrusted.** Every name is cleaned before it touches the disk:
  path separators, `..`, `:` (alternate data streams), control characters, trailing
  dots and spaces, and reserved device names (`CON`, `NUL`, `COM1`, `CONIN$`, …) are
  neutralised, so a file cannot escape the folder you chose.
- **Never destructive.** Spillway does not delete or overwrite your files on sync, and
  never edits or deletes anything in your Google Drive; uploads only create new files.
- **AI control is off by default.** When switched on it listens on `127.0.0.1` only,
  with a random per-launch token compared in constant time; browser requests (any
  `Origin` header) and foreign `Host` headers are refused, which blocks web pages and
  DNS-rebinding attacks. Destructive actions need a second switch that resets on
  restart plus an explicit confirmation. System locations (drive roots, Windows,
  Program Files, ProgramData, AppData, Start Menu) and network paths are refused.
- **Locked-down app shell.** A strict Content Security Policy, no shell access from the
  interface, links open only for `https://` URLs, and the Rust code forbids `unsafe`.

## Known trade-offs

- The installer is **not code-signed** yet, so Windows SmartScreen warns on first run.
  You can build it yourself from source instead.
- Google sign-in requests both the read-only and the full Drive permission at once,
  because full access is the only way to upload into an existing folder. Google's
  consent screen lets you untick the second one; downloads still work without it.
