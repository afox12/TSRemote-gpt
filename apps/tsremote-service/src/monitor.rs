//! Background observers: session events and the network path of sessions.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use std::sync::atomic::Ordering;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;

use tsremote_ipc::agent::ServiceMessage;
use tsremote_ipc::control::Event;
use tsremote_session::SessionEvent;
use tsremote_tailscale::{ConnectionPath, TailscaleProvider};

use crate::state::{Shared, lock};

/// How often the path of active sessions is compared with Tailscale's view.
const PATH_POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Forwards session events to control clients and keeps derived state fresh.
pub(crate) async fn forward_session_events(
    shared: Arc<Shared>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut events = shared.manager.subscribe();
    loop {
        let event = tokio::select! {
            event = events.recv() => event,
            _ = shutdown.changed() => break,
        };
        match event {
            Ok(event) => {
                // Screen sharing and input are for the desktop agent. Input
                // in particular must never reach the clients of the control
                // pipe: it would reveal what the remote user types.
                let event = match event {
                    SessionEvent::VideoRequested { local_id, request } => {
                        if shared.agent_connected.load(Ordering::SeqCst) {
                            tracing::info!(
                                session = local_id,
                                ?request,
                                "screen sharing requested"
                            );
                            let previous =
                                lock(&shared.capture_target).replace((local_id, request));
                            if previous.is_some_and(|(id, _)| id != local_id)
                                && shared.audio_on.swap(false, Ordering::SeqCst)
                            {
                                let _ = shared.agent_cmd.send(ServiceMessage::StopAudio);
                            }
                            let _ = shared
                                .agent_cmd
                                .send(ServiceMessage::StartCapture { request });
                        } else {
                            tracing::warn!(
                                session = local_id,
                                "screen sharing requested but no desktop agent is connected"
                            );
                            let manager = shared.manager.clone();
                            tokio::spawn(async move {
                                let _ = manager.stop_video(local_id).await;
                            });
                        }
                        continue;
                    }
                    SessionEvent::VideoStopped { local_id } => {
                        let was_target = {
                            let mut target = lock(&shared.capture_target);
                            let matches = target.is_some_and(|(id, _)| id == local_id);
                            if matches {
                                *target = None;
                            }
                            matches
                        };
                        if was_target {
                            tracing::info!(session = local_id, "screen sharing ended");
                            let _ = shared.agent_cmd.send(ServiceMessage::StopCapture);
                            if shared.audio_on.swap(false, Ordering::SeqCst) {
                                let _ = shared.agent_cmd.send(ServiceMessage::StopAudio);
                            }
                        }
                        SessionEvent::VideoStopped { local_id }
                    }
                    SessionEvent::Input { local_id, events } => {
                        // Only the device that currently sees the screen may
                        // control it.
                        let viewing =
                            lock(&shared.capture_target).is_some_and(|(id, _)| id == local_id);
                        if viewing {
                            let _ = shared.agent_cmd.send(ServiceMessage::Input { events });
                        }
                        continue;
                    }
                    SessionEvent::AudioRequested { local_id, enabled } => {
                        // Sound accompanies the screen: only its viewer gets it.
                        let viewing =
                            lock(&shared.capture_target).is_some_and(|(id, _)| id == local_id);
                        if viewing && shared.audio_on.swap(enabled, Ordering::SeqCst) != enabled {
                            tracing::info!(session = local_id, enabled, "sound sharing");
                            let _ = shared.agent_cmd.send(if enabled {
                                ServiceMessage::StartAudio
                            } else {
                                ServiceMessage::StopAudio
                            });
                        }
                        continue;
                    }
                    SessionEvent::Clipboard {
                        local_id,
                        from_controller,
                        text,
                    } => {
                        if from_controller {
                            // Only the device that views the screen may
                            // change the clipboard of this desktop.
                            let viewing =
                                lock(&shared.capture_target).is_some_and(|(id, _)| id == local_id);
                            if viewing {
                                let _ =
                                    shared.agent_cmd.send(ServiceMessage::SetClipboard { text });
                            }
                        } else {
                            // For the client that views that device.
                            let _ = shared.clipboard_in.send((local_id, text.into()));
                        }
                        continue;
                    }
                    other => other,
                };
                match &event {
                    SessionEvent::Paired { .. } => shared.emit(Event::TrustChanged),
                    SessionEvent::Updated { session } if session.state.is_closed() => {
                        lock(&shared.session_paths).remove(&session.local_id);
                    }
                    _ => {}
                }
                // Pairing consumes the code, successful or locked out.
                if matches!(
                    event,
                    SessionEvent::Paired { .. } | SessionEvent::Rejected { .. }
                ) && !shared.pairing.is_active()
                {
                    shared.emit(Event::PairingChanged { active: false });
                }
                shared.emit(Event::Session(event));
                shared.refresh_activity();
            }
            Err(RecvError::Lagged(skipped)) => {
                tracing::debug!(skipped, "session events were skipped");
                shared.refresh_activity();
            }
            Err(RecvError::Closed) => break,
        }
    }
}

/// Watches which path Tailscale uses for the peers of active sessions and
/// reports changes (for example DERP → direct).
///
/// The path comes from the fields Tailscale reports for that purpose; it is
/// never derived from the address or from the fact that QUIC works.
pub(crate) async fn watch_paths(shared: Arc<Shared>, mut shutdown: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            () = tokio::time::sleep(PATH_POLL_INTERVAL) => {}
            _ = shutdown.changed() => break,
        }
        if shared.loopback() {
            continue;
        }
        let sessions: Vec<_> = shared
            .manager
            .sessions()
            .into_iter()
            .filter(|s| s.state.is_active() && s.tailscale_node_id.is_some())
            .collect();
        if sessions.is_empty() {
            lock(&shared.session_paths).clear();
            continue;
        }
        let Ok(snapshot) = shared.tailscale.status().await else {
            continue;
        };

        let mut current: HashMap<u64, ConnectionPath> = HashMap::new();
        let mut changes = Vec::new();
        {
            let mut known = lock(&shared.session_paths);
            for session in &sessions {
                let node = session.tailscale_node_id.as_deref().unwrap_or_default();
                let path = snapshot
                    .peer_by_stable_id(node)
                    .map(|d| d.path.clone())
                    .unwrap_or_default();
                let previous = known.get(&session.local_id).cloned();
                if previous.as_ref() != Some(&path)
                    && !(previous.is_none() && path == ConnectionPath::Unknown)
                {
                    changes.push((
                        session.local_id,
                        session.peer_name.clone(),
                        previous.unwrap_or_default(),
                        path.clone(),
                    ));
                }
                current.insert(session.local_id, path);
            }
            *known = current;
        }
        for (local_id, peer_name, old, new) in changes {
            tracing::info!(session = local_id, peer = %peer_name, from = %old, to = %new, "network path changed");
            shared.emit(Event::PathChanged {
                local_id,
                peer_name,
                old,
                new,
            });
        }
    }
}
