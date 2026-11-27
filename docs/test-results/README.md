# Test results

Evidence for the test claims in [PROJECT_STATUS.md](../PROJECT_STATUS.md).
One folder per test run, named `<date>-<version>-<kind>`.

## What must be in a record

* date and time, TS Remote version or commit, Windows and Tailscale versions;
* the test machines (as "machine A", "machine B") and the network topology;
* whether it was really two machines, and the path Tailscale reported
  (direct / DERP / peer relay) for each measurement;
* the exact commands and their output;
* the result per scenario: PASS, FAILED, PENDING or BLOCKED, with the reason.

## What must not be in a record

Private keys, pairing codes or secrets, anything from `secure\`, account
names, e-mail addresses, real device names, public IP addresses and Tailscale
addresses. Use `tsremote diagnostics --redact` and replace names by hand.
Unredacted captures belong in `docs/test-results/raw/`, which Git ignores.

## Runs

| Folder | Kind | Summary |
|---|---|---|
| `2026-11-28-v0.1-single-machine/` | automated tests and manual checks on **one** machine | 277 automated tests passed; 5 tests against the machine's real Tailscale passed; release binaries exercised in console mode. **Not a two-machine test.** |

### 2026-11-28-v0.1-single-machine

Machine: Windows 10 Pro 10.0.19045 x64, 20 logical CPUs, Tailscale 1.104.7,
Rust 1.100.0. Run as a normal (not elevated) user.

| File | Content |
|---|---|
| `cargo-test-workspace.txt` | every test of `cargo test --workspace` with its result |
| `static-checks.txt` | `cargo clippy -D warnings` and `cargo fmt --check` |
| `real-tailscale-one-machine.txt` | the `#[ignore]`d tests against the real Tailscale of the machine: device discovery, whois, ping, listener reachable on the Tailscale address and not on 127.0.0.1 |
| `release-console-real-tailscale.txt` | release build in console mode with real Tailscale: diagnostics report and device list |
| `local-package.txt` | the locally built release package: checks run, binary hashes and sizes, verification of the extracted archive |
| `loopback-two-instances-release.txt` | two service instances on one machine in loopback mode: refusal of an unpaired device, wrong code, pairing, messages both ways, RTT, ping, one-way permission, restart and reconnect, revoke, single instance |

Limits of this run: one machine; connections between the two instances used
127.0.0.1, not Tailscale; no traffic passed between two devices; the service
ran in console mode, never as an installed Windows service; no DERP or peer
relay path was involved.
