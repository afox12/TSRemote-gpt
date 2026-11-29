//! The loop serving one session on one connection: heartbeats, round-trip
//! time, liveness, text messages, screen sharing, input and orderly shutdown.
//!
//! Pictures travel on a QUIC stream of their own, opened by the device
//! that shares its screen, so that a large picture never delays control
//! messages or heartbeats.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc};
use tokio::time::MissedTickBehavior;
use tsremote_core::SessionId;
use tsremote_core::timeutil::unix_now_millis;
use tsremote_network::{FrameReader, FrameWriter, NetworkError, PeerConnection};
use tsremote_protocol::datagram::{Datagram, DatagramChannel};
use tsremote_protocol::message::{
    AudioRequest, ClipboardData, ErrorMessage, FileResult, Heartbeat, HeartbeatResponse,
    InputEvents, SessionClose, Text, VideoPacket, VideoStop, truncate_reason,
};
use tsremote_protocol::types::CloseReason;
use tsremote_protocol::{ErrorCode, Frame, Message, Permissions, close_code};

use crate::entry::{Command, Entry};
use crate::error::{FailureKind, SessionError};
use crate::event::{AudioFrame, Direction, SessionEvent};
use crate::files::{FileSource, IncomingFile, receive_file};

/// Time allowed for the final frames to reach the peer.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(750);

/// Streams (pictures, files) one peer may have open at a time.
const MAX_PEER_STREAMS: usize = 8;

/// Payload size of the datagram probes.
const PROBE_SIZE: usize = 64;

fn virtual_display_install_authorized(
    incoming: bool,
    permissions: Permissions,
    video_active: bool,
    capabilities: tsremote_protocol::Capabilities,
) -> bool {
    incoming
        && video_active
        && permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT)
        && capabilities.contains(tsremote_protocol::Capabilities::VIRTUAL_DISPLAY_INSTALL)
}

#[cfg(test)]
mod virtual_display_authorization_tests {
    use super::*;

    #[test]
    fn install_needs_an_incoming_controlled_view_and_negotiated_capability() {
        use tsremote_protocol::Capabilities;
        let permissions = Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT;
        let capabilities = Capabilities::VIRTUAL_DISPLAY_INSTALL;
        assert!(virtual_display_install_authorized(
            true,
            permissions,
            true,
            capabilities
        ));
        assert!(!virtual_display_install_authorized(
            false,
            permissions,
            true,
            capabilities
        ));
        assert!(!virtual_display_install_authorized(
            true,
            permissions,
            false,
            capabilities
        ));
        assert!(!virtual_display_install_authorized(
            true,
            Permissions::VIEW_SCREEN,
            true,
            capabilities
        ));
        assert!(!virtual_display_install_authorized(
            true,
            Permissions::CONTROL_INPUT,
            true,
            capabilities
        ));
        assert!(!virtual_display_install_authorized(
            true,
            permissions,
            true,
            Capabilities::HOST_DEVICES
        ));
    }
}

/// Microseconds on a process-wide monotonic clock.
fn monotonic_micros() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// How a session loop ended.
#[derive(Debug)]
pub(crate) enum LoopExit {
    /// This device closed the session.
    Local(CloseReason),
    /// The peer closed the session.
    Peer(CloseReason, String),
    /// The connection failed or the peer misbehaved.
    Failed(SessionError),
}

pub(crate) struct LoopContext<'a> {
    pub connection: &'a PeerConnection,
    pub writer: FrameWriter,
    pub reader: FrameReader,
    pub session_id: SessionId,
    pub heartbeat_interval: Duration,
    pub heartbeat_timeout: Duration,
    pub entry: &'a Arc<Entry>,
    pub events: &'a broadcast::Sender<SessionEvent>,
    pub commands: &'a mut mpsc::Receiver<Command>,
    /// Where files sent by the peer are handed to the application.
    pub files: &'a mpsc::Sender<IncomingFile>,
}

/// Aborts a task when dropped, so helper tasks never outlive the loop.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn publish(entry: &Entry, events: &broadcast::Sender<SessionEvent>) {
    let _ = events.send(SessionEvent::Updated {
        session: Box::new(entry.snapshot()),
    });
}

