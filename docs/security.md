# Security

This document describes what TS Remote 0.2.9 protects, how, and what it does
**not** protect. It has not been reviewed by an independent party.

## Two independent identities

| Identity | Proven by | Checked by TS Remote |
|---|---|---|
| **Tailscale node** | Tailscale (WireGuard key, peer membership, ACLs) | fresh `tailscale whois` and an uncached peer map must agree on the address and stable node id; expired, removed and unknown nodes are refused |
| **TS Remote device** | an Ed25519 key pair generated on first start | TLS 1.3 handshake signature, first-contact key pin tied to the verified stable Tailscale node, and TLS channel proof |

Both identities must hold. A stolen application key cannot move to another
Tailscale node. As requested by the owner on 2026-11-29, **current tailnet
peers are allowed to control this computer by default without a pairing
code**. Each device can be denied independently on the computer being
controlled. Previously denied known devices stay denied when upgrading.

## Device identity

* Each installation generates an Ed25519 key pair (`ring` through `rcgen`).
* `DeviceId = SHA-256(SubjectPublicKeyInfo)`; the fingerprint shown in the UI
  is that value in groups of four hex digits.
* The private key is stored as PKCS#8, encrypted with **Windows DPAPI** under
  the account that runs the service (LocalSystem for the installed service).
  The machine-wide DPAPI scope is deliberately not used.
* A key file that exists but cannot be decrypted is an error. It is never
  replaced automatically, because that would silently change the identity.

## Transport security

* QUIC with TLS 1.3 only; ALPN `tsrp/1`; session tickets, resumption and
  0-RTT are disabled, so every connection is a full mutual handshake.
* Both sides present a self-signed certificate that merely carries the public
  key. Trust does not come from a certificate authority but from **pinning**:
  * the handshake signature is always verified (Ed25519 only) - a certificate
    whose private key the peer does not hold fails the handshake;
  * the connecting side pins a known peer key; first contact pins the key
    only after independently verifying the current Tailscale node;
  * the accepting side accepts any valid device key at the TLS layer and
    decides at the application layer.
* rustls calls a custom verifier "dangerous" because it replaces the default
  one. No verification step is disabled.

## Direct tailnet authentication

Normal Tailscale connections negotiate the `tailnet-auth` capability. The
existing `AuthRequest` and `AuthResponse` messages prove the current TLS
exporter value with HMAC-SHA256, binding both device ids, both fresh nonces,
the role and the TLS channel. No long-term pairing secret or code is needed.
Authorization comes from the current Tailscale identity and local node
policy; the channel proof does not replace either check.

Both accepting and connecting sides verify the actual remote address. Every
incoming create/resume checks membership again. Active sessions are checked
every three seconds and closed if their node disappears, expires, changes
address without reconnecting, or loses incoming permission. A failed fresh
Tailscale query also closes such sessions. Display-list caches are not used
for these authorization decisions.

An application key change on a known node, or a key moving to another node,
is rejected. An older remote background without this capability requires
updating for a first connection; the interface does not request pairing.

## Legacy pairing compatibility

The CLI and loopback development fixtures retain the earlier code-based
handshake. It is not the normal Tailscale user workflow. In that compatibility
mode, first contact uses a one-time code shown on the accepting device.

* The code has 8 decimal digits (configurable 6-12), comes from the operating
  system's random generator, is valid for 5 minutes, for one device, and for
  5 attempts.
* **SPAKE2** (Ed25519 group) turns the code into a shared key. An attacker
  gets one online guess per attempt and learns nothing for offline guessing.
* The derived keys are bound (HKDF-SHA256) to both device ids, both SPAKE2
  messages and the **TLS channel binding** (RFC 5705 exporter), so an exchange
  cannot be relayed over or replayed into another connection.
* Key confirmation runs in both directions before either side stores the
  other. An attempt is counted before the accepting device answers, so a peer
  that disconnects after a wrong guess still used one attempt.
* The result is a 32-byte pairing secret known to both devices.

Legacy pairing is **directional**: the device that showed the code grants the other
one the right to open sessions to it. The reverse direction needs a second
pairing started on the other device.

With an 8-digit code and 5 attempts the chance of guessing a code is
5 in 100 000 000 per pairing window.

## Authentication of legacy paired devices

Each connection proves knowledge of the pairing secret in both directions
with HMAC-SHA256 over a role label, both device ids, a fresh nonce from each
side and the TLS channel binding. Proofs are compared in constant time.

## Authorization

* Every `SessionCreate`, including a resumed one, requires the effective
  `incoming-session` permission and a currently allowed stable node.
* **Revoke** deletes the known application-key entry, persists a denial for
  its node, and immediately ends its sessions. **Deny** persists the node
  decision and ends incoming sessions without ending outgoing ones.
  Removing a device in the GUI also denies its incoming control; rediscovery
  and restarting do not restore permission. Only an explicit allow does.
