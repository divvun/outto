# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project

`outto` is a cross-platform installer/uninstaller framework — a declarative replacement for Inno Setup. Manifests are TOML; output is a single self-extracting signed binary with rollback and a proper uninstaller. **Windows** produces a `.exe`; **macOS** produces a `.app` bundle (SFX `.app` wrapping an inner installer `.app` with the payload in its `Contents/Resources`).

## Workspace layout

All code under `crates/`; the root crate is retired.

- `crates/core` → `outto-core`. Platform-neutral framework: config scaffolding, the `.box` archive packer, neutral action primitives (file copy, directory create, command exec, prereq checks, signing), the generic `InstallManifest<A>` with the `RollbackAction` trait, callbacks. No `windows-sys` at the crate surface.
- `crates/windows` → `outto-windows` (`#![cfg(windows)]`). Windows Config schema, install/uninstall pipelines, registry/COM/services/shortcuts/fonts/associations/environment actions, UAC elevation, ARP registration, PE section embedding, `WindowsAction` enum with `RollbackAction` impl.
- `crates/macos` → `outto-macos` (`#![cfg(target_os = "macos")]`). macOS Config schema, install/uninstall pipelines, launchd/plist/symlinks/fonts/shell-rc actions, Authorization Services + `SMJobSubmit` self-elevation (Touch ID capable), Mach-O header reading, receipt-file detection, `MacosAction` enum with `RollbackAction` impl.
- `crates/cli` → binary `outto`. Build-time tool. On Windows: packs to `.box`, embeds as PE section in `outto-gui.exe`, optionally wraps in SFX. On macOS: packs to `.box`, puts it in the `Contents/Resources` of the inner installer `.app`, built around `outto-gui`, optionally tars + zstd's it and wraps in an SFX `.app`.
- `crates/gui` → binary `outto-gui` (iced). Cross-platform installer GUI. On both Windows and macOS doubles as the installer template — when invoked without args it extracts the embedded payload (from a PE section, or the app's `Contents/Resources`) and runs the install.
- `crates/uninstall` → binary `outto-uninstall` (iced). Cross-platform uninstaller GUI.
- `crates/sfx` → `outto-sfx` (Windows-only). PE self-extractor.
- `crates/sfx-macos` → `outto-sfx-macos` (macOS-only). Self-extractor: zstd-decompresses, from its `Contents/Resources`, the tarballed installer `.app` to `$TMPDIR`, execs it.

`box-format` is a path dependency at `../../../box` (`divvun/box/`).

## Build / test

Dev iteration:

```
cargo +nightly check --workspace
cargo +nightly test -p outto-core
cargo +nightly test -p outto-macos      # runs on macOS host; tests/bundles.rs installs for real in a temporary $HOME
```

Release builds need nightly, `-Zbuild-std=std` and `-Zpanic-immediate-abort --config 'profile.release.panic="immediate-abort"'`; the release scripts pass all three. The manifest itself says `panic = "abort"` and uses no nightly Cargo feature, so stable Cargo can read it when another project, such as Pahkat, depends on an outto crate.

- **Windows**: `./scripts/build-release.ps1` (PowerShell) → `target/release/outto-setup.exe`. `./scripts/check-windows-installer.ps1` tries real installers on a Windows machine. From macOS, the cross-built tests and installers also run under Wine (in a `WINEPREFIX` of their own), but for what it lacks: PowerShell, `icacls`, files in use.
- **macOS**: `./scripts/build-release.sh` → `target/release/outto-setup.app`. `./scripts/check-macos-installer.sh <toolkit>` then checks real installers and uninstallers made with a universal build, on both architectures. Pass `--sign "codesign --sign 'Developer ID Application: XYZ (TEAMID)' --deep --options runtime #{file}"` to sign each layer, and `--notarize --keychain-profile <name>` to submit to Apple's notary service and staple.

Windows binaries cross-build from macOS with cargo-xwin. The resource step (version info and the UAC manifest) needs MinGW's windres, from Homebrew's `mingw-w64`:

```
RC=x86_64-w64-mingw32-windres cargo +nightly xwin build -p outto-gui -p outto-uninstall --target x86_64-pc-windows-msvc
```

Admin-only Windows integration tests live in `crates/windows/tests/admin_integration.rs` (need an elevated shell + `cargo nextest run -P admin --run-ignored ignored-only`).

## Core ↔ platform contract

1. **Generic manifest**: `outto_core::InstallManifest<A>` where `A: RollbackAction`. Each platform defines its own `Action` enum with a `From<CoreAction>` impl (for recording neutral actions like `FileCopied`, `DirectoryCreated`, `CommandExecuted`) and a `RollbackAction` impl (which owns the OS-specific reverse semantics — registry rollback on Windows, launchctl bootout on macOS, plist value restoration, etc.).
2. **Platform install entry points**: each platform crate exports `pub fn install()` / `pub fn uninstall_package()`. Binaries select via `#[cfg(windows)] use outto_windows as platform; #[cfg(target_os = "macos")] use outto_macos as platform;`. Core has no top-level install fn.
3. **`Config` type**: platform-specific. `outto_windows::Config` has registry/services/COM/shortcuts sections; `outto_macos::Config` has launchd/plist/symlinks/bundle sections. Binaries type-alias via `platform::Config`.

## Transactionality

Every mutation is recorded as an `Action` variant *before* it completes. Install failure triggers `rollback_actions` which walks the recorded list in reverse and calls `RollbackAction::rollback(&self, restore_backups: bool, callbacks)` on each. Uninstall uses the same mechanism with `restore_backups = false`.

To add a new action type:
1. Add a variant to the platform's `Action` enum (data-only — no runtime behaviour yet).
2. Record it from the relevant action module, with what the mutation replaces, which a failed update has to put back: the version before it stays installed. If the mutation can fail halfway, record it first. On Windows that state goes in a `previous` field with `#[serde(skip)]`, since a receipt has no use for it, and `crates/windows/tests/failed_update.rs` compares everything before and after a failed update.
3. Extend `impl RollbackAction for <PlatformAction>` with the reverse.
4. If admin-only, add an `#[ignore]` integration test.

## Receipt tracking

Where we stash per-install metadata (the "Add/Remove Programs" analog):

- **Windows**: `{install_dir}/.outto/{package_id}/manifest.json` + ARP registry entry at `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{package_id}` with `ManagedBy = "outto"`.
- **macOS**: `~/Library/no.divvun.install/packages/<pkg-id>/` (user scope) or `/Library/no.divvun.install/packages/<pkg-id>/` (system scope). Contains `manifest.json`, `receipt.json` (compact metadata), and `uninstall.app/`. Enumeration walks both bases; `detect::detect_existing_install` checks user first.

## TOML schemas

The two platforms have **separate** schemas, in separate files:

- **`outto.toml`**: Windows schema. Has `[[registry]]`, `[[shortcuts]]`, `[[services]]`, `[[com]]`, `[[associations]]`, `[[fonts]]`, `[[environment]]`, `[reboot]`, etc. Defined in `outto_core::config`.
- **`outto.macos.toml`**: macOS schema. Has `[[launchd]]`, `[[plist]]`, `[[symlinks]]`, `[[fonts]]` (simpler), `[[environment]]` (shell rc blocks), `[[associations]]` (lsregister wrapper), `[privileges]`, `[[retire]]` (one entry per product another installer left: its paths, pkg receipts and launchd jobs, removed after a successful install, never rolled back; `actions/retire.rs`). Defined in `outto_macos::config`.

Every struct in both schemas has `#[serde(deny_unknown_fields)]`, which a test checks: an outto that doesn't know a key must say so. A key that is parsed but not acted on is a gap to list in the README.

Common sections on both: `[package]`, `[[files]]`, `[[dirs]]`, `[[run]]`, `[[prerequisites]]`, `[[components]]`, `[upgrade]`, `[uninstall]`, `[logging]`.

### macOS path variables

Added by `outto_macos::paths::with_macos_env()`:

| Variable | Value |
|---|---|
| `#{app}` | resolved install dir (typically `/Applications/MyApp.app`) |
| `#{applications}` | `/Applications` |
| `#{user_applications}` | `~/Applications` |
| `#{home}`, `#{user_library}`, `#{library}` | the obvious paths |
| `#{local}`, `#{local_bin}` | `/usr/local`, `/usr/local/bin` |
| `#{launch_agents_user}` / `#{launch_agents_system}` / `#{launch_daemons}` | launchd dirs |
| `#{fonts_user}` / `#{fonts_system}` | `~/Library/Fonts` / `/Library/Fonts` |
| `#{prefs_user}` / `#{prefs_system}` | Preferences dirs |
| `#{app_support_user}` / `#{app_support_system}` | Application Support dirs |
| `#{tmp}` | `$TMPDIR` |
| `#{package.name}`, `#{package.version}` | shared |

### What an elevated process may trust

Any program of the user's can change what the user can: the installer in Downloads, `$TMPDIR` or `%TEMP%`, `$HOME`, the environment. An elevated process must not run, copy, or write through anything there.

- **macOS** (`outto_macos::trust`): the installer notes the SHA-256 of its program and payload as it starts. The root job is `/bin/sh` with a fixed script, which copies both into a new root-only folder, checks them there and runs that copy, which unpacks its own payload. Only the choices made in the window are passed on, as arguments. The uninstaller runs from where it is, once `only_root_can_change` holds for it. Root reads receipts only in `/Library`, and writes to the progress file and the log only if they are files of the user who started it (`outto_core::handed_over`, `--started-by`).
- **Windows**: every binary asks for elevation as it starts, so it is all one process. `outto_windows::startup::harden`, first in each `main`, limits DLLs to System32 (those loaded before `main` are up to `/DEPENDENTLOADFLAG` in the `build.rs`, which does not reach what they load in turn: an import that needs more than Windows' `KnownDLLs` has to be in the `/DELAYLOAD` list there, which `check-windows-installer.ps1` checks) and replaces the environment but for what says who the user is, for the programs outto starts too. Folders come from Windows (`paths.rs`), not from `env::var`. outto unpacks into `outto_windows::private_dir`, which only Administrators can write to, and starts programs through `outto_core::system_program`: by a full path, or Windows' own, and in System32.

`cargo +nightly run -p outto-macos --example elevate` tries the macOS half for real, password and all.

### macOS elevation

For actions that touch `/Library`, `/usr/local`, `/Library/LaunchDaemons`, etc. (when `[privileges] required = "admin"` or `"auto"` with an install path under one of those roots), the work runs as a one-shot root launchd job (Sparkle 2's approach): `AuthorizationCopyRights` on a per-package custom right (`no.divvun.outto.<pkg-id>.<install|uninstall>.v1`, rule `authenticate-admin`, registered on first use) with `ExtendRights | InteractionAllowed`, then `SMJobSubmit` to the system domain with the same `AuthorizationRef` (`RunAtLoad` + `LaunchOnlyOnce`, label `no.divvun.outto.elevated`). Unlike `osascript ... with administrator privileges` (`system.privilege.admin`), authd allows Touch ID for this right. The job streams JSON progress to a file the unprivileged GUI tails (`run_elevated`); headless runs use `elevate_self`, which forwards that stream to the caller's callbacks. authd caches the prompt wording per right name — bump `RIGHT_VERSION` in `elevation.rs` when changing it.

## Conventions / gotchas

- Edition 2024 on all crates, inherited via `[workspace.package]`. Dependency versions live in `[workspace.dependencies]` in the root `Cargo.toml`; member crates use `dep.workspace = true` and add per-crate features on top (e.g. `windows-sys`, `box-format`).
- `.cargo/config.toml` forces `+crt-static` on `x86_64-pc-windows-msvc`.
- Windows API calls go through `windows-sys` (not `windows`).
- macOS .app bundles copied via `ditto` — never `fs::copy` / `cp -r`, which lose xattrs and resource forks. `outto_macos::bundle` does it, and is the only place that puts a bundle in place or removes one: never at its own path, always by rename.
- An install that runs as root must leave nothing in a system folder that a user can change: `outto_macos::ownership`. An action that writes a file there calls it.
- A `FileCopied` record on macOS can be of a folder (`bundle`). Anything that undoes, orphans or backs up a path must go through `outto_macos::bundle`, not `fs::remove_file`.
- macOS installers are copies of the binaries beside `outto`, so universal binaries (`scripts/build-release.sh --target universal-apple-darwin`) give installers for both architectures. `--pkg` needs thin ones: it makes a package per architecture.
- Codesign *after* embedding: `outto build` embeds first, then invokes the `--sign` command so the signature covers the new segment.
- macOS tests run on any macOS host without needing sudo — the elevation path is only exercised manually (`sudo cargo run` or double-click a real installer).
