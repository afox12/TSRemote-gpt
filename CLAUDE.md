# TS Remote - rules for coding agents

Windows 10/11 x64 remote control in Rust: Tailscale for networking, QUIC
(Quinn + rustls) for transport, Windows service + desktop agent.

**Before doing anything, read [docs/PROJECT_STATUS.md](docs/PROJECT_STATUS.md).**
It is the single record of progress, open problems, test evidence and next
tasks. Update it before you finish, and report in the format of its section
"Report format".

## Non-negotiable rules

1. **Stage gates.** V0.1 → V0.2 → V1.0. Do not start V0.2 features before
   V0.1 has passed the two-machine acceptance tests in `docs/testing.md`.
2. **No invented results.** A test that could not be run is `PENDING` or
   `BLOCKED`, never `PASS`. Loopback is not a two-machine test, a simulated
   outage or DERP path is not a real one, a LAN connection is not NAT
   traversal. Never delete or weaken a failing test to get a green run.
3. **Real implementations only.** No placeholder code presented as a feature,
   and documentation must describe what the code does today.
4. **Fixed technology choices** - do not replace or re-ask: Rust, Tokio,
   Quinn, rustls, serde, egui/eframe, windows-rs, Tailscale, named pipes,
   TOML, tracing, WiX. Planned: DXGI Desktop Duplication, Media Foundation /
   NVENC, SendInput, WASAPI loopback.
5. **Verify APIs** in `~/.cargo/registry/src` or docs.rs before using them.
6. **Security is never traded for convenience**: no disabled TLS
   verification, no wildcard listener, no plaintext secrets, no bypass of
   pairing or authorization, secrets never in logs.
7. **Protect the user's system.** Ask before: installing or changing a
   Windows service, firewall rules, network or security settings, Tailscale
   configuration or ACLs, drivers, anything needing administrator rights.
   Never disable the firewall or Defender, never open public ports.
8. **GPL reference project** (`uu-remote-linux`): architecture ideas only.
   No code reuse without the review described in
   `docs/THIRD_PARTY_LICENSES.md`.

## After every change

```powershell
cargo fmt --all
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Stage build: `installer\scripts\build.ps1`.

## Code rules

* `unsafe` only in `crates/tsremote-platform`, with `SAFETY:` comments.
* Only `crates/tsremote-tailscale` parses Tailscale output; the connection
  path comes from Tailscale's own fields, never from address types.
* Network input is length-checked before allocation and validated after
  decoding. Wire-format changes must be deliberate (`tests/protocol`).
* `tsremote_tailscale::testing` is for tests only.
* Keep modules focused; no business logic in `main.rs`.

## Git and GitHub

* Branches: `main` (accepted stages only), `develop` (daily work),
  `feature/*`, `fix/*`. Tags `v0.1.0`, `v0.2.0`, `v1.0.0` only after stage
  acceptance.
* Commits: `feat|fix|refactor|test|docs|build|chore: ...`, one task each.
* Before committing: review the diff, check for secrets, run the checks,
  update `docs/PROJECT_STATUS.md`. Then push.
* Never `git push --force`, `git reset --hard` or `git clean -fd`; never pull
  or overwrite without inspecting local changes first.
* Remote repository: private, name `TSRemote`. Ask before making anything
  public, deleting branches or repositories, or publishing a release.
* CI green does not mean accepted - see `docs/testing.md`.

## Useful entry points

| Topic | File |
|---|---|
| Architecture | `docs/architecture.md` |
| Protocol | `docs/protocol.md` |
| Security model | `docs/security.md` |
| Build, run, loopback development | `docs/development.md` |
| Test levels and acceptance procedure | `docs/testing.md` |
