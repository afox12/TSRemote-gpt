# TS Remote - rules for coding agents

Windows 10/11 x64 remote control in Rust: Tailscale for networking, QUIC
(Quinn + rustls) for transport. One program, `tsremote.exe`, that is window,
service, desktop agent and command line tool.

**Before doing anything, read [docs/PROJECT_STATUS.md](docs/PROJECT_STATUS.md).**
It is the single record of progress, open problems, test evidence and next
tasks. Update it before you finish.

## Goal and working mode (set by the owner on 2026-11-28)

* **Goal:** a practical remote control product with the feature set of
  "UU Remote": remote screen, keyboard and mouse, audio, clipboard, file
  transfer, multiple monitors. Devices are chosen from the **Tailscale
  tailnet**, not from a vendor account.
* **One entry point:** a single `tsremote.exe`. Do not add executables.
* **Keep moving.** Build towards the finished product without waiting for
  two-machine acceptance of earlier parts. The original stage gates
  (V0.1 must be accepted before V0.2 starts) no longer apply. Do not stop to
  ask about technical choices; decide and go on.
* The original brief may be changed where it does not fit. Record such
  changes under "Decisions" in `docs/PROJECT_STATUS.md`.

## What does not change

1. **No invented results.** A test that could not be run is `PENDING` or
   `BLOCKED`, never `PASS`. Loopback is not a two-machine test, a simulated
   outage or DERP path is not a real one, a LAN connection is not NAT
   traversal. Never delete or weaken a failing test to get a green run.
2. **Real implementations only.** No placeholder code presented as a
   feature; documentation describes what the code does today.
3. **Security is never traded for convenience**: no disabled TLS
   verification, no wildcard listener, no plaintext secrets, no bypass of
   authorization, secrets never in logs. **Owner's change, 2026-11-29:**
   normal tailnet connections do not require pairing. Verify current peer
   membership with fresh Tailscale status and whois, and enforce persistent
   per-node allow/deny decisions. New nodes default to allowed; removed/denied
   nodes must stay denied through rediscovery and restart. Legacy denied grants
   remain denied on migration. **Owner's change, 2026-11-29 (later):** do not
   pin the peer's application key and never refuse a device whose key changed
   (reinstall, other data directory, other data source) - connect directly,
   re-record the key for that verified node, and keep the node's allow/deny
   decision and permissions. Mutual TLS and Tailscale node verification stay
   mandatory.
4. **Protect the owner's system.** Ask before anything that needs
   administrator rights or changes the system: installing a service,
   firewall rules, drivers, Tailscale configuration. Never disable the
   firewall or Defender, never open public ports. (The product itself may
   offer these actions to its user behind a UAC prompt.)
5. **GPL reference project** (`uu-remote-linux`): ideas only. No code reuse
   without the review described in `docs/THIRD_PARTY_LICENSES.md`.
6. **Verify APIs** in `~/.cargo/registry/src` or docs.rs before using them.

## Technology

Fixed: Rust, Tokio, Quinn, rustls, serde, egui/eframe, windows-rs, Tailscale,
named pipes, TOML, tracing. For the remote desktop: DXGI Desktop Duplication
(capture), Media Foundation H.264 (encode/decode, hardware when available),
SendInput (input), WASAPI loopback (audio). Deviations are allowed when a
choice proves unworkable - record why.

## After every change

```powershell
cargo fmt --all
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Package: `installer\scripts\build.ps1 -Zip` (runs the checks first).

## Code rules

* `unsafe` only in `crates/tsremote-platform` and the media crates that wrap
  Windows APIs (`capture`, `codec`, `input`, `audio`), each block with a
  `SAFETY:` comment.
* Only `crates/tsremote-tailscale` parses Tailscale output; the connection
  path comes from Tailscale's own fields, never from address types.
* Network input is length-checked before allocation and validated after
  decoding. Wire-format changes must be deliberate (`tests/protocol`).
* `tsremote_tailscale::testing` is for tests only.
* `apps/tsremote` is the only binary; `apps/tsremote-gui`, `-service` and
  `-agent` are libraries it hosts. Keep `main.rs` a thin dispatcher.
* Do not edit files through shell heredocs that contain quotes or
  backslashes; use the editor tools.

## Git and GitHub

* Branches: `main`, `develop` (daily work), `feature/*`, `fix/*`.
* Commits: `feat|fix|refactor|test|docs|build|chore: ...`, one task each;
  push after each working milestone.
* Before committing: review the diff, check for secrets, run the checks,
  update `docs/PROJECT_STATUS.md`.
* Never `git push --force`, `git reset --hard` or `git clean -fd`.
* Remote: private repository `afox12/TSRemote`. Ask before making anything
  public or publishing a release.
* GitHub Actions has no budget at the moment: add `[skip ci]` to commit
  messages and run the checks locally.
* Version tags only for builds whose claimed features were verified.

## Entry points

| Topic | File |
|---|---|
| Architecture | `docs/architecture.md` |
| Protocol | `docs/protocol.md` |
| Security model | `docs/security.md` |
| Build, run, loopback development | `docs/development.md` |
| Test levels and two-machine procedure | `docs/testing.md` |