* Seeing the screen needs `view-screen`, keyboard and mouse need
  `control-input`. An allowed tailnet node receives these together with
  audio, clipboard and file-transfer permissions. **An allowed device can
  see and control this computer whenever it is reachable, without a local
  confirmation.** Use each computer's device authorization switches to
  choose which peers may control it. Legacy pairing remains directional.
* Keyboard and mouse events are performed only for the device that
  currently views the screen, are never written to a log, and are not
  visible to other programs on the control pipe.
* Clipboard text is exchanged only between a device and the device that
  currently controls its screen (permission `clipboard`), and only text
  copied after viewing started: what was on a
  clipboard before is not sent. Watch-only mode exchanges nothing.
  Clipboard text is never logged and is delivered only to the program
  that shows that screen, not to other clients of the control pipe.
  **While you control a device, anything you copy - including a password
  from a password manager - is sent to that device.**
* The sound a device plays is sent only to the device that currently
  views its screen and asked for it (permission `audio`), never in the
  other direction. It is what the loudspeakers
  play - a call or a video running on the controlled device is heard by
  the controlling one. The microphone is not captured.
* Files can only be sent to a device by an authorized controller (permission
  `file-transfer`), never the other way round. They
  arrive **without anyone confirming at the receiving computer**, in
  `Downloads\TS Remote` of the logged-on user, and are never opened or
  run by TS Remote. The name is checked three times (sender, service,
  agent) to be a plain file name; an existing file is never overwritten;
  an incomplete file is deleted. There is no size limit: an allowed device
  can fill the disk. The file is written by the agent with the user's
  rights, not by the service.
* The desktop agent runs with the rights of the logged-on user. It
  cannot see or operate UAC prompts, the lock screen or windows of
  elevated programs.
* With `security.require_tailscale_identity = true` (default) a known key
  must keep connecting from its pinned Tailscale node, and a
  connection is refused when Tailscale cannot be asked (fail closed).
* A resume token is 32 random bytes, single use, and only valid for the
  device that owns the session.

## Trust store

Known device keys and per-node decisions are kept in one DPAPI-encrypted
file. Format 2 preserves deny records even when the device's key entry is
deleted. Format 1 is migrated while preserving earlier incoming grants and
denials; new nodes are allowed by default. Older programs reject format 2
rather than overwriting its node policies. Legacy pairing secrets remain
encrypted for compatibility. Failed writes roll back in memory. Damaged
files are reported and left untouched.

## Local attack surface

* **Named pipes** are created with an explicit ACL, reject remote clients,
  deny network logons and use `FILE_FLAG_FIRST_PIPE_INSTANCE`, so the name
  cannot be taken over while the service runs. The service identifies each
  client from its access token.
* **Control pipe**: reading is open to interactive users; changing state is
  limited to elevated administrators, LocalSystem and the user at the
  physical console. In console mode the pipe admits only the user who runs it.
* **Agent pipe**: the service accepts exactly the process it started (process
  id, Windows session, user SID and executable path). The agent in turn
  checks that the pipe server is the TS Remote service.
* **Data directory**: `%ProgramData%` lets any user create sub-directories.
  The service therefore refuses to start if `%ProgramData%\TSRemote` or a
  file it reads there is not owned by an administrator-controlled account,
  and restricts the directory to SYSTEM and Administrators.
* Clients connect with identification-level impersonation only: the service
  can see who they are but cannot act on their behalf.

## Input handling

Everything received from the network is length-checked before allocation,
validated after decoding and limited per message type. Limits exist for
pending handshakes, incoming sessions and the time a connection may stay
unauthenticated. Names and reasons from peers and from Tailscale are stripped
of control characters before they reach a log or a terminal.

## Logging

Private keys, pairing secrets and pairing codes are never logged. A pairing
code is returned only to the local user who requested it.

## Known limitations

* **No independent review.** The design follows established building blocks
  but has not been audited.
* **The `spake2` crate** is a RustCrypto implementation that its authors
  describe as not independently audited.
* **Administrators and SYSTEM on a device are trusted.** They can read the
  DPAPI-protected files. DPAPI protects against other accounts and against
  offline copies of the files without the account's credentials.
* **A local user can ask the service to open a session** to an allowed tailnet
  device (when at the console). There is no per-user policy yet.
* **Unsigned binaries.** The executables are not code-signed; Windows may
  warn about them.
* **Firewall.** TS Remote adds no firewall rule by itself. The optional rule
  of `install.ps1 -AddFirewallRule` is limited to Tailscale address ranges.
* **Denial of service** from inside the tailnet is limited by the counters
  above but not eliminated.
* The loopback development mode (`--loopback`) skips the Tailscale node check
  because connections do not pass through Tailscale; it only listens on and
  connects to 127.0.0.1.
