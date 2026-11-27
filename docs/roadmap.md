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
| 3 | Screen capture (DXGI Desktop Duplication) in the agent | implemented for one display; tested on this machine's desktop |
| 4 | H.264 encoding and decoding (Media Foundation) | software encoder and decoder implemented and tested; hardware encoders not started |
| 5 | Video transport: pictures on a QUIC stream of their own, key-frame requests, back-pressure | implemented; tested on loopback. Bit-rate adaptation not started |
| 6 | Remote screen window: display, scaling, full screen | implemented; seen working once on one machine, not yet tried by the owner |
| 7 | Keyboard and mouse control (SendInput) | implemented; tested on one machine. Secure desktop and elevated windows not reachable yet |
| 8 | Clipboard (text first, then files and images) | text implemented; tested in parts on one machine (see PROJECT_STATUS, ISSUE-020) |
| 9 | File transfer | sending to the controlled device implemented and tested on one machine; fetching and resume not started |
| 10 | System audio (WASAPI loopback) | implemented (AAC over datagrams); tested on one machine, never listened to |
| 11 | Multiple monitors, resolution and quality settings | quality presets, choice of display and pointer shape implemented; a second display was never available for a test |
| 12 | Unattended access policy, connection history, permission management | not started |
| 13 | Installer, icon, version resource, code signing | scripts and MSI definition exist; MSI never built |

## Verification still owed for parts 1 to 7

* two real Windows machines: same LAN, different networks, DERP or peer
  relay, real network loss, security scenarios (`docs/testing.md`);
* running as an installed Windows service, agent started from session 0;
* the firewall rule, the MSI package;
* a person looking at the window.
