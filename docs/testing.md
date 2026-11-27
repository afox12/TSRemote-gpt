# Testing

## Levels - and what each one proves

| Level | Where | Proves | Does **not** prove |
|---|---|---|---|
| Unit tests | `crates/*/src`, `apps/*/src` | logic of one module | anything about the network |
| Loopback integration | `crates/tsremote-network/tests`, `crates/tsremote-session/tests`, `tests/integration` | real QUIC, TLS, pairing, sessions, IPC inside one machine | Tailscale, NAT traversal, a second device |
| Simulated tailnet | `tests/integration` (in-memory Tailscale provider) | name resolution, node binding, listener supervision, path events | that real Tailscale behaves the same |
| Real Tailscale, one machine | `#[ignore]` tests in `crates/tsremote-tailscale/tests`, `tests/network` | device discovery, whois, binding to the Tailscale address only | traffic between two devices, DERP, direct paths |
| **Two real machines** | manual, below | **stage acceptance** | - |
| CI (GitHub Actions) | `.github/workflows/ci.yml` | format, lint, build, automated tests on a hosted runner | anything needing Tailscale or two machines |

Simulated outages use a UDP relay that drops packets. Simulated DERP/direct
transitions change what the in-memory provider reports. Neither is a real
network test and neither may be reported as one.

## Running the automated tests

```powershell
cargo test --workspace
# tests that need the Tailscale of this machine to be running:
cargo test -p tsremote-tailscale --test real_cli -- --ignored --nocapture
cargo test -p tsremote-tests --test network -- --ignored --nocapture
```

## What is covered automatically

* Protocol: round trip of every message, golden bytes, truncation at every
  length, oversize, unknown and reserved types, bad versions, random
  corruption.
* TLS: mutual authentication, wrong server key, missing client certificate,
  certificate without the matching private key, non-Ed25519 keys.
* QUIC: both directions on streams and datagrams, close codes, timeouts,
  wildcard bind refused, oversized or garbage frames, concurrent clients.
* Pairing and authorization: wrong code, attempt limit and lock-out, expiry,
  single use, binding to identities and TLS session, unpaired device, wrong
  secret, revoked device, missing permission, Tailscale node mismatch.
* Sessions: heartbeat and RTT, outage detection, reconnect, resume, resume
  window expiry, cancel while reconnecting, limits, isolation between devices.
* Windows: DPAPI, ACLs, named pipes (identity, squatting, access denied),
  service queries, refusal without elevation.
* Daemon: complete flows through the control pipe, restart persistence,
  single instance, malformed IPC input, GUI back end against a real daemon.

## Not covered automatically

* Installing, starting and stopping the **real Windows service** (needs
  administrator rights).
* Starting the agent with **CreateProcessAsUser** from session 0, and logon /
  logoff handling.
* The MSI package.
* How the GUI looks.
* Everything in the next section.

## V0.1 acceptance: two real machines

Required: two Windows 10/11 x64 computers, both in the same tailnet, TS
Remote installed on both (`installer\scripts\install.ps1 -AddFirewallRule`
from an elevated PowerShell). Call them **A** (accepting) and **B**
(connecting).

Record for every scenario: date and time, both Windows versions, Tailscale
version, network topology, the commands, their output, and the path reported
by `tailscale ping`. Store the records in `docs/test-results/` (see the
README there for what must not be recorded).

### Preparation (both machines)

```powershell
tsremote status              # service running, listener on the Tailscale address, agent connected
tsremote diagnostics         # "no problems found"
tsremote devices             # the other machine is listed and online
```

### Scenario A - same local network

1. `A> tsremote pair`
2. `B> tsremote connect <A> --pair <code> -m "hello from B"`
3. `A> tsremote sessions` shows the incoming session; `A> tsremote send <id> "hello from A"`
4. `B> tsremote watch` shows the message; `B> tsremote sessions` shows RTT.
5. `B> tsremote ping <A>` and `B> tailscale ping <A>`

Pass: pairing succeeds, messages arrive in both directions, RTT is shown,
Tailscale reports a direct path.

### Scenario B - different networks

Put B on another network (for example a phone hotspot) and repeat steps 2-5
without pairing (`tsremote connect <A>`). Leave `tsremote watch` running and
note any "Tailscale path changed" line.

Pass: connection and messages work; record whether Tailscale reached a
direct path. If it stays on DERP, record that - it is a valid result for
scenario C, not a failure of TS Remote.

### Scenario C - DERP or peer relay

A relayed path must actually be reported by Tailscale (`tailscale ping`
prints `via DERP(...)` or `via peer-relay(...)`). Ways to get one: a network
that blocks UDP, or a symmetric NAT on both sides. Do not change Tailscale
ACLs or settings for this without the owner's approval.

Pass: connection and messages work while Tailscale reports a relayed path.
If no relayed path can be produced, the scenario stays **PENDING** with the
reason recorded.

### Scenario D - network loss and recovery

With an active session and `tsremote watch` running on both machines:

1. Disable the network adapter of B for about 20 seconds, then enable it.
2. Repeat with about 2 minutes (longer than the 60 s resume window).

Pass: both sides report the loss within about 10 seconds; B reconnects by
itself; after step 1 the session is "resumed" with the same id, after step 2
a new session is created without pairing; `tsremote sessions` shows exactly
one session per side; messages work again.

### Scenario E - security

| Test | Expected |
|---|---|
| A third device, never paired: `tsremote connect <A>` | refused, `not paired` |
| `tsremote connect <A> --pair 00000000` six times | `pairing failed`, then the code is invalid |
| `A> tsremote revoke <B>` during a session | session ends on both sides; B cannot reconnect |
| `A> tsremote deny <B>` | B is refused with `permission denied`; `allow` restores access |
| Stop TS Remote on A, run another QUIC server on port 49321 | B refuses: device key mismatch (needs a test tool; record as PENDING if unavailable) |
| Invalid and oversized protocol messages | covered by automated tests; record that reference |

### Service and agent (each machine)

| Test | Expected |
|---|---|
| Reboot | service starts automatically; after logon the agent connects |
| Log off and log on | agent stops and is started again in the new session |
| `tsremote service stop` / `start` | clean stop and start; sessions closed with "shutting down" |
| Kill the `tsremote.exe agent` process | the service starts a new one |
| `installer\scripts\uninstall.ps1` | service and programs removed, data kept |

## Results

See [PROJECT_STATUS.md](PROJECT_STATUS.md) for the current state and
`docs/test-results/` for the recorded evidence.
