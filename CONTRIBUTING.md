# Contributing

Thanks for helping! Bug reports, ideas and pull requests are all welcome.

## Reporting a bug

Open an [issue](../../issues/new/choose) and include what you did, what you expected,
and what happened. The log files in `%APPDATA%\Spillway` (`spillway.log.*`) help a lot,
but **remove any links, file names or folder names you don't want public** first.
Security problems go through [SECURITY.md](SECURITY.md) instead.

## Development setup

Install the tools from [Build from source](docs/INSTALL.md#build-from-source), then:

```powershell
npm install
```

```powershell
npm run tauri dev
```

## Before you open a pull request

All of these must pass (CI runs them too):

```powershell
cargo fmt --manifest-path src-tauri/Cargo.toml --check
```

```powershell
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
```

```powershell
cargo test --manifest-path src-tauri/Cargo.toml
```

```powershell
npm run build
```

```powershell
npm run test:mcp
```

The tests run against a local mock of the Drive API: no network and no Google
credentials needed.

## Ground rules

- **Rust owns the work.** Network, disk and database logic lives in `src-tauri/`; the
  React side only shows state and sends commands.
- **Never destructive.** Nothing may delete or overwrite a user's files, or change
  anything in their Drive beyond creating uploaded files.
- **Drive data is untrusted.** File names, folder names and API responses come from
  whoever shared the link. Clean them (`fsops::paths`) before they reach the disk.
- **No secrets in files or logs.** Credentials go through `auth::store` only.
- Pure logic (`drive/url.rs`, `fsops/paths.rs`, `engine/segments.rs`, `store/plan.rs`)
  stays free of I/O so it can be unit-tested; add a test with every fix.
- Commit messages: `feat: …`, `fix: …`, `docs: …`, `refactor: …`, `test: …`, `chore: …`.

By contributing you agree your work is released under the [MIT License](LICENSE).
