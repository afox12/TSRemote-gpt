//! Sending a file through the service to the device of a session.
//!
//! The file is read by the caller's process - with the caller's rights, not
//! the service's - and handed to the service in pieces over a control pipe
//! connection of its own, so that a slow transfer never holds up anything
//! else the caller does.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tsremote_protocol::limits::MAX_FILE_CHUNK;
use tsremote_protocol::message::is_safe_file_name;

use crate::ControlClient;
use crate::client::ClientError;
use crate::control::{IpcError, Request, Response};

/// Time allowed for the service to take one piece. It waits for the network.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(120);
/// Time allowed for the remote device to confirm the complete file.
const FINISH_TIMEOUT: Duration = Duration::from_secs(180);

fn invalid(message: impl Into<String>) -> ClientError {
    ClientError::Service(IpcError::invalid(message))
}

/// Sends the file at `path` to the device of session `local_id`.
///
/// `progress` is called with the bytes sent so far and the size of the file.
/// Setting `cancel` aborts the transfer; the remote device then discards
/// what it received. Returns what the remote device answered (where it
/// saved the file).
pub async fn send_file(
    pipe_name: &str,
    local_id: u64,
    path: &Path,
    mut progress: impl FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<String, ClientError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid(format!("{} has no usable file name", path.display())))?
        .to_owned();
    if !is_safe_file_name(&name) {
        return Err(invalid(format!(
            "\"{name}\" cannot be used as a file name on the other device"
        )));
    }
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| invalid(format!("cannot open {}: {e}", path.display())))?;
    let metadata = file
        .metadata()
        .await
        .map_err(|e| invalid(format!("cannot read {}: {e}", path.display())))?;
    if !metadata.is_file() {
        return Err(invalid(format!("{} is not a file", path.display())));
    }
    let size = metadata.len();

    let client = ControlClient::connect(pipe_name, Duration::from_secs(5)).await?;
    let begin = Request::FileBegin {
        local_id,
        name,
        size,
    };
    client.call(begin, CHUNK_TIMEOUT).await?;

    let mut sent = 0u64;
    progress(sent, size);
    let mut buffer = vec![0u8; MAX_FILE_CHUNK];
    while sent < size {
        if cancel.load(Ordering::SeqCst) {
            // Closing the connection makes the service abandon the transfer.
            return Err(invalid("cancelled"));
        }
        let want = (size - sent).min(MAX_FILE_CHUNK as u64) as usize;
        let mut filled = 0;
        while filled < want {
            let read = file
                .read(&mut buffer[filled..want])
                .await
                .map_err(|e| invalid(format!("cannot read {}: {e}", path.display())))?;
            if read == 0 {
                return Err(invalid(format!(
                    "{} became shorter while it was being sent",
                    path.display()
                )));
            }
            filled += read;
        }
        let data = Request::FileData {
            data: buffer[..filled].to_vec(),
        };
        client.call(data, CHUNK_TIMEOUT).await?;
        sent += filled as u64;
        progress(sent, size);
    }
    match client.call(Request::FileEnd, FINISH_TIMEOUT).await? {
        Response::FileSaved { message } => Ok(message),
        other => Err(ClientError::Unexpected(format!("{other:?}"))),
    }
}
