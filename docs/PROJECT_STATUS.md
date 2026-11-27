# TS Remote - project status

This file is the single record of progress. Read it before starting work and
update it before finishing. Status words: `NOT_STARTED`, `IN_PROGRESS`,
`BLOCKED`, `PENDING_TEST`, `PASS`, `FAILED`.

`PASS` means: implemented, and verified by the tests named in the "Tests"
column. It never means more than those tests cover.

## 1. Project

| Item | Value |
|---|---|
| Project | TS Remote |
| Version | 0.1.0 (not released) |
| Goal | practical remote control with the feature set of "UU Remote"; devices come from the Tailscale tailnet |
| Working mode | straight towards the finished product; no stage gates (owner's decision, 2026-11-28). Honest test status stays mandatory |
| Deliverable | **one program, `tsremote.exe`** (window, service, desktop agent, command line) |
| Current work | foundation and single program done; **remote screen not started** |
| Branch | `develop` (work), `main` |
| Rust | 1.100.0, target `x86_64-pc-windows-msvc` |
| Platform | Windows 10/11 x64 |
| Last update | 2026-11-28 |

## 2. Progress

| Module | Status | Done | Tests |
|---|---|---:|---|
| Workspace | PASS | 100% | `cargo clippy/fmt` clean; release build of the single `tsremote.exe` (17 MB) |
| Core | PASS | 100% | 24 unit tests |
| Protocol | PASS | 100% (V0.1 scope) | 49 unit tests + 4 golden-vector tests |
| Tailscale | PASS (one machine) | 100% | 38 unit tests + 3 tests against the real Tailscale of the dev machine. Path detection for a real direct/DERP/relay peer under traffic: PENDING_TEST |
| Network (QUIC) | PASS (loopback, own Tailscale address) | 100% | 3 unit + 15 integration tests; 1 test on the real Tailscale interface. Between two devices: PENDING_TEST |
| Security | PASS | 100% | 45 unit tests (TLS, pairing, auth, DPAPI, trust store) |
| Session | PASS (loopback) | 100% | 10 unit + 24 integration tests incl. simulated outages. Real network loss between two devices: PENDING_TEST |
| Platform | PASS (non-elevated paths) | 100% | 37 unit tests. Service install/start/stop and CreateProcessAsUser: PENDING_TEST |
| IPC | PASS | 100% | 12 unit tests + daemon integration tests |
| Single program | PASS (console mode) | 100% | 3 tests start the real `tsremote.exe` as service, agent and command line tool in separate processes; window start verified by hand |
| Service | PENDING_TEST | 100% | console mode: daemon integration tests + real-process tests. **As an installed Windows service: never run** |
| Agent | PENDING_TEST | 100% (foundation scope) | console mode: started by the service from the same file, attaches, reports desktop, exits with the service (automated). **Started from session 0: never run** |
| GUI | PENDING_TEST | 100% (foundation scope) | back end tested against a real daemon; window opens and connects. Start / install / uninstall buttons: start verified by hand, **install and uninstall (UAC) never run**. **Appearance not reviewed by a person** |
| CLI | PASS (console mode) | 100% | 7 unit tests + real-process tests of commands and exit codes; elevated `service` commands never run |
| Installer | PENDING_TEST | `service install` (copy, register, optional firewall rule), scripts, MSI definition | refuses cleanly without elevation (automated). **Never run elevated; firewall rule never applied; MSI never built** |
| Capture / Codec / Input / Audio / Transfer | NOT_STARTED | 0% | empty placeholder crates (V0.2 / V1.0) |
| GitHub | PASS | 100% | private repository created, both branches pushed, history scanned for secrets |
| CI (GitHub Actions) | BLOCKED | workflows written | no run has started (account budget); see ISSUE-011 |

Automated tests: **285 passed, 0 failed**, plus 5 tests that need the real
Tailscale of the machine (`#[ignore]` by default) - all 5 passed when last run
(before the merge into one program; the code they cover did not change).

## 3. Completed work

### Functions

* TSRP 1.0: 32-byte header, postcard bodies, extension block, per-type size
  limits checked before allocation, reserved numbers for later features,
  probe datagrams.
* Tailscale: `TailscaleProvider` trait; CLI back end using only
  `status --json`, `whois --json`, `ping`; tolerant parser; path
  (direct / DERP / peer relay / unknown) derived with the rules of the
  official CLI; distinct errors for not installed / not running / timeout.
* Security: Ed25519 device identity, `DeviceId = SHA-256(SPKI)`; mutual
  TLS 1.3 with key pinning; SPAKE2 pairing bound to identities and TLS
  channel binding; HMAC authentication; DPAPI-protected key and trust store.
* QUIC: listener bound to one explicit address (wildcard refused), connector
  with optional pin, framed control stream, datagrams, close codes.
* Sessions: handshake, Tailscale node verification (fail closed),
  authorization on every create/resume, heartbeat RTT, datagram loss probes,
  heartbeat timeout, reconnect with jittered back-off, single-use resume
  token, resume window, limits, isolation, shutdown.
* Service daemon: SCM entry point and console mode, listener supervision
  following Tailscale state and address, control pipe with read/modify
  policy, agent pipe, agent supervision, path monitor, single-instance lock,
  ownership check of the machine data directory.
* Agent: verifies the pipe server, hello, desktop report, state sync.
* CLI: status, devices, sessions, trusted, ping, connect, disconnect, send,
  pair, revoke, allow, deny, watch, service *, diagnostics, shutdown.
* GUI: devices, sessions, paired devices, log; pairing, connect, ping,
  messages, allow/deny, revoke.
* Scripts: build, install, uninstall, start-service, stop-service; WiX
  package definition; three GitHub Actions workflows.

### Files

Everything in the repository was created in this stage (2026-11-27/28):
`apps/` (4 executables), `crates/` (13 libraries, 5 of them placeholders),
`tests/`, `configs/default.toml`, `installer/`, `.github/workflows/`,
`docs/`, `README.md`, `CLAUDE.md`, `LICENSE`. About 23 600 lines of Rust.
See `git log` for the per-module commits.

### Decisions

| Decision | Reason |
|---|---|
| Extra crate `tsremote-ipc` | shared pipe protocol for service, agent, GUI and CLI |
| Body encoding: postcard | compact, serde-based, bounded decoding |
| Device keys Ed25519, self-signed certificate + pinning | no certificate authority needed; identity = public key |
| Pairing with SPAKE2 + TLS channel binding | a short code must not be guessable offline or relayable |
| Pairing is one-way | the device showing the code grants access; least privilege |
| rustls with `ring` (not aws-lc) | no NASM/CMake needed to build on Windows |
| rustls 0.23 / spake2 0.4 (not the newer pre-releases) | newest versions were alpha / dev releases |
| Messages added to the brief: `PairConfirm`, `PairComplete`, `SessionAccept`, `Text` | key confirmation in both directions; a payload to verify two-way communication |
| Tailscale via CLI, not LocalAPI | officially supported, stable enough, behind a trait so it can be replaced |
| Console mode and `--loopback` | development and automated tests without installation or a second machine |
| Listener and connector refuse wildcard addresses | the service must never listen on public interfaces |
| No firewall rule by default | system changes need the user's approval; optional `-AddFirewallRule` |
| LICENSE: all rights reserved (private) | conservative default until the user chooses a license |
| No code from `uu-remote-linux` | GPL; there is no video code yet. See `THIRD_PARTY_LICENSES.md` |
| **Changes to the original brief (owner, 2026-11-28)** | |
| One program instead of four executables | the owner wants a single entry point; four files were awkward to test and distribute. `tsremote-gui`, `-service`, `-agent` became libraries hosted by `apps/tsremote` |
| GUI subsystem for `tsremote.exe` | a double-click must not flash a console. Cost: an interactive shell does not wait for the program; scripts must capture output or wait explicitly |
| Stage gates dropped | the owner wants the finished product, not a stop after each stage. Unverified parts stay marked PENDING |
| `service install` copies the program to `%ProgramFiles%\TS Remote` and can add a firewall rule (`--firewall`, Tailscale ranges only) | one-click installation from the window; both happen only after the user confirms the UAC prompt |
| "Start TS Remote" in the window runs the service for the current user | usable without administrator rights |

### Changes made to the development machine

* Rust 1.100.0 installed for the current user with the official `rustup`
  installer (SHA-256 verified). Nothing else was installed or changed: no
  service, no firewall rule, no Tailscale setting, no administrator action.

## 4. Open problems

| ID | Module | Problem | Tried | Conclusion | Next step |
|---|---|---|---|---|---|
| ISSUE-001 | Verification | nothing has ever run between two computers | everything possible on one machine | **unverified on real devices** | user provides a second Windows PC with Tailscale; run `docs/testing.md` scenarios A-E |
| ISSUE-002 | Service | never installed or run as a Windows service | `tsremote service install` and `install.ps1` verified to refuse without elevation; SCM query works | needs administrator approval | with the user's approval run `install.ps1` elevated, then the "Service and agent" table of `docs/testing.md` |
| ISSUE-003 | Agent | `WTSQueryUserToken` + `CreateProcessAsUser` path never executed | unit test confirms the token call is refused for a non-SYSTEM process; console mode uses a child process instead | can only run under LocalSystem | part of ISSUE-002; also test logoff/logon and killing the agent |
| ISSUE-004 | Installer | MSI never built; `Package.wxs` unverified | `build-msi.ps1` reports the missing tool cleanly | WiX and the .NET SDK are not installed | ask before installing WiX (`dotnet tool install --global wix`); build, install, upgrade, uninstall |
| ISSUE-005 | GUI | not looked at by a person | window opens, connects, title correct, stays alive | layout problems cannot be found automatically | owner opens `tsremote.exe` and reports; fix findings |
| ISSUE-006 | Network | Windows Firewall may block inbound UDP 49321 on the Tailscale interface | not tested (needs two machines) | unknown | during ISSUE-001 test with and without `-AddFirewallRule`; document the result |
| ISSUE-007 | Environment | at the start of work Tailscale on the dev machine reported `NoState` ("unable to connect to the coordination server") for some minutes, then recovered by itself. The machine runs a local HTTP proxy and Cloudflare WARP | observed only; nothing changed | may affect direct paths and makes "Tailscale not ready" a realistic state | watch during ISSUE-001; the listener supervisor handles the state (tested with a simulated provider) |
| ISSUE-008 | Licenses | full license texts of the 239 dependencies are not shipped | overview generated | required before distributing binaries to others | generate with `cargo-about` before a public release |
| ISSUE-009 | Security | no independent review; `spake2` crate is unaudited | documented in `security.md` | acceptable for personal use, stated openly | review before any wider distribution |
| ISSUE-010 | Packaging | executables are unsigned, have no icon and no version resource; `assets/icons` is empty | - | cosmetic for V0.1 | add icon and version resource (V1.0 "complete installer") |
| ISSUE-011 | CI | GitHub Actions cannot start jobs: the account has no Actions budget this month (billing message on both runs) | workflows pushed; both runs ended with 0 steps | not a code problem; the three workflow files are **unverified** until a run actually starts | when the budget is back: push without `[skip ci]` or `gh workflow run ci.yml --ref develop`, fix what the first real run shows |
| ISSUE-012 | Installer | `tsremote service install` (copy to Program Files, firewall rule via `netsh`) and the window's install / uninstall buttons were never executed | code paths up to the elevation check are tested | needs administrator approval | part of ISSUE-002 |
| ISSUE-013 | CLI | `tsremote.exe` is a GUI-subsystem program: an interactive PowerShell / cmd prompt returns before its output is complete | documented in README; output works when captured or with `Start-Process -Wait` | inherent to one file for window and command line | none planned; revisit only if it proves annoying |
| ISSUE-014 | Product | **the remote screen, input, audio, clipboard and file transfer do not exist yet** | - | the main work ahead | roadmap items 3-12 |

No test is failing.

## 5. Test evidence

Recorded in `docs/test-results/2026-11-28-v0.1-single-machine/`.

| What | Command | Result |
|---|---|---|
| Unit and integration tests | `cargo test --workspace` | 285 passed, 0 failed, 5 ignored (after the merge into one program) |
| Lint / format | `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all --check` | clean |
| Real Tailscale (this machine) | `cargo test -p tsremote-tailscale --test real_cli -- --ignored` | 3 passed: discovery of the real tailnet (7 peers), whois, ping |
| Real Tailscale interface | `cargo test -p tsremote-tests --test network -- --ignored` | 2 passed: QUIC handshake on the Tailscale address; no answer on 127.0.0.1 |
| Release build | `cargo build --workspace --release --target x86_64-pc-windows-msvc` | one executable, `tsremote.exe`, 17 MB |
| Single program, by hand | copy of `tsremote.exe` alone in an empty folder | no arguments: window opens; `service console`: service + agent (same file, 3 processes); `status`, `shutdown` work; no process left |
| Release, console mode, real Tailscale | `tsremote diagnostics`, `devices`, `connect` | listener on the Tailscale address, agent connected, 8 devices listed; connect to an unpaired peer refused with instructions; connect to a peer without TS Remote times out after 10 s |
| Local package | `installer\scripts\build.ps1 -Zip` | all checks passed, then `dist\TSRemote-0.1.0-x64.zip`; extracted copy verified (`sha256sum -c`, console-mode start). See `local-package.txt` |
| Two instances, loopback | see `loopback-two-instances-release.txt` | pairing, wrong code, messages both ways, RTT, ping, one-way permission, restart + reconnect, revoke, single instance |

| Question | Answer |
|---|---|
| Test device | one PC: Windows 10 Pro 10.0.19045 x64, Tailscale 1.104.7 |
| Network | single machine; loopback and the machine's own Tailscale address |
| Real two machines? | **No** |
| Direct path used between two devices? | **No** (not tested) |
| DERP / peer relay used? | **No** (not tested) |
| Elevated / installed service? | **No** |

### Verification on real devices (foundation)

| Scenario | Status | Note |
|---|---|---|
| A - same LAN, two machines | PENDING | needs a second PC |
| B - different networks | PENDING | needs a second PC |
| C - DERP or peer relay | PENDING | needs a second PC and a relayed path |
| D - network loss and recovery | PENDING | simulated version passes (UDP relay); real one not run |
| E - security (two machines) | PENDING | automated equivalents pass on loopback |
| Service and agent (installed) | PENDING | needs administrator approval |

## 6. Next tasks (in order)

Development (no waiting):

1. Screen capture in the agent with DXGI Desktop Duplication; test: capture
   real frames of this machine's desktop.
2. H.264 encode and decode with Media Foundation; test: round trip of real
   captured frames.
3. Video channel: protocol messages, QUIC datagram fragmentation, key-frame
   request, late-frame drop; agent <-> service frame path.
4. Remote screen in the window; verify on one machine by viewing this
   desktop through two loopback instances.
5. Keyboard and mouse (SendInput) with per-device permission.
6. Clipboard, file transfer, audio, multiple monitors.

Verification, as soon as the owner can provide it (does not block the above):

* a look at the window (ISSUE-005);
* approval to install the service on this PC from the window or with
  `tsremote service install --firewall` (ISSUE-002, -003, -012);
* a second Windows PC in the tailnet for the two-machine scenarios of
  `docs/testing.md` (ISSUE-001, -006);
* GitHub Actions budget (ISSUE-011); WiX for the MSI (ISSUE-004).

## 7. Report format

Each work session ends with: 1. what was completed, 2. new files,
3. changed files, 4. build result, 5. test result, 6. open problems,
7. effect on stage acceptance, 8. next concrete tasks, 9. update of this file.

## 8. Git and GitHub

| Item | Value |
|---|---|
| Remote | <https://github.com/afox12/TSRemote> (private), created 2026-11-28 |
| Branches | `main` (default; skeleton, core, protocol, Tailscale) and `develop` (all V0.1 work), both pushed |
| Latest commit | head of `develop`; see `git log -1` |
| Sync | `develop` and `main` are in sync with `origin` after each work session |
| Tags | none (V0.1 not accepted) |
| Release | none. Local package: `dist\TSRemote-0.1.0-x64.zip` containing the single `tsremote.exe` (built by `installer\scripts\build.ps1 -Zip`, not committed) |
| Last CI run | **BLOCKED** - runs 46045090087 (CI) and 46045090067 (Windows build) on `develop` did not start: "recent account payments have failed or your spending limit needs to be increased". No job step ran, so they say nothing about the code |

Until GitHub Actions is usable again, the checks of `ci.yml` are run locally
by `installer\scripts\build.ps1` (format, clippy, tests, release build).
Commits pushed in the meantime carry `[skip ci]` to avoid runs that cannot
start.
