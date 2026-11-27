# Roadmap

Stages are gated: a stage is only complete when its acceptance tests in
[testing.md](testing.md) have passed on real devices. Current status is
tracked in [PROJECT_STATUS.md](PROJECT_STATUS.md).

## V0.1 - network foundation

| Item | State |
|---|---|
| Cargo workspace, configuration, logging | implemented, tested |
| TSRP protocol 1.0 | implemented, tested |
| Tailscale status, device discovery, path detection | implemented, tested against a real tailnet (one machine) |
| QUIC client and server, TLS identity verification | implemented, tested (loopback and own Tailscale address) |
| Device identity, pairing, authorization, revocation | implemented, tested |
| Heartbeat, RTT, disconnect detection, reconnect, resume | implemented, tested (simulated outage) |
| Windows service | implemented; **install/start as a real service not yet verified** (needs administrator rights) |
| Desktop agent and named pipes | implemented, tested in console mode; **CreateProcessAsUser path not yet verified** |
| GUI, CLI, diagnostics | implemented; GUI appearance not yet reviewed by a person |
| Install scripts, MSI definition | scripts implemented; **MSI not yet built** |
| **Acceptance: two real Windows machines (scenarios A-E)** | **PENDING** |

V0.1 is not released until the acceptance row is done.

## V0.2 - remote desktop (not started)

DXGI Desktop Duplication capture, H.264 encoding (hardware with software
fallback), video over QUIC datagrams with fragmentation and late-frame
handling, decoding and display, keyboard and mouse control, resolution and
quality settings, network quality statistics.

Work on V0.2 does not start before V0.1 is accepted.

## V1.0 - complete personal edition (not started)

System audio (WASAPI loopback), two-way clipboard, file transfer, multiple
monitors, unattended access policy, connection history, permission
management, complete installer and uninstaller, fault diagnosis, stability
tests.
