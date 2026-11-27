# Roadmap

The goal is a practical remote control product with the feature set of
"UU Remote", where devices are chosen from the Tailscale tailnet. Work
proceeds straight towards that product; parts are verified on real devices
as soon as devices are available, without blocking the next part. Current
state: [PROJECT_STATUS.md](PROJECT_STATUS.md).

| # | Part | State |
|---|---|---|
| 1 | Foundation: Tailscale discovery, QUIC, device identity, pairing, sessions, reconnect | implemented; tested on one machine |
| 2 | One program (`tsremote.exe`): window, service, agent, command line | implemented; tested on one machine |
| 3 | Screen capture (DXGI Desktop Duplication) in the agent | not started |
| 4 | H.264 encoding and decoding (Media Foundation, hardware when available) | not started |
| 5 | Video transport over QUIC datagrams: fragmentation, late-frame drop, key-frame requests, bitrate adaptation | not started |
| 6 | Remote screen window: display, scaling, full screen | not started |
| 7 | Keyboard and mouse control (SendInput), including the secure desktop limits | not started |
| 8 | Clipboard (text first, then files and images) | not started |
| 9 | File transfer | not started |
| 10 | System audio (WASAPI loopback) | not started |
| 11 | Multiple monitors, resolution and quality settings | not started |
| 12 | Unattended access policy, connection history, permission management | not started |
| 13 | Installer, icon, version resource, code signing | scripts and MSI definition exist; MSI never built |

## Verification still owed for parts 1 and 2

* two real Windows machines: same LAN, different networks, DERP or peer
  relay, real network loss, security scenarios (`docs/testing.md`);
* running as an installed Windows service, agent started from session 0;
* the firewall rule, the MSI package;
* a person looking at the window.
