# TS Remote

Peer-to-peer remote control for Windows 10/11 over [Tailscale](https://tailscale.com)
and QUIC, written in Rust. One program, `tsremote.exe`.

> **Status: work in progress.** Device authorization, sessions, and viewing and
> controlling the remote screen (keyboard, mouse, sound, clipboard text) and
> sending files work - **verified on
> one computer only**, between two instances on the loopback interface.
> Formal acceptance between two real computers remains pending. See
> [docs/PROJECT_STATUS.md](docs/PROJECT_STATUS.md) for exactly what is done
> and what is verified.

## What it is

* Open `tsremote.exe` and pick a device of your **tailnet** - devices are
  found through Tailscale, not through an account at a vendor.
* Tailscale does the networking: device discovery, WireGuard encryption, NAT
  traversal, direct connections with automatic fallback to DERP or a peer
  relay. No own server, no port forwarding.
* TS Remote adds QUIC transport and its own device identity on top. Current
  Tailscale peers connect directly, with an independent accept-control switch
  for every device. No pairing code is required.
* The same program is window, background service, desktop agent and command
  line tool.

## What works today

* Device list of the tailnet with online state and the path Tailscale uses
  (direct, DERP, peer relay).
* QUIC listener on the Tailscale address only (UDP 49321).
* Mutual TLS 1.3 with device keys pinned to verified Tailscale nodes;
  persistent per-device allow, deny and removal decisions.
* Sessions with heartbeat, round-trip time, loss probes, text messages in
  both directions, automatic reconnect and resume.
* **Remote control**: the screen of an allowed device in the window (H.264,
  scaled to fit, full screen), mouse, wheel and keyboard including text
  of other scripts, a menu for key combinations Windows keeps to itself
  (Alt+Tab, Windows key, ...), picture quality presets, watch-only mode.
  Text you copy on one side can be pasted on the other. The sound of the
  remote device is played here with a local playback volume slider. The
  mouse pointer takes the shape it has on the remote device. The current
  display is shown in the toolbar; the display settings list the controlled
  computer's screens for switching. Physical multi-display operation still
  needs verification on real hardware.
* **Remote control center**: click the floating control-center button to
  open its menu. Moving the pointer over the button does not open it. The
  windowed top bar shows the controlled display, connection state and elapsed
  time. Full screen keeps one floating button: drag it to an edge to leave
  one third visible, point at it to reveal it, and click to open the center.
  Nested menus group display settings, picture quality, window scaling,
  sound, security, peripherals, tools and more. Picture presets offer
  original size / 30 Mbit/s, ultra / 14 Mbit/s, HD / 8 Mbit/s and custom
  settings in a nested page; automatic currently uses the HD preset rather
  than adaptive bitrate. Custom bitrate no longer has the old 50,000 kbit/s
  product limit; it remains bounded by the protocol's integer range and the
  selected encoder's capabilities. Frame-rate limits are 30, 60, 90 and
  144 fps. The actual received rate depends on the display, encoder, computer
  and connection.
* **Lock after remote viewing**: the security menu can ask the controlled
  computer to lock when that remote view ends. The setting requires a
  compatible updated background service and desktop agent; it is not a
  promise that an interrupted or forcibly terminated process can perform
  cleanup immediately.
* **Desktop settings**: choose a resolution and refresh rate supported by
  the controlled display. This changes its actual Windows display mode;
  video quality and local zoom remain separate controls. **跟随被控端** restores
  the original mode. **跟随本机（控制端）** follows the physical pixel size of the
  screen containing the control window, including after moving it to another
  screen. If that size is unsupported, it chooses the closest supported mode
  and reports the substitution; it does not create a virtual display driver
  or guarantee an exact fit. Remote sessions keep the controlled computer
  awake by default and release that request
  when viewing ends. Display mode changes are temporary and restored when
  the session stops or disconnects. See the
  [0.2.10 regression guide](docs/TESTING_0.2.10.zh-CN.md) for verification and
  recovery scenarios.
  The home page can install the embedded, signed virtual display driver on
  this computer. The remote display menu sends installation to the computer
  being controlled instead; that computer needs an administrator background
  or a local administrator can install from its home page. Installation
  registers the display device and refreshes the list. Select that screen
  and adjust one of its supported modes. The driver remains installed after
  viewing ends or TS Remote is uninstalled.
  With TSRP 1.5 peers, each active monitor can open in its own draggable
  taskbar window. These windows crop a shared composite desktop stream;
  aggregate resolution and bitrate are shared. The monitor menu offers
  resolution, refresh rate and local viewing scale. **仅虚拟屏** selects an
  existing virtual display as the capture target; physical monitors remain
  active. Runtime monitor creation/removal and Windows system DPI changes
  are reported as unsupported by this driver integration.
* **More than one control window**: **新窗口控制** opens another viewer so
  different devices can be controlled at the same time. Windows for the same
  remote session share its video stream and remote display/quality settings;
  closing one must leave the other subscribed windows running. Text clipboard
  synchronization can be turned off and belongs to the focused control window.
* **Microphone upload**: explicitly enable the local default microphone and
  choose an existing audio output on the controlled computer. For a remote
  application to use it as recording input, an appropriately configured
  virtual audio cable is required; TS Remote does not install a driver or
  create a virtual microphone. Enabling upload turns off remote sound playback
  in that window to reduce feedback. End-to-end recording still needs testing.
* **H.264 codec selection**: tries available Windows Media Foundation hardware
  encoders and decoders, falling back to the software codec when a candidate
  cannot be initialized. This machine's recorded benchmarks used software
  codecs; hardware acceleration across GPU/driver combinations is unverified.
* **Sending files** to the device you control: "Send files...", drag and
  drop on the window, or `tsremote send-file <session> <files>`. They are
  saved in `Downloads\TS Remote` on the other device.
  `tsremote view <device>` opens the window directly on a device.
* Runs for the current user without installation, or as a Windows service.

## Planned (not implemented)

True-color 4:4:4, HDR, muting the controlled computer while continuing to
hear it remotely, privacy-screen mode, relative mouse
mode and whole-window opacity are not implemented. Their control-center
entries are disabled and do not claim to change the remote computer. The
floating button's opacity is separate from whole-window opacity. Fetching
files from the remote device, pictures and files on the clipboard, automatic
bitrate adaptation and Ctrl+Alt+Del are also not supported. Multiple physical
displays, microphone recording routes and hardware codecs require further
real-device acceptance testing.
Administrator applications on the ordinary desktop require an elevated
desktop agent. The default window installs the Windows service after local
administrator approval. To view and operate UAC authorization pages, use that
service on the controlled PC: its SYSTEM helper follows the active input
desktop for capture and input. Initial installation requires local
administrator approval. These permission paths still require real-machine
regression testing; see
[the 0.2.7 testing guide](docs/TESTING_0.2.7.zh-CN.md).

## Requirements

* Windows 10 or 11, 64-bit.
* Tailscale installed, logged in and running on every device, all in the same
  tailnet.

## Start

Double-click `tsremote.exe`.

The normal window checks background compatibility automatically. If no
background is installed, it requests local Windows administrator approval,
installs the service and starts it. A compatible running background is reused:
updating only the interface does not require replacing or restarting it. The
minimum background version is maintained separately from the application
version; it is 0.2.10 for this release because monitor topology and composite
capture require the updated background. Future interface-only builds
can keep that minimum. An older background is updated after approval; a newer compatible
one is never downgraded. Starting a stopped service or explicitly changing
background/data source may still require administrator approval and interrupt
connections. The home sidebar shows the window and background versions
separately; **本机状态与后台管理** opens detailed local service controls.
Cancelling administrator approval keeps the existing background process.
Command-line tools and isolated `--instance` windows skip this setup.
The desktop agent must still match its background, and IPC must be compatible.
An unknown version fails closed instead of triggering an automatic replacement.

The home screen uses a light sidebar for devices. Select a device on the
left, then use **进入桌面** on its desktop card. The actions below the card
apply to that selected device. The sidebar opens sessions, device
permissions, settings and logs in the right content area while keeping the
device sidebar visible. Device rows use left-aligned status dots, names
and state labels. **检测全部设备** restores hidden entries while preserving
their incoming denial; **手动连接设备** accepts a name or address. Each
device's **允许这台设备查看和控制本机** switch sets this computer's permission
to accept control from that device.

Click **控制中心** in the remote toolbar or floating button, then choose
**退出远控** to stop viewing and return home. It releases temporary display
and power requests on the controlled
computer while keeping the underlying connection available. **断开连接**
on the device card ends that connection. F8 only releases remote keyboard
capture. Closing the window stops its remote view and leaves the installed
Windows service available.

* **启动完整控制（管理员）…** requests Windows administrator approval and runs
  in the background for the current account until logoff. Approve it on
  the controlled computer to control elevated applications there.
  The command-line `service console` remains available for limited control
  with the caller's existing rights.
* **安装为 Windows 服务…** starts the background service after a restart.
  Its SYSTEM desktop helper supports UAC authorization pages in the signed-in
  console session. Windows asks for administrator
  rights. The program is copied to `%ProgramFiles%\TS Remote`; with the
  checkbox set, one firewall rule allows inbound UDP for TS Remote from
  Tailscale addresses only. Nothing else on the system is changed.

## Connect and authorize devices

Run TS Remote 0.2.10 on both computers, keep both in the Tailscale network,
select the remote device and choose **进入桌面**. No pairing code is required.
New current tailnet peers are allowed to control this computer by default.
Use **设备授权** or the device-detail switch on the computer being controlled
to deny individual controllers. That permission covers the screen, input,
sound, clipboard text and file transfer. Denying incoming control does not
end a session this computer opened in the opposite direction.

Removing a device also denies its incoming control. **检测全部设备** can
restore its list entry, but only explicitly allowing it restores permission.
Those decisions survive restarting and upgrading. Earlier denied or
outbound-only known devices keep their earlier incoming restriction when
migrating; enable them explicitly if reverse control is wanted.

The background checks the actual current Tailscale node and pins its
application key. An unknown/removed node, expired key, changed application
key or Tailscale identity mismatch is refused. Update the remote background
as well as its window when upgrading from a release that required pairing.
The CLI retains legacy pairing commands for compatibility and isolated tests.

## Command line

Many background and device actions are available as `tsremote <command>`:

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
| `tsremote diagnostics [--target <device>] [--redact] [--output <new-file>]` | check every layer; `--json` exports a structured report |

`tsremote.exe` is a window program, so an interactive PowerShell or cmd
prompt does not wait for it: the prompt comes back before the output is
finished. Pipe the output (`tsremote status | Out-String`) or use
`Start-Process -Wait` in scripts.

## Troubleshooting

Start with `tsremote diagnostics | Out-String`; it names the failing layer.

The report includes the running program/background/agent versions, display
and input privileges, configuration checks, and data-source locations. Export
a report with `tsremote --json diagnostics --redact --output report.json`; the
destination must be a new file. Reports include diagnostic metadata, not
private keys, pairing secrets or clipboard contents. `--redact` masks IP
addresses; review device names and local paths before sharing a report.
Compatible window/background version differences are informational, while a
background below the required minimum, incompatible IPC, or mismatched
background/agent versions remains a diagnostic problem.

Identity and pairings live in `%LOCALAPPDATA%\TSRemote` for the user background
and `%ProgramData%\TSRemote` for the installed Windows service, independently
of the program's extracted folder. Opening a new package or deleting an old
package does not remove either default data directory. The two backgrounds
use different Windows DPAPI accounts and therefore different identities:
their encrypted files cannot simply be copied between directories. If older
pairings appear missing, use Settings to choose the historical user data or
machine-service data. This choice is remembered and both stores are kept;
switching backgrounds ends active connections and may request local UAC
approval. Existing user data is no longer silently replaced by a new machine
identity on first installation. Relative custom data paths are rejected.

To remove the installation, run the package's `uninstall.ps1` from an elevated
PowerShell. It removes the service (including automatic startup), the exact TS
Remote firewall rule, installed program and matching startup shortcuts/Run
entries. It keeps identity, pairings, configuration and logs by default. Add
`-RemoveData` to explicitly erase machine and current-user TS Remote data,
and `-AllUsers` to include other ordinary local user profiles. Use `-WhatIf`
to preview actions without changing the computer; `-Force` skips the data
deletion confirmation. Downloaded/transferred files, other portable copies
and custom `TSREMOTE_DATA_DIR` folders are kept. `tsremote service uninstall`
removes only the service and its firewall rule, retaining program and data.

| Symptom | Likely cause |
|---|---|
| "TS Remote is not running on this computer" | choose **Start TS Remote** in the window |
| Listener "NOT listening" | Tailscale is stopped or logged out; the listener returns by itself when Tailscale runs |
| "no answer from ...:49321" | TS Remote is not running on the other device, or its firewall blocks inbound UDP (install with the firewall checkbox) |
| "not paired" or direct authorization unsupported | update both background processes to 0.2.10; the normal interface requires no pairing code |
| "permission_denied" | on the controlled PC, enable this controller in **设备授权**; rediscovery does not restore a previously removed device's permission |
| "tailscale_identity" | the current Tailscale node, address or remembered application key does not match; check both devices and their selected data sources |
| Device shown offline | check `tailscale status` on that device |
| Tailscale path shows DERP | Tailscale found no direct path; TS Remote still works, with higher latency |
| Desired resolution or refresh rate is unavailable | common resolutions remain visible but unsupported ones are disabled; only modes reported by the controlled display driver can be applied |
| Follow-local mode does not match the controller exactly | the controlled driver does not expose that size, so the closest supported mode is selected; exact matching requires display/driver support |
| The microphone is heard remotely but cannot be selected as recording input | upload plays into the selected remote output; configure an existing virtual audio cable for the remote application's recording input |
| Picture size changes but Windows resolution does not | video quality changes encoded pixels; use the remote display settings to change the actual Windows mode |
| A display mode change is unavailable with an older peer | update the controlled background and desktop agent as well as the window; ordinary viewing should continue |
| Display settings did not restore after a hardware or driver change | reconnect and inspect the controlled PC's display settings and logs; hot unplug, driver failure and power loss require separate verification |

Logs: `%ProgramData%\TSRemote\logs` (service) or `%LOCALAPPDATA%\TSRemote\logs`
(current user).

## Build

```powershell
installer\scripts\build.ps1 -Zip
```

The script assembles and verifies a unique staging directory before
publishing the final folder and optional ZIP. If an old package is in use
or cannot be replaced, it reports the retained staging path and leaves the
old package in place; it does not stop running programs. Close the old
package normally and rerun the build. `-OutputDirectory <path>` selects an
alternative final package folder inside this repository for isolated
verification; the default remains `dist\TSRemote-<version>-x64`.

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
