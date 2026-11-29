# TSRP - Tailscale Remote Protocol, version 1.5

TSRP is the application protocol two TS Remote devices speak over QUIC. This
document matches `crates/tsremote-protocol`; the golden vectors in
`tests/protocol/wire_format.rs` pin the encoding.

TSRP 1.4 adds `VirtualDisplayInstall` (0x010A) and its asynchronous result
(0x010B), gated by the negotiated `virtual-display-install` capability
(bit 19). Only a viewer with active screen and input permissions can ask
the controlled host to install its embedded driver. The receiving host
requires an administrator background; it never displays UAC in session 0.

TSRP 1.5 adds `HostDisplayConfigure` (0x010C) and `HostDisplayState`
(0x010D), gated by `host-displays` (capability bit 20). The state reports
active monitor geometry, virtual-display identity, scale metadata and the
stable capture index. `OnlyVirtual` changes the capture target without
reloading the driver. `AddVirtual` and `RemoveVirtual` are executed by the
controlled computer's background (LocalSystem), which rewrites the driver's
monitor count and restarts the adapter; the desktop agent only refreshes its
list. System-scale changes remain unsupported. A viewer can request display
255 in `VideoRequest` to receive one
bounded composite desktop with all active monitors and negative-coordinate
layouts preserved.

Local GUI/service/desktop-agent IPC is version 2 in application 0.2.11.
Event subscribers send `SubscribeVersioned` with the exact IPC version;
legacy and mismatched subscriptions receive an upgrade error. `GetStatus`
remains available to discover an older background before updating it.

TSRP 1.3 adds direct Tailscale authorization (`tailnet-auth`, capability bit
17). In normal tailnet mode both peers verify each other's current stable
Tailscale node and use the existing AuthRequest/AuthResponse messages with
HMAC proofs keyed by the current TLS exporter. First contact pins the
application key to that node; local per-node permission decides incoming
control. No new authentication message layout or pairing code is needed.
Older peers and explicit loopback development retain the legacy pairing
handshake below. Authorization is checked on create and resume.

## Transport

| Item | Value |
|---|---|
| Transport | QUIC over UDP, default port **49321**, inside the Tailscale network |
| TLS | 1.3 only, mutual authentication, ALPN `tsrp/1`, no resumption, no 0-RTT |
| Control channel | the first bidirectional stream opened by the connecting device |
| Datagrams | QUIC unreliable datagrams (RFC 9221) |
| Other streams | up to 8 bidirectional streams may be opened; only the control stream is used in 1.0. Unidirectional streams are not allowed |

Control messages, video, audio and file data are meant to use separate
streams or datagrams so that they cannot block each other. In 1.0 only the
control stream and the probe datagrams exist.

### QUIC close codes

| Code | Meaning |
|---:|---|
| 0 | normal |
| 1 | protocol error |
| 2 | unauthorized (not paired, revoked, authentication or node check failed) |
| 3 | timeout (authentication or heartbeat deadline) |
| 4 | shutting down |
| 5 | replaced by a newer connection of the same session |
| 6 | limit exceeded |

## Stream frames

```text
frame   = header (32 bytes) | [extension block] | body
```

All header integers are big-endian.

| Offset | Size | Field |
|---:|---:|---|
| 0 | 4 | magic `TSRP` |
| 4 | 1 | protocol major |
| 5 | 1 | protocol minor |
| 6 | 2 | message type |
| 8 | 2 | flags (bit 0: extension block present; other bits must be 0) |
| 10 | 2 | reserved, must be 0 |
| 12 | 16 | session id (all zero before a session exists) |
| 28 | 4 | payload length (extension block + body) |

A receiver validates the header **before** reading the payload: unknown
magic, unsupported major version, unknown flags, non-zero reserved bytes,
unknown or reserved message types and a payload length above the limit of the
message type are rejected without allocating memory for the payload.

### Versions

A different major version is incompatible. A higher minor version only adds
message types or extensions. The connecting device announces the range it
supports; the accepting device answers with the highest version both support
or with `unsupported_version`. Hello messages are frozen for major version 1
and may only be extended through the extension block.

### Extension block

```text
block     = block_len (u16) | extension*
extension = type (u16) | len (u16) | data
```

An extension type with the high bit set is *critical*: a receiver that does
not know it rejects the frame. Unknown non-critical extensions are ignored.
Limits: 16 extensions, 1024 bytes each, 4096 bytes in total, no duplicates.

