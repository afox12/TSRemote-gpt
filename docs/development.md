# Development

## Requirements

| Tool | Version used | Notes |
|---|---|---|
| Windows | 10 / 11 x64 | the only supported platform |
| Rust | 1.100.0 (pinned in `rust-toolchain.toml`) | `rustup` installs it on first use |
| MSVC build tools | Visual Studio 2022 with "Desktop development with C++" | linker and Windows SDK |
| Tailscale | 1.104 tested | only needed to run against a real tailnet |
| WiX Toolset | v4 or later | only needed to build the MSI |

Install Rust from <https://rustup.rs> (per-user, no administrator rights).

## Build and check

Run from the repository root after every change:

```powershell
cargo fmt --all
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Stage build (checks, release binaries, `dist\TSRemote-<version>-x64`):

```powershell
installer\scripts\build.ps1 -Zip
```

Release binaries are written to `target\x86_64-pc-windows-msvc\release`.

## Running without installing

`tsremote service console` runs the daemon as an ordinary process of the
current user. It needs no administrator rights, stores its data under
`%LOCALAPPDATA%\TSRemote` and stops with Ctrl+C or `tsremote shutdown`.

```powershell
target\debug\tsremote.exe service console
target\debug\tsremote.exe status
target\debug\tsremote.exe
```

### Two instances on one machine (loopback mode)

For developing the session logic without a second computer:

```powershell
# terminal 1
target\debug\tsremote.exe --instance a service console --port 50101 --loopback
# terminal 2
target\debug\tsremote.exe --instance b service console --port 50102 --loopback
# terminal 3
target\debug\tsremote.exe --instance a pair
target\debug\tsremote.exe --instance b connect 127.0.0.1:50101 --pair <code> -m "hello"
target\debug\tsremote.exe --instance a sessions
```

`--instance` gives each daemon its own data directory and pipe names;
`TSREMOTE_INSTANCE` selects the instance for all tools. `--loopback` listens
on 127.0.0.1 only and skips the Tailscale node check. **Loopback mode is a
development aid, not a network test.**

## Repository layout

```text
apps/        tsremote (the executable) and the gui, service and agent libraries it hosts
crates/      libraries (see docs/architecture.md)
configs/     default.toml - must equal the built-in defaults (a test checks it)
installer/   scripts/ (PowerShell) and wix/ (MSI definition)
tests/       workspace-level tests: integration/, protocol/, network/
docs/        documentation and docs/test-results/ (evidence)
```

## Conventions

* `unsafe` only in `tsremote-platform`, each block with a `SAFETY:` comment.
* Tailscale output is parsed only in `tsremote-tailscale`.
* Never log private keys, pairing secrets or pairing codes.
* Everything read from the network is length-checked before allocation.
* A change to the wire format must fail `tests/protocol` and needs a protocol
  version decision - do not just update the expected bytes.
* The in-memory Tailscale provider (`tsremote_tailscale::testing`) is for
  tests only; product code always uses the CLI provider.
* Verify crate APIs against the sources in `~/.cargo/registry` or docs.rs
  before using them; do not guess signatures.

## Logs and diagnostics

* Service: `<data dir>\logs\service.<date>.log`; agent: `agent.<date>.log`.
* `TSREMOTE_LOG=debug` (tracing filter syntax) overrides the log level.
* `tsremote diagnostics [--target <device>] [--redact]` checks every layer.
* `tsremote watch` prints service events live.

## Configuration

`config.toml` in the data directory; every key is optional. See
`configs/default.toml` for all keys and their defaults. Unknown keys are
rejected at start-up.

## Git workflow

* `main`: stable, tagged stage releases only. `develop`: daily work.
  `feature/*`, `fix/*` for larger changes.
* Commit messages: `feat:`, `fix:`, `refactor:`, `test:`, `docs:`, `build:`,
  `chore:`.
* Before committing: format, check, test, update `docs/PROJECT_STATUS.md`,
  and make sure no key material, logs or local configuration is staged.
* Never force-push, never tag an unaccepted stage as stable.
