//! Files the user sends to another device, and their progress.
//!
//! Files are sent one after another by a worker task; each uses a control
//! pipe connection of its own, so the remote screen stays responsive.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::mpsc;

/// Finished transfers kept in the list.
const KEEP_FINISHED: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferState {
    Waiting,
    Sending,
    /// The remote device saved the file; the text says where.
    Done(String),
    Failed(String),
}

impl TransferState {
    pub fn is_finished(&self) -> bool {
        matches!(self, TransferState::Done(_) | TransferState::Failed(_))
    }
}

/// One file on its way to another device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub id: u64,
    pub name: String,
    pub size: u64,
    pub sent: u64,
    pub state: TransferState,
}

struct Entry {
    transfer: Transfer,
    cancel: Arc<AtomicBool>,
}

/// Work for the task that sends the files.
pub struct Job {
    id: u64,
    local_id: u64,
    path: PathBuf,
    cancel: Arc<AtomicBool>,
}

type Repaint = Arc<dyn Fn() + Send + Sync>;

/// The list of transfers, shared between the window and the worker.
#[derive(Clone)]
pub struct Transfers {
    list: Arc<Mutex<Vec<Entry>>>,
    jobs: mpsc::UnboundedSender<Job>,
    next_id: Arc<AtomicU64>,
    repaint: Repaint,
}

impl Transfers {
    /// Creates the list and the queue its worker has to serve.
    pub fn new(repaint: Repaint) -> (Self, mpsc::UnboundedReceiver<Job>) {
        let (jobs, queue) = mpsc::unbounded_channel();
        let transfers = Self {
            list: Arc::new(Mutex::new(Vec::new())),
            jobs,
            next_id: Arc::new(AtomicU64::new(1)),
            repaint,
        };
        (transfers, queue)
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Entry>> {
        self.list
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn update(&self, id: u64, change: impl FnOnce(&mut Transfer)) {
        if let Some(entry) = self.lock().iter_mut().find(|e| e.transfer.id == id) {
            change(&mut entry.transfer);
        }
        (self.repaint)();
    }

    /// Queues files for the device of a session.
    pub fn enqueue(&self, local_id: u64, paths: Vec<PathBuf>) {
        for path in paths {
            let id = self.next_id.fetch_add(1, Ordering::SeqCst);
            let cancel = Arc::new(AtomicBool::new(false));
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let mut list = self.lock();
            list.push(Entry {
                transfer: Transfer {
                    id,
                    name,
                    size: 0,
                    sent: 0,
                    state: TransferState::Waiting,
                },
                cancel: cancel.clone(),
            });
            // Forget the oldest finished ones.
            while list
                .iter()
                .filter(|e| e.transfer.state.is_finished())
                .count()
                > KEEP_FINISHED
            {
                if let Some(index) = list.iter().position(|e| e.transfer.state.is_finished()) {
                    list.remove(index);
                }
            }
            drop(list);
            let _ = self.jobs.send(Job {
                id,
                local_id,
                path,
                cancel,
            });
        }
        (self.repaint)();
    }

    /// Lets the user choose files and queues them. Returns at once; the
    /// dialog lives on a thread of its own.
    pub fn pick(&self, local_id: u64, title: String) {
        let transfers = self.clone();
        let _ = std::thread::Builder::new()
            .name("tsremote-file-dialog".into())
            .spawn(move || {
                let paths = tsremote_platform::shell::pick_files(&title);
                if !paths.is_empty() {
                    transfers.enqueue(local_id, paths);
                }
            });
    }

    /// Stops a transfer that is waiting or under way.
    pub fn cancel(&self, id: u64) {
        if let Some(entry) = self.lock().iter().find(|e| e.transfer.id == id) {
            entry.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Removes the finished transfers from the list.
    pub fn clear_finished(&self) {
        self.lock().retain(|e| !e.transfer.state.is_finished());
    }

    pub fn snapshot(&self) -> Vec<Transfer> {
        self.lock().iter().map(|e| e.transfer.clone()).collect()
    }
}

/// Sends the queued files, one at a time, until the list is dropped.
pub async fn worker(pipe: String, transfers: Transfers, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some(job) = jobs.recv().await {
        let Job {
            id,
            local_id,
            path,
            cancel,
        } = job;
        if cancel.load(Ordering::SeqCst) {
            transfers.update(id, |t| t.state = TransferState::Failed("cancelled".into()));
            continue;
        }
        transfers.update(id, |t| t.state = TransferState::Sending);
        let mut last_step = u64::MAX;
        let progress = |sent: u64, size: u64| {
            // The window is told about every per cent, not about every piece.
            let step = (sent * 100).checked_div(size).unwrap_or(0);
            if let Some(entry) = transfers.lock().iter_mut().find(|e| e.transfer.id == id) {
                entry.transfer.sent = sent;
                entry.transfer.size = size;
            }
            if step != last_step {
                last_step = step;
                (transfers.repaint)();
            }
        };
        let result =
            tsremote_ipc::transfer::send_file(&pipe, local_id, &path, progress, &cancel).await;
        transfers.update(id, |t| {
            t.state = match result {
                Ok(answer) => {
                    t.sent = t.size;
                    TransferState::Done(answer)
                }
                Err(e) => TransferState::Failed(match e {
                    tsremote_ipc::client::ClientError::Service(e) => e.message,
                    other => other.to_string(),
                }),
            };
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    async fn wait_until(
        transfers: &Transfers,
        done: impl Fn(&[Transfer]) -> bool,
    ) -> Vec<Transfer> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let list = transfers.snapshot();
            if done(&list) {
                return list;
            }
            assert!(Instant::now() < deadline, "timed out: {list:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The queue without a service: every way a transfer can fail before it
    /// starts is shown in the list, and the worker carries on.
    #[tokio::test]
    async fn failures_are_listed_and_do_not_stop_the_queue() {
        let (transfers, jobs) = Transfers::new(Arc::new(|| {}));
        // Nothing listens on this pipe.
        let pipe = format!(r"\\.\pipe\tsremote-test-no-service-{}", std::process::id());
        tokio::spawn(worker(pipe, transfers.clone(), jobs));

        let dir =
            std::env::temp_dir().join(format!("tsremote-gui-transfers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.txt");
        std::fs::write(&real, b"content").unwrap();

        transfers.enqueue(7, vec![dir.join("missing.bin"), dir.clone(), real.clone()]);
        let list = wait_until(&transfers, |list| {
            list.len() == 3 && list.iter().all(|t| t.state.is_finished())
        })
        .await;
        assert_eq!(list[0].name, "missing.bin");
        assert!(matches!(&list[0].state, TransferState::Failed(m) if m.contains("cannot open")));
        // A directory is not a file.
        assert!(
            matches!(&list[1].state, TransferState::Failed(_)),
            "{:?}",
            list[1]
        );
        // The file exists, but there is no service to send it through.
        assert!(
            matches!(&list[2].state, TransferState::Failed(m) if m.contains("not running")),
            "{:?}",
            list[2]
        );

        // A transfer cancelled while it waits never starts.
        transfers.clear_finished();
        assert!(transfers.snapshot().is_empty());
        let (blocked, mut held) = Transfers::new(Arc::new(|| {}));
        blocked.enqueue(7, vec![real]);
        let id = blocked.snapshot()[0].id;
        blocked.cancel(id);
        let job = held.recv().await.unwrap();
        assert!(job.cancel.load(Ordering::SeqCst));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
