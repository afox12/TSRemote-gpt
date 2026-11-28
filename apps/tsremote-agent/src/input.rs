//! Input stays on one OS thread so it can follow the UAC input desktop.

use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tsremote_input::{DesktopRect, InputInjector};
use tsremote_ipc::agent::AgentMessage;
use tsremote_platform::desktop::InputDesktop;
use tsremote_protocol::input::InputEvent;

enum Order {
    Events(u64, Vec<InputEvent>, Option<DesktopRect>),
    Release,
}

pub(crate) struct InputWorker {
    sender: Option<SyncSender<Order>>,
    thread: Option<std::thread::JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

impl InputWorker {
    pub(crate) fn spawn(notices: UnboundedSender<AgentMessage>) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(128);
        let stopping = Arc::new(AtomicBool::new(false));
        let generation = Arc::new(AtomicU64::new(0));
        let worker_stopping = stopping.clone();
        let worker_generation = generation.clone();
        let thread = std::thread::Builder::new().name("tsremote-input".into()).spawn(move || {
            let mut desktop = InputDesktop::default();
            let mut input = InputInjector::default();
            let mut reports = super::InputNotices::default();
            let mut desktop_blocked = false;
            let mut attached_once = false;
            loop {
                let order = receiver.recv_timeout(Duration::from_millis(100));
                // Disconnect or overflow must discard queued typing immediately.
                if worker_stopping.load(Ordering::Acquire) { break; }
                if desktop.has_changed().unwrap_or(true) {
                    if attached_once { worker_generation.fetch_add(1, Ordering::AcqRel); }
                    reports.report(input.release_all(), &notices);
                    if desktop.attach_current().is_err() {
                        if !desktop_blocked {
                            let _ = notices.send(AgentMessage::InputStatus { blocked: true, reason: Some("无法访问当前输入桌面。远程操作 UAC 需要在被控端安装 Windows 服务。".into()) });
                            desktop_blocked = true;
                        }
                        match order {
                            Err(RecvTimeoutError::Disconnected) => break,
                            _ => continue,
                        }
                    }
                    reports.report(input.release_all(), &notices);
                    attached_once = true;
                }
                if desktop_blocked {
                    desktop_blocked = false;
                    let _ = notices.send(AgentMessage::InputStatus { blocked: false, reason: None });
                }
                match order {
                    Ok(Order::Events(epoch, events, display)) if epoch == worker_generation.load(Ordering::Acquire) => reports.report(input.inject(&events, display), &notices),
                    Ok(Order::Events(..)) => {}
                    Ok(Order::Release) => reports.report(input.release_all(), &notices),
                    Err(RecvTimeoutError::Timeout) => {
                        if let Some(report) = input.retry_release() { reports.report(report, &notices); }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            let _ = desktop.attach_current();
            reports.report(input.release_all(), &notices);
        })?;
        Ok(Self {
            sender: Some(sender),
            thread: Some(thread),
            stopping,
            generation,
        })
    }

    pub(crate) fn inject(
        &self,
        events: Vec<InputEvent>,
        display: Option<DesktopRect>,
    ) -> anyhow::Result<()> {
        self.send(Order::Events(
            self.generation.load(Ordering::Acquire),
            events,
            display,
        ))
    }

    pub(crate) fn release(&self) -> anyhow::Result<()> {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.send(Order::Release)
    }

    fn send(&self, order: Order) -> anyhow::Result<()> {
        if !self.stopping.load(Ordering::Acquire)
            && self
                .sender
                .as_ref()
                .expect("worker exists")
                .try_send(order)
                .is_ok()
        {
            return Ok(());
        }
        // Fail closed before returning to the caller: it may take time to
        // unwind the desktop session and drop this worker. The queued tail
        // must already be obsolete while that cleanup is in progress.
        self.stopping.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        anyhow::bail!(
            "input worker stopped or its bounded queue is full; ending control to release held keys"
        )
    }
}

impl Drop for InputWorker {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_overflow_invalidates_pending_input_before_worker_teardown() {
        let (sender, receiver) = mpsc::sync_channel(1);
        // No OS thread or injected input: hold the receiver so the queue
        // deterministically fills before the failure is handled.
        let worker = InputWorker {
            sender: Some(sender),
            thread: None,
            stopping: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(0)),
        };
        let key = vec![InputEvent::Key {
            vk: 0x41,
            down: true,
        }];
        worker.inject(key.clone(), None).unwrap();
        assert!(worker.inject(key.clone(), None).is_err());
        assert!(worker.stopping.load(Ordering::Acquire));
        let Order::Events(queued_generation, _, _) = receiver.try_recv().unwrap() else {
            panic!("expected the original queued input");
        };
        assert_ne!(queued_generation, worker.generation.load(Ordering::Acquire));
        assert!(
            worker.inject(key, None).is_err(),
            "draining the queue must not re-arm a failed worker"
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
}