| Type | Name | Content |
|---:|---|---|
| 0x0001 | trace id | 16 random bytes sent with `ClientHello` to correlate the logs of both devices |

### Bodies

Bodies are encoded with [postcard](https://postcard.jamesmunns.com/wire-format)
(variable-length integers, length-prefixed strings and byte arrays, fields in
declaration order). After decoding, every message is validated; bytes left
over after the body are an error.

## Messages

| Type | Name | Direction | Max body |
|---:|---|---|---:|
| 0x0001 | ClientHello | C → S | 4 KiB |
| 0x0002 | ServerHello | S → C | 4 KiB |
| 0x0010 | AuthRequest | C → S | 4 KiB |
| 0x0011 | AuthResponse | S → C | 4 KiB |
| 0x0020 | PairRequest | C → S | 4 KiB |
| 0x0021 | PairResponse | S → C | 4 KiB |
| 0x0022 | PairConfirm | C → S | 4 KiB |
| 0x0023 | PairComplete | S → C | 4 KiB |
| 0x0030 | SessionCreate | C → S | 4 KiB |
| 0x0031 | SessionAccept | S → C | 4 KiB |
| 0x0032 | SessionClose | both | 4 KiB |
| 0x0040 | Heartbeat | both | 256 B |
| 0x0041 | HeartbeatResponse | both | 256 B |
| 0x0050 | Text | both | 64 KiB (text ≤ 16 KiB) |
| 0x0100 | VideoRequest | viewer → sharer | 4 KiB |
| 0x0101 | VideoPacket | sharer → viewer, on the picture stream | 1 000 064 B (picture ≤ 1 000 000 B) |
| 0x0102 | VideoStop | both | 4 KiB |
| 0x0103 | ScreenInfo | sharer → viewer | 4 KiB (≤ 16 displays) |
| 0x010A | VirtualDisplayInstall | viewer → sharer | 4 KiB (empty body) |
| 0x010B | VirtualDisplayInstallResult | sharer → viewer | 4 KiB |
| 0x010C | HostDisplayConfigure | viewer → sharer | 4 KiB |
| 0x010D | HostDisplayState | sharer → viewer | 64 KiB |
| 0x0110 | InputEvents | viewer → sharer | 64 KiB (≤ 64 events) |
| 0x0120 | AudioRequest | viewer → sharer | 4 KiB |
| 0x0130 | Clipboard | both, between viewer and sharer | 256 KiB + 16 B |
| 0x0140 | FileOffer | sender, first frame of a file stream | 4 KiB |
| 0x0141 | FileChunk | sender, on the file stream | 256 KiB + 16 B |
| 0x0142 | FileEnd | sender, on the file stream | 4 KiB |
| 0x0143 | FileResult | receiver, on the file stream | 4 KiB |
| 0x00FF | Error | both | 4 KiB |

C = connecting device, S = accepting device. `PairConfirm`, `PairComplete`,
`SessionAccept` and `Text` are additions to the list in the project brief:
pairing needs key confirmation in both directions, and `Text` is the
two-way payload used to verify V0.1.

Reserved for later versions (recognised and rejected with a precise error):

| Type | Name |
|---:|---|
| 0x0144 | FileRequest |

### Field summary

* **ClientHello**: `min_version`, `max_version`, `device_id`, `device_name`,
  `app_version`, `platform`, `capabilities`, `nonce[32]`
* **ServerHello**: `version`, `device_id`, `device_name`, `app_version`,
  `platform`, `capabilities`, `nonce[32]`, `paired`, `pairing_available`
* **AuthRequest**: `proof[32]` · **AuthResponse**: `proof[32]`, `granted`
* **PairRequest**: `spake_message` · **PairResponse**: `spake_message`,
  `confirmation[32]` · **PairConfirm**: `confirmation[32]` ·
  **PairComplete**: `granted`
* **SessionCreate**: `purpose` (1 interactive, 2 probe), optional
  `resume { session_id, token[32] }`
* **SessionAccept** (session id in the header): `resume_token[32]`,
  `resumed`, `heartbeat_interval_ms`, `heartbeat_timeout_ms`,
  `resume_ttl_ms`, `permissions`
* **SessionClose**: `reason`, `message`
* **Heartbeat**: `seq`, `timestamp_micros` · **HeartbeatResponse**: `seq`,
  `echo_timestamp_micros`
* **Text**: `seq` (starts at 1 per direction), `text`
* **Error**: `code`, `message`, `fatal`
* **VideoRequest**: `display`, `max_width` (0 = size of the display),
  `fps`, `bitrate_kbps`, `keyframe` (the next picture must decode on its
  own). Sent again to change the parameters or to ask for a key frame.
  `display = 255` requests the bounded composite of all active displays.
* **VideoPacket**: `width`, `height`, `timestamp_us`, `keyframe`, `data`
  (one H.264 picture as an Annex B byte stream; SPS and PPS precede every
  key frame)
* **VideoStop**: no fields. Ends screen sharing; also the answer to a
  request that is not permitted (after a non-fatal `Error`).
* **AudioRequest**: `enabled`
* **Clipboard**: `text` (1 byte to 256 KiB of UTF-8, no NUL character)
* **FileOffer**: `name` (a plain file name, see below), `size` (bytes) ·
  **FileChunk**: `data` (1 byte to 256 KiB) · **FileEnd**: no fields ·
  **FileResult**: `ok`, `message` (where the file was saved, or why not)
* **ScreenInfo**: `display` (index of the display being shared),
  `displays` (each `width`, `height`, `primary`; the index in this list is
  what `VideoRequest.display` takes), `cursor` (shape of the mouse
  pointer: 0 arrow, 1 text, 2 hand, 3 size west-east, 4 size north-south,
  5 size NW-SE, 6 size NE-SW, 7 move, 8 wait, 9 busy in the background,
  10 cross, 11 not allowed, 12 help, 13 hidden, 255 a shape of the
  program under the pointer). Sent when sharing starts and whenever any
  of it changes; ignored by a device that does not view the sender.
* **InputEvents**: `events`, each one of `MouseMove { x, y }` (0..65535
  across the display being shared), `MouseButton { button, down }` (0 left,
  1 right, 2 middle), `MouseWheel { dx, dy }` (120 per notch),
  `Key { vk, down }` (Windows virtual-key code 1..254), `Text { text }`
  (≤ 256 bytes, no control characters)

Limits: device name ≤ 64 characters, no control characters in names or
reasons, reason ≤ 512 bytes, SPAKE2 message ≤ 64 bytes.

`device_id` in a hello must equal the SHA-256 of the public key proven by the
TLS handshake; otherwise the connection is rejected (`identity_mismatch`).

### Error codes

1 protocol_violation · 2 unsupported_version · 3 not_paired · 4 auth_failed ·
5 permission_denied · 6 pairing_unavailable · 7 pairing_failed ·
8 pairing_locked · 9 pairing_expired · 10 session_not_found ·
11 limit_reached · 12 timeout · 13 shutting_down · 14 internal ·
15 tailscale_identity · 16 message_too_large · 17 unexpected_message ·
18 identity_mismatch

### Close reasons

1 user · 2 shutdown · 3 revoked · 4 timeout · 5 replaced · 6 error · 7 completed

### Capability and permission bits

| Bit | Capability | Permission |
|---:|---|---|
| 0 | text | incoming-session |
| 1 | datagram-probe | |
| 2 | session-resume | |
| 8 | video | view-screen |
| 9 | input | control-input |
| 10 | audio | audio |
| 11 | clipboard | clipboard |
| 12 | file-transfer | file-transfer |
| 13 | desktop-settings | unattended *(reserved)* |
| 14 | remote-security | |
| 15 | microphone | |
| 16 | extended-display-modes | |
| 17 | tailnet-auth | |
| 18 | host-devices | |

A 1.0 build announces capabilities 0-2 and 8-12. An allowed current tailnet
node receives the permissions below without pairing; legacy pairing grants the
permissions incoming-session, view-screen, control-input, audio, clipboard
and file-transfer.

## Handshake

```text
C                                                   S
│ ClientHello (+ trace id) ───────────────────────► │ identity = TLS key? version? Tailscale node?
│ ◄─────────────────────────────────── ServerHello  │
│                                                   │
│ normal tailnet mode (both advertise tailnet-auth): │
│ AuthRequest { proof } ──────────────────────────► │ verified node + persistent allow policy + TLS exporter proof
│ ◄──────────────────────── AuthResponse { proof }  │
│                                                   │
│ legacy paired devices:                            │
│ AuthRequest { proof } ──────────────────────────► │ verify with the pairing secret
│ ◄──────────────────────── AuthResponse { proof }  │
│                                                   │
│ legacy code-based first contact:                  │
│ PairRequest { A } ──────────────────────────────► │ attempt counted
│ ◄───────────────────── PairResponse { B, confB }  │
│ PairConfirm { confA } ──────────────────────────► │
│ ◄─────────────────────────────────── PairComplete │
│                                                   │
│ SessionCreate ──────────────────────────────────► │ authorization
│ ◄────────────────────────────────── SessionAccept │
│ ◄──────── Heartbeat / Text / SessionClose ──────► │
```

If the session named in `SessionCreate.resume` is unknown, the accepting
device answers with a non-fatal `Error(session_not_found)` and the connecting
device sends a second `SessionCreate` without `resume`.

The cryptographic details are in [security.md](security.md).

## Heartbeats

Both devices send `Heartbeat` every `heartbeat_interval_ms` and answer the
peer's heartbeats. The round-trip time is the difference between sending a
heartbeat and receiving its echo, measured on the sender's own monotonic
clock. A device that receives nothing for `heartbeat_timeout_ms` treats the
connection as lost.

## Datagrams

```text
channel (u8) | flags (u8, 0) | reserved (u16, 0) | sequence (u32) | payload (≤ 1100 bytes)
```

| Channel | Name | |
|---:|---|---|
| 0x01 | Probe | payload starts with the sender's timestamp (u64); echoed by the receiver |
| 0x02 | ProbeReply | same sequence and payload as the probe |
| 0x10 | Video | reserved |
| 0x20 | Audio | one AAC frame of the sharing device's sound; `sequence` counts the frames |

Probes measure loss on the datagram path. Malformed datagrams are dropped
silently.

The payload limit of 1100 bytes fits Tailscale's tunnel MTU of 1280 bytes.
Channel 0x10 stays reserved: pictures are sent on a stream (see below),
which needs no fragmentation of its own. Probe payloads are at least 8
bytes, audio payloads at least 1.

## Screen sharing

Only the device that opened a session (the viewer) may ask for the screen of
the other (the sharer), and only with the `view-screen` permission.

1. The viewer sends `VideoRequest` on the control stream.
2. The sharer opens one bidirectional QUIC stream for pictures and writes
   `VideoPacket` frames on it, in the same framing as the control stream.
   The viewer accepts such a stream only on a session it opened itself. The
   first picture is a key frame.
3. The viewer may send `VideoRequest` again at any time: with other
   parameters, or with `keyframe` after it lost pictures.
4. Either side ends sharing with `VideoStop`. A request that is not
   permitted is answered with a non-fatal `Error` and `VideoStop`; the
   session stays open.

`InputEvents` are accepted on a session the other device opened, with the
`control-input` permission, and performed only while that device views the
screen. Invalid events are ignored one by one.

`Clipboard` carries text copied on one device to the other. A device
accepts it from the device it connected to, and from a device that
connected to it only with the `clipboard` permission and while that device
views the screen. Text that is not accepted is dropped without an answer.

## Sound

The viewer of a screen sends `AudioRequest { enabled: true }` on the control
stream; the sharer needs to have granted `audio`. A request that is not
permitted is answered with a non-fatal `Error`.

The sound of the sharer then arrives as datagrams on channel 0x20. Each
carries one raw AAC-LC frame: 48 kHz, stereo, 1024 samples per channel (about
21 ms), numbered from 1 by the `sequence` field. The format is fixed, so a
decoder needs no configuration from the stream (AudioSpecificConfig `11 90`)
and can start with any frame. A gap in the numbers is lost sound; nothing is
retransmitted. A frame that does not fit a datagram is not sent. While the
sharer plays nothing, nothing is sent. Only the device that opened the
session accepts sound.

## File transfer

A device sends a file to the device it connected to; the receiver needs to
have granted `file-transfer`. Each file uses one bidirectional QUIC stream,
opened by the sender:

```text
sender:    FileOffer  FileChunk ... FileChunk  FileEnd
receiver:                                               FileResult
```

* The chunks carry exactly `size` bytes in total. More, fewer, or a stream
  that ends without `FileEnd` make the receiver discard the file.
* The receiver answers once with `FileResult`. It may do so early - without
  the permission, when it cannot save the file, when it is busy - and then
  stops reading the stream; the sender sees its writes fail and reads the
  result.
* `name` must be usable as a file name as it is: no path separator, none of
  `\ / : * ? " < > |`, no control character, not empty, at most 255 bytes,
  no leading space, no trailing space or dot, and not a Windows device name
  (`CON`, `NUL`, `COM1`, ... with or without an extension). An offer with any
  other name is a protocol error. The receiver chooses the directory and
  never overwrites an existing file.
* A device accepts at most 8 streams (pictures and files) from its peer at a
  time; further streams are refused until one ends.
