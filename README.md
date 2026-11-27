# TS Remote

Peer-to-peer remote control for Windows 10/11 over [Tailscale](https://tailscale.com)
and QUIC, written in Rust. One program, `tsremote.exe`.

> **Status: work in progress.** Pairing, sessions, and viewing and
> controlling the remote screen (keyboard, mouse, sound, clipboard text) and
> sending files work - **verified on
> one computer only**, between two instances on the loopback interface.
> Nothing has been tested between two real computers so far. See
> [docs/PROJECT_STATUS.md](docs/PROJECT_STATUS.md) for exactly what is done
> and what is verified.

## What it is

* Open `tsremote.exe` and pick a device of your **tailnet** - devices are
  found through Tailscale, not through an account at a vendor.
* Tailscale does the networking: device discovery, WireGuard encryption, NAT
  traversal, direct connections with automatic fallback to DERP or a peer
  relay. No own server, no port forwarding.
* TS Remote adds QUIC transport and its own device identity on top: devices
  have to be paired with a one-time code before they can connect.
* The same program is window, background service, desktop agent and command
  line tool.

## What works today

* Device list of the tailnet with online state and the path Tailscale uses
  (direct, DERP, peer relay).
* QUIC listener on the Tailscale address only (UDP 49321).
* Mutual TLS 1.3 with pinned device keys; pairing with a one-time code;
  allow, deny and revoke paired devices.
* Sessions with heartbeat, round-trip time, loss probes, text messages in
  both directions, automatic reconnect and resume.
* **Remote control**: the screen of a paired device in the window (H.264,
  scaled to fit, full screen), mouse, wheel and keyboard including text
  of other scripts, a menu for key combinations Windows keeps to itself
  (Alt+Tab, Windows key, ...), picture quality presets, watch-only mode.
  Text you copy on one side can be pasted on the other. The sound of the
  remote device is played here ("Sound" box). A device with several
  displays offers them for selection, and the mouse pointer takes the
  shape it has on the remote device.
* **Sending files** to the device you control: "Send files...", drag and
  drop on the window, or `tsremote send-file <session> <files>`. They are
  saved in `Downloads\TS Remote` on the other device.
  `tsremote view <device>` opens the window directly on a device.
* Runs for the current user without installation, or as a Windows service.

## Planned (not implemented)

The microphone, fetching files from the remote device, pictures and files
on the clipboard, hardware video encoders. Known limits of the
remote screen today: UAC prompts, the lock screen and windows of elevated
programs can be neither seen nor controlled (see `docs/PROJECT_STATUS.md`,
ISSUE-015 to ISSUE-019).

## Requirements

* Windows 10 or 11, 64-bit.
* Tailscale installed, logged in and running on every device, all in the same
  tailnet.

## Start

Double-click `tsremote.exe`.

* **Start TS Remote** runs it in the background for the current user. No
  administrator rights are needed; it stops at logoff.
* **Install as Windows service...** keeps the computer reachable after a
  restart and while nobody is logged on. Windows asks for administrator
  rights. The program is copied to `%ProgramFiles%\TS Remote`; with the
  checkbox set, one firewall rule allows inbound UDP for TS Remote from
  Tailscale addresses only. Nothing else on the system is changed.

## Pair and connect

Pairing is needed once per direction. On the device that should accept
connections choose **Allow pairing**; it shows an 8-digit code valid for
5 minutes. On the other device choose the device in the list, **Pair...**,
and type the code. From then on **Connect** is enough.

## Command line

Everything the window does is also available as `tsremote <command>`:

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
| `tsremote service console` | run for the current user (what "Start TS Remote" does) |
| `tsremote service install [--firewall]` / `uninstall` / `start` / `stop` / `status` | Windows service (elevated prompt) |
| `tsremote diagnostics [--target <device>] [--redact]` | check every layer |

`tsremote.exe` is a window program, so an interactive PowerShell or cmd
prompt does not wait for it: the prompt comes back before the output is
finished. Pipe the output (`tsremote status | Out-String`) or use
`Start-Process -Wait` in scripts.

## Troubleshooting

Start with `tsremote diagnostics | Out-String`; it names the failing layer.

| Symptom | Likely cause |
|---|---|
| "TS Remote is not running on this computer" | choose **Start TS Remote** in the window |
| Listener "NOT listening" | Tailscale is stopped or logged out; the listener returns by itself when Tailscale runs |
| "no answer from ...:49321" | TS Remote is not running on the other device, or its firewall blocks inbound UDP (install with the firewall checkbox) |
| "not paired" | pair first |
| "tailscale_identity" | the device connects from a different Tailscale node than it was paired on; pair again |
| Device shown offline | check `tailscale status` on that device |
| Tailscale path shows DERP | Tailscale found no direct path; TS Remote still works, with higher latency |

Logs: `%ProgramData%\TSRemote\logs` (service) or `%LOCALAPPDATA%\TSRemote\logs`
(current user).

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

Private project; see [LICENSE](LICENSE). The program is unsigned.
