//! Temporary execution requests, owned and released by one dedicated thread.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, EXECUTION_STATE,
    SetThreadExecutionState,
};

use crate::{PlatformError, Result};

enum Command {
    Set(bool, mpsc::SyncSender<Result<()>>),
    Stop,
}

fn flags(enabled: bool) -> EXECUTION_STATE {
    if enabled {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
    } else {
        ES_CONTINUOUS
    }
}

fn set_request(enabled: bool) -> Result<()> {
    // SAFETY: no pointer parameters. Requests belong to this worker thread,
    // and ES_CONTINUOUS clears its own requests without changing power plans.
    let previous = unsafe { SetThreadExecutionState(flags(enabled)) };
    if previous.0 == 0 {
        Err(PlatformError::Win32 {
            context: "设置临时防休眠请求失败",
            source: windows::core::Error::from_thread(),
        })
    } else {
        Ok(())
    }
}

fn worker(receiver: mpsc::Receiver<Command>, mut apply: impl FnMut(bool) -> Result<()>) {
    while let Ok(command) = receiver.recv() {
        match command {
            Command::Set(enabled, reply) => {
                let _ = reply.send(apply(enabled));
            }
            Command::Stop => break,
        }
    }
    // Also runs on channel disconnection, so unwinding the owner releases it.
    let _ = apply(false);
}

/// Keeps system sleep and display blanking disabled while explicitly enabled.
/// Explicit sleep, lock and Windows power policy are never overridden.
pub struct SleepGuard {
    sender: mpsc::Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl SleepGuard {
    pub fn new() -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("tsremote-power-request".to_owned())
            .spawn(move || worker(receiver, set_request))?;
        Ok(Self {
            sender,
            thread: Some(thread),
        })
    }

    pub fn set_prevent_sleep(&self, enabled: bool) -> Result<()> {
        let (reply, receiver) = mpsc::sync_channel(1);
        self.sender
            .send(Command::Set(enabled, reply))
            .map_err(|_| PlatformError::InvalidArgument("防休眠线程已退出".to_owned()))?;
        receiver
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| PlatformError::Timeout("等待防休眠请求".to_owned()))?
    }
}

impl Drop for SleepGuard {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_thread_local_and_release_on_owner_disconnect() {
        let (sender, receiver) = mpsc::channel();
        let (observed, observations) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            worker(receiver, |enabled| {
                observed.send(enabled).unwrap();
                Ok(())
            })
        });
        let (reply, result) = mpsc::sync_channel(1);
        sender.send(Command::Set(true, reply)).unwrap();
        result.recv().unwrap().unwrap();
        drop(sender);
        thread.join().unwrap();
        assert_eq!(observations.into_iter().collect::<Vec<_>>(), [true, false]);
    }

    #[test]
    fn disabling_clears_only_our_continuous_request() {
        assert_eq!(flags(false), ES_CONTINUOUS);
        assert_eq!(
            flags(true),
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        );
    }
}
