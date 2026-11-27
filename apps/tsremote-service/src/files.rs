//! Files that other devices send to this one.
//!
//! The service receives the bytes, but it must not write them itself: as a
//! Windows service it runs as LocalSystem, and the file belongs to the user
//! at the desktop. The desktop agent, which runs as that user, saves it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::{oneshot, watch};
use tsremote_ipc::agent::ServiceMessage;
use tsremote_session::{FileEvent, IncomingFile};

use crate::state::{Shared, lock};

/// Time the agent has to take one piece of a file.
const AGENT_SEND_LIMIT: Duration = Duration::from_secs(30);
/// Time the agent has to confirm a complete file.
const AGENT_SAVE_LIMIT: Duration = Duration::from_secs(60);

/// What the agent reported about a file: saved (with the place) or not.
pub(crate) type AgentVerdict = Result<String, String>;

async fn to_agent(shared: &Shared, message: ServiceMessage) -> Result<(), String> {
    match tokio::time::timeout(AGENT_SEND_LIMIT, shared.agent_data.send(message)).await {
        Ok(Ok(())) => Ok(()),
        _ => Err("the desktop of that device stopped responding".to_owned()),
    }
}

/// Passes one file to the agent and returns what to tell the sender.
async fn deliver(shared: &Shared, id: u64, file: &mut IncomingFile) -> AgentVerdict {
    if !shared.agent_connected.load(Ordering::SeqCst) {
        return Err(
            "nobody is logged on at that device, so there is no place to save the file".to_owned(),
        );
    }
    let (verdict_tx, mut verdict_rx) = oneshot::channel();
    lock(&shared.file_verdicts).insert(id, verdict_tx);
    let begin = ServiceMessage::FileBegin {
        id,
        name: file.name.clone(),
        size: file.size,
        from: file.peer_name.clone(),
    };
    to_agent(shared, begin).await?;

    loop {
        tokio::select! {
            // The agent gave up early (cannot create the file, disk full).
            verdict = &mut verdict_rx => {
                return verdict.unwrap_or_else(|_| Err("the desktop agent went away".to_owned()));
            }
            event = file.events.recv() => match event {
                Some(FileEvent::Data(data)) => {
                    to_agent(shared, ServiceMessage::FileData { id, data }).await?;
                }
                Some(FileEvent::End) => {
                    to_agent(shared, ServiceMessage::FileEnd { id }).await?;
                    break;
                }
                None => {
                    let _ = to_agent(shared, ServiceMessage::FileAbort { id }).await;
                    return Err("the transfer was cut short".to_owned());
                }
            },
        }
    }
    match tokio::time::timeout(AGENT_SAVE_LIMIT, verdict_rx).await {
        Ok(Ok(verdict)) => verdict,
        Ok(Err(_)) => Err("the desktop agent went away".to_owned()),
        Err(_) => Err("that device did not finish saving the file in time".to_owned()),
    }
}

/// Serves incoming files, one at a time, until the daemon stops.
pub(crate) async fn receive(shared: Arc<Shared>, mut shutdown: watch::Receiver<bool>) {
    let Some(mut files) = shared.manager.take_incoming_files() else {
        return;
    };
    let next_id = AtomicU64::new(1);
    loop {
        let mut file = tokio::select! {
            file = files.recv() => match file {
                Some(file) => file,
                None => break,
            },
            _ = shutdown.changed() => break,
        };
        let id = next_id.fetch_add(1, Ordering::SeqCst);
        tracing::info!(
            session = file.local_id,
            from = %file.peer_name,
            size = file.size,
            "receiving a file"
        );
        let verdict = deliver(&shared, id, &mut file).await;
        if lock(&shared.file_verdicts).remove(&id).is_some() {
            // The agent has not answered: make sure it does not keep a part.
            let _ = to_agent(&shared, ServiceMessage::FileAbort { id }).await;
        }
        match &verdict {
            Ok(_) => tracing::info!(session = file.local_id, "file saved"),
            Err(reason) => tracing::warn!(session = file.local_id, %reason, "file not saved"),
        }
        let _ = file.verdict.send(verdict);
    }
}
