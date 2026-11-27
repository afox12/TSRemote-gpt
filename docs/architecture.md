# Architecture

This document describes TS Remote **as implemented in V0.1**. Parts that are
planned but not built are listed under [Not implemented yet](#not-implemented-yet).

## Responsibilities

| Concern | Owner |
|---|---|
| Finding devices, NAT traversal, WireGuard encryption, choosing direct / DERP / peer relay | **Tailscale** (unmodified; TS Remote only reads its state) |
| Application transport: reliable streams and unreliable datagrams | **QUIC** (Quinn) inside the Tailscale network |
| Who is the other device, is it allowed to connect | **TS Remote** (device keys, pairing, trust store) |

TS Remote never runs its own signalling, STUN or TURN servers and never asks
for a port to be forwarded on a router.

## Processes

```text
                       user session (e.g. session 1)                 session 0
 ┌───────────────┐   ┌───────────────┐                     ┌──────────────────────────┐
 │ tsremote-gui  │   │ tsremote (CLI)│                     │     tsremote-service     │
 └───────┬───────┘   └───────┬───────┘                     │  identity, trust store   │
         │   control pipe (JSON lines)                     │  QUIC listener, sessions │
         └───────────┬───────┴────────────────────────────►│  Tailscale observation   │
                                                           │  agent supervision       │
 ┌───────────────┐         agent pipe (JSON lines)         │                          │
 │ tsremote-agent│◄───────────────────────────────────────►│                          │
 │ (user's token)│   started by the service with           └────────────┬─────────────┘
 └───────────────┘   CreateProcessAsUser                                │ QUIC / UDP 49321
                                                                        ▼ on the Tailscale address
                                                                 other TS Remote devices
```

* **Service** (`tsremote-service.exe`) owns everything that must work without
  a logged-on user. It runs as LocalSystem in session 0, which Windows isolates
  from every desktop, so it never touches a screen, keyboard or clipboard.
* **Agent** (`tsremote-agent.exe`) is an ordinary process of the logged-on
  user. The service starts it in the console session with that user's token
  and re-evaluates it on logon, logoff and console changes. In V0.1 the agent
  attaches, identifies itself, reports the desktop geometry and follows the
  service's activity; capture and input will be added to this process.
* **GUI** and **CLI** are clients of the service. Closing them does not end a
  session.

The service can also run in **console mode** (`tsremote-service console`) as a
normal process of the current user with per-user data. It is the same daemon;
only the data location, the pipe access policy and the way the agent is
started differ. Console mode needs no installation.

Only one agent (console session) is supported. The pipe protocol and the
supervisor are written so that more sessions can be added.

## Crates

```text
apps/tsremote-gui ─────┐
apps/tsremote-cli ─────┼─► tsremote-ipc ─► tsremote-session ─► tsremote-network ─► tsremote-security
apps/tsremote-agent ───┘        │                │                    │                   │
apps/tsremote-service ──────────┴────────────────┴──► tsremote-tailscale                  │
                                                                                          ▼
              tsremote-protocol ◄──────────────(all of the above)──────────────── tsremote-platform
                      │                                                                   │
                      └──────────────────────► tsremote-core ◄────────────────────────────┘
```

| Crate | Responsibility | `unsafe` |
|---|---|---|
| `tsremote-core` | errors, ids, configuration, paths, logging | forbidden |
| `tsremote-protocol` | TSRP wire format; no I/O | forbidden |
| `tsremote-platform` | every Win32 call: DPAPI, ACLs, named pipes, sessions, SCM | yes, isolated here |
| `tsremote-tailscale` | `TailscaleProvider` trait, CLI back end, output parsing | forbidden |
| `tsremote-security` | device identity, TLS configuration, pairing, auth proofs, trust store | forbidden |
| `tsremote-network` | QUIC listener / connector / connection, framed streams | forbidden |
| `tsremote-session` | handshake, authorization, heartbeats, reconnect, resume | forbidden |
| `tsremote-ipc` | local pipe protocol, client, server loop | forbidden |
| `tsremote-capture`, `-codec`, `-input`, `-audio`, `-transfer` | **empty placeholders** for V0.2 / V1.0 | - |

Nothing outside `tsremote-tailscale` parses Tailscale output, and nothing
outside `tsremote-platform` calls Win32.

## Connection life cycle

1. The user names a device. The service resolves it through the Tailscale
   snapshot to a Tailscale address and a stable node id.
2. A QUIC connection is opened from this machine's Tailscale address to
   `peer:49321`. TLS 1.3 with mutual authentication proves both device keys.
3. On the control stream the TSRP handshake runs: hello and version
   negotiation, check of the Tailscale node the packets come from, then either
   pairing (first contact) or proof of the pairing secret.
4. `SessionCreate` is authorized against the trust store and answered with a
   session id and a resume token.
5. Both sides exchange heartbeats (round-trip time) and datagram probes (loss)
   until the session ends.

When a connection is lost the **connecting** side reconnects with exponential
back-off and presents the resume token; the **accepting** side keeps the
session for `session.resume_ttl_ms` and then frees it. If the window has
passed (or the accepting service restarted), a new session is created with
the stored pairing. A change of the Tailscale path (DERP ↔ direct) does not
interrupt the QUIC connection; it is reported as an event.

## Listener binding

The listener binds to this machine's Tailscale address only, never to a
wildcard address (the transport refuses wildcard addresses outright). A
supervisor re-checks Tailscale every `network.bind_retry_interval_ms` and
closes or re-binds the listener when Tailscale stops, logs out or changes the
address.

## Data

| Mode | Directory | Contents |
|---|---|---|
| service | `%ProgramData%\TSRemote` | `config.toml`, `logs\`, `secure\identity.dpapi`, `secure\trusted_devices.dpapi` |
| console | `%LOCALAPPDATA%\TSRemote` | same layout |

Before the service uses `%ProgramData%\TSRemote` it verifies that the
directory (and any existing file it will read) is owned by an
administrator-controlled account and replaces the inherited ACL with
"SYSTEM and Administrators only". See [security.md](security.md).

## Not implemented yet

Screen capture, video encoding and decoding, keyboard and mouse control,
audio, clipboard, file transfer, multiple monitors, unattended access policy
and connection history. The protocol reserves message types, datagram
channels, capability bits and permission bits for them, but **no code for
these features exists** and no build announces them.