/// Serves the session until it ends, then closes the connection.
pub(crate) async fn run_session(ctx: LoopContext<'_>) -> LoopExit {
    let LoopContext {
        connection,
        mut writer,
        mut reader,
        session_id,
        heartbeat_interval,
        heartbeat_timeout,
        entry,
        events,
        commands,
        files,
    } = ctx;

    // Frame reads are not cancellation safe, so a dedicated task performs them.
    let (frame_tx, mut frame_rx) = mpsc::channel::<Result<Frame, NetworkError>>(64);
    let _reader_task = AbortOnDrop(tokio::spawn(async move {
        loop {
            let result = reader.recv().await;
            let ended = result.is_err();
            if frame_tx.send(result).await.is_err() || ended {
                break;
            }
        }
    }));

    // Datagram probes: echo the peer's probes, report echoes of our own.
    let (probe_tx, mut probe_rx) = mpsc::channel::<u32>(64);
    let datagram_connection = connection.clone();
    // Sound is accepted only by the device that opened the session: the
    // one that views the other's screen.
    let hears_peer = entry.direction == Direction::Outgoing;
    let audio_in = entry.with(|s| s.audio_in.clone());
    let microphone_entry = entry.clone();
    let microphone_events = events.clone();
    let _datagram_task = AbortOnDrop(tokio::spawn(async move {
        loop {
            match datagram_connection.read_datagram().await {
                Ok(datagram) => match datagram.channel {
                    DatagramChannel::Probe => {
                        let _ = datagram_connection.send_datagram(&datagram.reply());
                    }
                    DatagramChannel::ProbeReply => {
                        let _ = probe_tx.try_send(datagram.sequence);
                    }
                    DatagramChannel::Audio => {
                        if hears_peer {
                            let _ = audio_in.send(Arc::new(AudioFrame {
                                sequence: datagram.sequence,
                                data: datagram.payload,
                            }));
                        }
                    }
                    DatagramChannel::Microphone => {
                        let authorized = microphone_entry.direction == Direction::Incoming
                            && microphone_entry.with(|state| {
                                state.video_active
                                    && state.info.permissions.contains(
                                        Permissions::VIEW_SCREEN
                                            | Permissions::CONTROL_INPUT
                                            | Permissions::AUDIO,
                                    )
                                    && state
                                        .peer_capabilities
                                        .contains(tsremote_protocol::Capabilities::MICROPHONE)
                            });
                        if authorized {
                            let _ = microphone_events.send(SessionEvent::MicrophoneFrame {
                                local_id: microphone_entry.local_id,
                                sequence: datagram.sequence,
                                data: datagram.payload,
                            });
                        }
                    }
                },
                // A malformed datagram is dropped; datagrams are unreliable anyway.
                Err(NetworkError::Protocol(_)) => {}
                Err(_) => break,
            }
        }
    }));

    // What the peer may do here (incoming) decides which requests are honoured.
    let incoming = entry.direction == Direction::Incoming;
    let permissions = entry.with(|s| s.info.permissions);

    // Outgoing pictures: the application feeds this channel; the stream is
    // opened when the first picture arrives. `send` on the channel waits
    // while the network is slower than the encoder, which slows the capture.
    let (video_tx, mut video_rx) = mpsc::channel::<VideoPacket>(2);
    // Outgoing sound: one datagram per frame. A frame that cannot be sent
    // right now is dropped - late sound is worse than a short gap.
    let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(16);
    let (microphone_tx, mut microphone_rx) = mpsc::channel::<Vec<u8>>(16);
    let microphone_connection = connection.clone();
    let _microphone_writer = AbortOnDrop(tokio::spawn(async move {
        let mut sequence = 0u32;
        while let Some(frame) = microphone_rx.recv().await {
            sequence = sequence.wrapping_add(1);
            let _ = microphone_connection.send_datagram(&Datagram::microphone(sequence, frame));
        }
    }));
    let audio_connection = connection.clone();
    let _audio_writer = AbortOnDrop(tokio::spawn(async move {
        let mut sequence = 0u32;
        while let Some(frame) = audio_rx.recv().await {
            sequence = sequence.wrapping_add(1);
            let _ = audio_connection.send_datagram(&Datagram::audio(sequence, frame));
        }
    }));
    entry.with(|s| {
        s.video_out = Some(video_tx);
        s.audio_out = Some(audio_tx);
        s.microphone_out = Some(microphone_tx);
        s.link = Some((connection.clone(), session_id));
    });
    let video_connection = connection.clone();
    let _video_writer = AbortOnDrop(tokio::spawn(async move {
        let Some(first) = video_rx.recv().await else {
            return;
        };
        let Ok((mut stream, _)) = video_connection.open_control().await else {
            return;
        };
        stream.set_priority(-1);
        let mut next = Some(first);
        while let Some(packet) = next {
            if stream
                .send(session_id, &Message::VideoPacket(packet))
                .await
                .is_err()
            {
                break;
            }
            next = video_rx.recv().await;
        }
    }));

    // Further streams the peer opens: pictures (for a device that asked for
    // them) and files (from a device that may send them). Each is served by
    // a task of its own, all of which end with the session.
    let video_in = entry.with(|s| s.video_in.clone());
    let reader_connection = connection.clone();
    let files_in = files.clone();
    let may_send_files = incoming && permissions.contains(Permissions::FILE_TRANSFER);
    let (local_id, peer_device_id, peer_name) = entry.with(|s| {
        (
            s.info.local_id,
            s.info.peer_device_id,
            s.info.peer_name.clone(),
        )
    });
    let _stream_acceptor = AbortOnDrop(tokio::spawn(async move {
        let mut streams = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = reader_connection.accept_control() => {
                    let Ok((writer, mut reader)) = accepted else {
                        break;
                    };
                    if streams.len() >= MAX_PEER_STREAMS {
                        reader.stop(close_code::LIMIT);
                        continue;
                    }
                    let (video_in, files_in, peer_name) =
                        (video_in.clone(), files_in.clone(), peer_name.clone());
                    streams.spawn(async move {
                        let first = match reader.recv().await {
                            Ok(frame) if frame.header.session_id == session_id => frame,
                            _ => {
                                reader.stop(close_code::PROTOCOL_ERROR);
                                return;
                            }
                        };
                        match first.message {
                            // The controlled device never receives pictures.
                            Message::VideoPacket(packet) if !incoming => {
                                let _ = video_in.send(Arc::new(packet));
                                while let Ok(frame) = reader.recv().await {
                                    match frame.message {
                                        Message::VideoPacket(packet)
                                            if frame.header.session_id == session_id =>
                                        {
                                            let _ = video_in.send(Arc::new(packet));
                                        }
                                        _ => break,
                                    }
                                }
                            }
                            Message::FileOffer(offer) if may_send_files => {
                                let source = FileSource {
                                    local_id,
                                    session_id,
                                    peer_device_id,
                                    peer_name,
                                };
                                receive_file(source, offer, writer, reader, &files_in).await;
                            }
                            Message::FileOffer(_) => {
                                let mut writer = writer;
                                let refusal = Message::FileResult(FileResult {
                                    ok: false,
                                    message: "this device does not accept files from you".to_owned(),
                                });
                                let _ = writer.send(session_id, &refusal).await;
                                writer.finish(FLUSH_TIMEOUT).await;
                                reader.stop(close_code::UNAUTHORIZED);
                            }
                            _ => reader.stop(close_code::PROTOCOL_ERROR),
                        }
                    });
                }
                Some(_) = streams.join_next() => {}
            }
        }
    }));

    let mut ticker = tokio::time::interval(heartbeat_interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_received = Instant::now();
    let mut heartbeat_seq = 0u64;
    let mut probe_seq = 0u32;

    let exit = loop {
        tokio::select! {
            command = commands.recv() => match command {
                // Every handle to the session is gone.
                None => break LoopExit::Local(CloseReason::USER),
                Some(Command::Close { reason, message }) => {
                    let close = Message::SessionClose(SessionClose {
                        reason,
                        message: truncate_reason(message),
                    });
                    let _ = writer.send(session_id, &close).await;
                    break LoopExit::Local(reason);
                }
                Some(Command::Send { message, reply }) => {
                    match writer.send(session_id, &message).await {
                        Ok(()) => {
                            let _ = reply.send(Ok(()));
                        }
                        Err(NetworkError::Protocol(e)) => {
                            let _ = reply.send(Err(SessionError::new(
                                FailureKind::InvalidRequest,
                                e.to_string(),
                            )));
                        }
                        Err(e) => {
                            let error = SessionError::from(e);
                            let _ = reply.send(Err(error.clone()));
                            break LoopExit::Failed(error);
                        }
                    }
                }
                Some(Command::SendText { text, reply }) => {
                    let seq = entry.with(|s| s.next_text_seq);
                    let message = Message::Text(Text { seq, text });
                    match writer.send(session_id, &message).await {
                        Ok(()) => {
                            entry.with(|s| {
                                s.next_text_seq += 1;
                                s.info.texts_sent += 1;
                            });
                            let _ = reply.send(Ok(seq));
                        }
                        // An invalid message (too long) is the caller's
                        // problem; the session itself is fine.
                        Err(NetworkError::Protocol(e)) => {
                            let _ = reply.send(Err(SessionError::new(
                                FailureKind::InvalidRequest,
                                e.to_string(),
                            )));
                        }
                        Err(e) => {
                            let error = SessionError::from(e);
                            let _ = reply.send(Err(error.clone()));
                            break LoopExit::Failed(error);
                        }
                    }
                }
                Some(Command::Notice { message, reply }) => {
                    let message = Message::Error(ErrorMessage::non_fatal(ErrorCode::INTERNAL, message));
                    match writer.send(session_id, &message).await {
                        Ok(()) => { let _ = reply.send(Ok(())); }
                        Err(NetworkError::Protocol(error)) => {
                            let _ = reply.send(Err(SessionError::new(
                                FailureKind::InvalidRequest, error.to_string(),
                            )));
                        }
                        Err(error) => {
                            let error = SessionError::from(error);
                            let _ = reply.send(Err(error.clone()));
                            break LoopExit::Failed(error);
                        }
                    }
                }
            },

            frame = frame_rx.recv() => {
                let frame = match frame {
                    Some(Ok(frame)) => frame,
                    Some(Err(NetworkError::StreamFinished)) | None => {
                        break LoopExit::Failed(SessionError::new(
                            FailureKind::Network,
                            "the remote device ended the connection",
                        ));
                    }
                    Some(Err(e)) => break LoopExit::Failed(e.into()),
                };
                if frame.header.session_id != session_id {
                    break LoopExit::Failed(SessionError::protocol(
                        "received a frame for a different session",
                    ));
                }
                last_received = Instant::now();
                match frame.message {
                    Message::Heartbeat(Heartbeat { seq, timestamp_micros }) => {
                        let response = Message::HeartbeatResponse(HeartbeatResponse {
                            seq,
                            echo_timestamp_micros: timestamp_micros,
                        });
                        if let Err(e) = writer.send(session_id, &response).await {
                            break LoopExit::Failed(e.into());
                        }
                    }
                    Message::HeartbeatResponse(HeartbeatResponse { seq, echo_timestamp_micros }) => {
                        // Only answers to heartbeats we actually sent count.
                        if seq != 0 && seq <= heartbeat_seq {
                            let rtt = monotonic_micros().saturating_sub(echo_timestamp_micros);
                            entry.with(|s| {
                                s.info.rtt.record(rtt);
                                s.info.heartbeats_acked += 1;
                            });
                        }
                    }
                    Message::Text(Text { seq, text }) => {
                        let fresh = entry.with(|s| {
                            if seq <= s.last_rx_text_seq {
                                return None;
                            }
                            s.last_rx_text_seq = seq;
                            s.info.texts_received += 1;
                            Some((s.info.peer_device_id, s.info.peer_name.clone()))
                        });
                        if let Some((peer_device_id, peer_name)) = fresh {
                            let _ = events.send(SessionEvent::Text {
                                local_id: entry.local_id,
                                session_id,
                                peer_device_id,
                                peer_name,
                                seq,
                                text,
                                received_at_unix_ms: unix_now_millis(),
                            });
                        }
                    }
                    Message::SessionClose(SessionClose { reason, message }) => {
                        break LoopExit::Peer(reason, message);
                    }
                    Message::Error(error) if error.fatal => {
                        break LoopExit::Failed(SessionError::from_peer(&error));
                    }
                    Message::Error(error) => {
                        tracing::warn!(code = %error.code, message = %error.message, "peer reported an error");
                        let _ = events.send(SessionEvent::Notice {
                            local_id: entry.local_id,
                            message: error.message,
                        });
                    }
                    Message::VideoRequest(request) => {
                        let supported = request.display != tsremote_protocol::message::VideoRequest::ALL_DISPLAYS
                            || entry.with(|state| state.peer_capabilities.contains(tsremote_protocol::Capabilities::HOST_DISPLAYS));
                        if incoming && permissions.contains(Permissions::VIEW_SCREEN) && supported {
                            entry.with(|s| s.video_active = true);
                            let _ = events.send(SessionEvent::VideoRequested {
                                local_id: entry.local_id,
                                request,
                            });
                        } else {
                            let refusal = Message::Error(ErrorMessage::non_fatal(
                                ErrorCode::PERMISSION_DENIED,
                                "this device does not allow you to view its screen",
                            ));
                            let stop = Message::VideoStop(VideoStop {});
                            if writer.send(session_id, &refusal).await.is_err()
                                || writer.send(session_id, &stop).await.is_err()
                            {
                                break LoopExit::Failed(SessionError::new(
                                    FailureKind::Network,
                                    "the connection was lost",
                                ));
                            }
                        }
                    }
                    // Only the device that views a screen is told about it.
                    Message::ScreenInfo(info) => {
                        if !incoming {
                            let _ = events.send(SessionEvent::ScreenInfo {
                                local_id: entry.local_id,
                                info,
                            });
                        }
                    }
                    Message::VideoStop(_) => {
                        entry.with(|s| s.video_active = false);
                        let _ = events.send(SessionEvent::VideoStopped { local_id: entry.local_id });
                    }
                    Message::DesktopConfigure(request) => {
                        let authorized = incoming
                            && permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT)
                            && entry.with(|s| s.video_active
                                && s.peer_capabilities.contains(tsremote_protocol::Capabilities::DESKTOP_SETTINGS));
                        if authorized {
                            let _ = events.send(SessionEvent::DesktopConfigure {
                                local_id: entry.local_id, request,
                            });
                        } else {
                            let refusal = Message::Error(ErrorMessage::non_fatal(
                                ErrorCode::PERMISSION_DENIED,
                                "请先打开远控画面，并确认被控端已授予画面与键鼠控制权限。",
                            ));
                            if let Err(e) = writer.send(session_id, &refusal).await {
                                break LoopExit::Failed(e.into());
                            }
                        }
                    }
                    Message::DesktopState(state) => {
                        if !incoming && entry.with(|s| s.peer_capabilities.contains(tsremote_protocol::Capabilities::DESKTOP_SETTINGS)) {
                            let _ = events.send(SessionEvent::DesktopState { local_id: entry.local_id, state });
                        }
                    }
                    Message::SecurityConfigure(request) => {
                        let authorized = incoming
                            && permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT)
                            && entry.with(|s| s.video_active
                                && s.peer_capabilities.contains(tsremote_protocol::Capabilities::REMOTE_SECURITY));
                        if authorized {
                            let _ = events.send(SessionEvent::SecurityConfigure { local_id: entry.local_id, request });
                        } else {
                            let refusal = Message::Error(ErrorMessage::non_fatal(
                                ErrorCode::PERMISSION_DENIED,
                                "请先打开远控画面，并确认被控端已授予画面与键鼠控制权限。",
                            ));
                            if let Err(e) = writer.send(session_id, &refusal).await {
                                break LoopExit::Failed(e.into());
                            }
                        }
                    }
                    Message::SecurityState(state) => {
                        if !incoming && entry.with(|s| s.peer_capabilities.contains(tsremote_protocol::Capabilities::REMOTE_SECURITY)) {
                            let _ = events.send(SessionEvent::SecurityState { local_id: entry.local_id, state });
                        }
                    }
                    Message::HostDevicesConfigure(request) => {
                        let authorized = incoming
                            && permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT | Permissions::AUDIO)
                            && entry.with(|s| s.video_active && s.peer_capabilities.contains(tsremote_protocol::Capabilities::HOST_DEVICES));
                        if authorized {
                            let _ = events.send(SessionEvent::HostDevicesConfigure { local_id: entry.local_id, request });
                        } else {
                            let refusal = Message::Error(ErrorMessage::non_fatal(ErrorCode::PERMISSION_DENIED, "请先打开远控画面，并确认被控端已授予画面、键鼠和声音权限。"));
                            if let Err(e) = writer.send(session_id, &refusal).await { break LoopExit::Failed(e.into()); }
                        }
                    }
                    Message::HostDevicesState(state) => {
                        if !incoming && entry.with(|s| s.peer_capabilities.contains(tsremote_protocol::Capabilities::HOST_DEVICES)) {
                            let _ = events.send(SessionEvent::HostDevicesState { local_id: entry.local_id, state });
                        }
                    }
                    Message::HostDisplayConfigure(request) => {
                        let authorized = incoming
                            && permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT)
                            && entry.with(|s| s.video_active && s.peer_capabilities.contains(tsremote_protocol::Capabilities::HOST_DISPLAYS));
                        if authorized {
                            let _ = events.send(SessionEvent::HostDisplayConfigure { local_id: entry.local_id, request });
                        } else {
                            let refusal = Message::Error(ErrorMessage::non_fatal(ErrorCode::PERMISSION_DENIED, "请先打开远控画面，并确认画面和键鼠权限。"));
                            if let Err(e) = writer.send(session_id, &refusal).await { break LoopExit::Failed(e.into()); }
                        }
                    }
                    Message::HostDisplayState(state) => {
                        if !incoming && entry.with(|s| s.peer_capabilities.contains(tsremote_protocol::Capabilities::HOST_DISPLAYS)) {
                            let _ = events.send(SessionEvent::HostDisplayState { local_id: entry.local_id, state });
                        }
                    }
                    Message::VirtualDisplayInstall => {
                        let authorized = virtual_display_install_authorized(
                            incoming, permissions, entry.with(|state| state.video_active),
                            entry.with(|state| state.peer_capabilities),
                        );
                        if authorized {
                            let _ = events.send(SessionEvent::VirtualDisplayInstall { local_id: entry.local_id });
                        } else if entry.with(|state| state.peer_capabilities.contains(tsremote_protocol::Capabilities::VIRTUAL_DISPLAY_INSTALL)) {
                            let result = tsremote_protocol::message::VirtualDisplayInstallResult {
                                ok: false, reason: "请先打开远控画面，并确认已授予画面和键鼠控制权限。".into(),
                            };
                            if let Err(error) = writer.send(session_id, &Message::VirtualDisplayInstallResult(result)).await {
                                break LoopExit::Failed(error.into());
                            }
                        }
                    }
                    Message::VirtualDisplayInstallResult(result) => {
                        if !incoming && entry.with(|state| state.peer_capabilities.contains(tsremote_protocol::Capabilities::VIRTUAL_DISPLAY_INSTALL)) {
                            let _ = events.send(SessionEvent::VirtualDisplayInstallResult { local_id: entry.local_id, result });
                        }
                    }
                    Message::AudioRequest(AudioRequest { enabled }) => {
                        if incoming && permissions.contains(Permissions::AUDIO) {
                            let _ = events.send(SessionEvent::AudioRequested {
                                local_id: entry.local_id,
                                enabled,
                            });
                        } else if enabled {
                            let refusal = Message::Error(ErrorMessage::non_fatal(
                                ErrorCode::PERMISSION_DENIED,
                                "this device does not allow you to hear its sound",
                            ));
                            if let Err(e) = writer.send(session_id, &refusal).await {
                                break LoopExit::Failed(e.into());
                            }
                        }
                    }
                    Message::MicrophoneConfigure(command) => {
                        let authorized = incoming
                            && permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT | Permissions::AUDIO)
                            && entry.with(|state| state.video_active && state.peer_capabilities.contains(tsremote_protocol::Capabilities::MICROPHONE));
                        if authorized {
                            let _ = events.send(SessionEvent::MicrophoneConfigure { local_id: entry.local_id, command });
                        } else {
                            let state = tsremote_protocol::message::MicrophoneState { error: Some("麦克风隧道需要当前远控画面及画面、键鼠、声音权限。".into()), ..Default::default() };
                            if let Err(error) = writer.send(session_id, &Message::MicrophoneState(state)).await {
                                break LoopExit::Failed(error.into());
                            }
                        }
                    }
                    Message::MicrophoneState(state) => {
                        if !incoming && entry.with(|state| state.peer_capabilities.contains(tsremote_protocol::Capabilities::MICROPHONE)) {
                            let _ = events.send(SessionEvent::MicrophoneState { local_id: entry.local_id, state });
                        }
                    }
                    Message::Clipboard(ClipboardData { text }) => {
                        // From the device this one connected to, or from a
                        // device that may use the clipboard here. Anything
                        // else is dropped silently, like input.
                        if !incoming || permissions.contains(Permissions::CLIPBOARD) {
                            let _ = events.send(SessionEvent::Clipboard {
                                local_id: entry.local_id,
                                from_controller: incoming,
                                text,
                            });
                        }
                    }
                    Message::InputEvents(InputEvents { events: input }) => {
                        // Input from a device without the permission is dropped
                        // silently: it may simply not know yet.
                        if incoming && permissions.contains(Permissions::CONTROL_INPUT) {
                            let _ = events.send(SessionEvent::Input {
                                local_id: entry.local_id,
                                events: input,
                            });
                        }
                    }
                    other => {
                        break LoopExit::Failed(SessionError::protocol(format!(
                            "{} is not valid inside a session",
                            other.name()
                        )));
                    }
                }
            },

            Some(_sequence) = probe_rx.recv() => {
                entry.with(|s| s.info.probes_acked += 1);
            },

            _ = ticker.tick() => {
                if last_received.elapsed() > heartbeat_timeout {
                    break LoopExit::Failed(SessionError::new(
                        FailureKind::Timeout,
                        format!(
                            "no answer from the remote device for {} ms",
                            last_received.elapsed().as_millis()
                        ),
                    ));
                }
                heartbeat_seq += 1;
                let heartbeat = Message::Heartbeat(Heartbeat {
                    seq: heartbeat_seq,
                    timestamp_micros: monotonic_micros(),
                });
                if let Err(e) = writer.send(session_id, &heartbeat).await {
                    break LoopExit::Failed(e.into());
                }
                let probe_sent = connection.max_datagram_size().is_some() && {
                    probe_seq = probe_seq.wrapping_add(1);
                    let probe = Datagram::probe(probe_seq, monotonic_micros(), PROBE_SIZE);
                    connection.send_datagram(&probe).is_ok()
                };
                let quic_rtt = connection.rtt().as_micros() as u64;
                entry.with(|s| {
                    s.info.heartbeats_sent += 1;
                    s.info.quic_rtt_micros = quic_rtt;
                    if probe_sent {
                        s.info.probes_sent += 1;
                    }
                });
                publish(entry, events);
            },
        }
    };

    entry.with(|s| {
        s.video_active = false;
        s.video_out = None;
        s.audio_out = None;
        s.microphone_out = None;
        s.link = None;
    });
    let _ = events.send(SessionEvent::VideoStopped {
        local_id: entry.local_id,
    });

    match &exit {
        LoopExit::Local(reason) => {
            writer.finish(FLUSH_TIMEOUT).await;
            let code = match *reason {
                CloseReason::SHUTDOWN => close_code::SHUTDOWN,
                CloseReason::REVOKED => close_code::UNAUTHORIZED,
                CloseReason::REPLACED => close_code::REPLACED,
                _ => close_code::NORMAL,
            };
            connection.close(code, reason.name());
        }
        LoopExit::Peer(..) => connection.close(close_code::NORMAL, "closed by peer"),
        LoopExit::Failed(error) => match error.kind {
            FailureKind::Protocol => {
                let report = Message::Error(ErrorMessage::fatal(
                    ErrorCode::PROTOCOL_VIOLATION,
                    error.message.clone(),
                ));
                let _ = writer.send(session_id, &report).await;
                writer.finish(FLUSH_TIMEOUT).await;
                connection.close(close_code::PROTOCOL_ERROR, "protocol violation");
            }
            FailureKind::Timeout => connection.close(close_code::TIMEOUT, "heartbeat timeout"),
            _ => connection.close(close_code::NORMAL, "session ended"),
        },
    }
    exit
}
