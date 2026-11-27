# TS Remote

Peer-to-peer remote control for Windows 10/11 over [Tailscale](https://tailscale.com)
and QUIC, written in Rust.

> **Status: V0.1 (network foundation), not yet accepted.**
> V0.1 connects, authenticates and keeps sessions alive between devices. It
> does **not** show or control a remote screen yet - that is V0.2. The
> two-machine acceptance tests of V0.1 are still pending; see
> [docs/PROJECT_STATUS.md](docs/PROJECT_STATUS.md).

## What it is

* One program for both roles: every device can accept and open connections.
* Tailscale does the networking: device discovery, WireGuard encryption, NAT
  traversal, direct connections with automatic fallback to DERP or a peer
  relay. No own server, no port forwarding.
* TS Remote adds QUIC transport and its own device identity on top: devices
  have to be paired with a one-time code before they can connect.
* A Windows service keeps the device reachable; a desktop agent in the user
  session will handle screen and input.

## What works in V0.1

* Device list of the tailnet with online state and the path Tailscale uses
  (direct, DERP, peer relay).
* QUIC listener on the Tailscale address only (UDP 49321).
* Mutual TLS 1.3 with pinned device keys; pairing with a one-time code;
  allow, deny and revoke paired devices.
* Sessions with heartbeat, round-trip time, loss probes, text messages in
  both directions, automatic reconnect and resume.
* Windows service, desktop agent, graphical window, command line tool,
  diagnostics.

Not in V0.1: screen sharing, keyboard and mouse control, audio, clipboard,
file transfer.

## Requirements

* Windows 10 or 11, 64-bit.
* Tailscale installed, logged in and running on every device, all in the same
  tailnet.

## Install

From an **elevated** PowerShell in the release folder (or in the repository
after building):

```powershell
.\install.ps1 -AddFirewallRule
```

This copies the programs to `%ProgramFiles%\TS Remote`, registers and starts
the service `TSRemoteService`, and - with `-AddFirewallRule` - allows inbound
UDP for the service from Tailscale addresses only. Nothing else is changed.

Remove with `.\uninstall.ps1` (pairings are kept; add `-RemoveData` to delete
them).

### Try it without installing

```powershell
tsremote-service.exe console     # runs for the current user until Ctrl+C
tsremote.exe status
tsremote-gui.exe
```

## Use

Pair two devices once. On the device that should accept connections:

```powershell
tsremote pair
```

It prints an 8-digit code, valid for 5 minutes. On the other device:

```powershell
tsremote devices
tsremote connect <device> --pair <code>
```

From then on `tsremote connect <device>` is enough. Pairing is one-way: to
connect in the other direction, pair again the other way round.

| Command | Purpose |
|---|---|
| `tsremote status` | service, Tailscale, listener and agent state |
| `tsremote devices` | devices of the tailnet |
| `tsremote connect <device> [--pair <code>] [-m <text>] [--watch]` | open a session |
| `tsremote sessions` / `disconnect <id>` / `send <id> <text>` | manage sessions |
| `tsremote ping <device>` | round-trip time over the TS Remote connection |
| `tsremote pair [--cancel]` | let another device pair with this one |
| `tsremote trusted` / `revoke` / `allow` / `deny <device>` | manage paired devices |
| `tsremote watch` | live events |
| `tsremote service install\|uninstall\|start\|stop\|status` | Windows service (elevated) |
| `tsremote diagnostics [--target <device>] [--redact]` | check every layer |

The window (`tsremote-gui.exe`) offers the same functions.

## Troubleshooting

Start with `tsremote diagnostics`; it names the failing layer.

| Symptom | Likely cause |
|---|---|
| "the TS Remote service is not running" | `tsremote service start` (elevated), or run `tsremote-service console` |
| Listener "NOT listening" | Tailscale is stopped or logged out; the listener returns by itself when Tailscale runs |
| "no answer from ...:49321" | TS Remote is not running on the other device, or its firewall blocks inbound UDP (`install.ps1 -AddFirewallRule`) |
| "not paired" | pair first; after re-installing with `-RemoveData` pair again |
| "tailscale_identity" | the device connects from a different Tailscale node than it was paired on; pair again |
| Device shown offline | check `tailscale status` on that device |
| `tailscale ping` shows DERP | Tailscale found no direct path; TS Remote still works, with higher latency |

Logs: `%ProgramData%\TSRemote\logs` (service) or `%LOCALAPPDATA%\TSRemote\logs`
(console mode).

## Build

```powershell
installer\scripts\build.ps1 -Zip
```

See [docs/development.md](docs/development.md).

## Documentation

* [Project status](docs/PROJECT_STATUS.md) - what is done, tested and open
* [Architecture](docs/architecture.md) · [Protocol](docs/protocol.md) ·
  [Security](docs/security.md)
* [Development](docs/development.md) · [Testing](docs/testing.md) ·
  [Roadmap](docs/roadmap.md)
* [Third-party licenses](docs/THIRD_PARTY_LICENSES.md)

## License

Private project; see [LICENSE](LICENSE). The binaries are unsigned.
