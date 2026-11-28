//! Local windows that share a remote session's single video stream.

use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct Viewers {
    counts: HashMap<u64, usize>,
    listeners: HashMap<u64, usize>,
}

impl Viewers {
    /// Called once for a control pipe's first successful subscription.
    /// Quality changes on the same pipe replace that subscription.
    pub fn acquire(&mut self, local_id: u64) {
        *self.counts.entry(local_id).or_default() += 1;
    }

    /// Replace this pipe's audio preference, returning the shared stream's
    /// aggregate state. Repeated on/off requests never create extra owners.
    pub fn set_audio(&mut self, local_id: u64, previous: bool, enabled: bool) -> bool {
        if previous != enabled {
            if enabled {
                *self.listeners.entry(local_id).or_default() += 1;
            } else if let Some(count) = self.listeners.get_mut(&local_id) {
                *count -= 1;
                if *count == 0 {
                    self.listeners.remove(&local_id);
                }
            }
        }
        self.audio_enabled(local_id)
    }

    pub fn audio_enabled(&self, local_id: u64) -> bool {
        self.listeners.contains_key(&local_id)
    }

    /// Return whether the remote capture can stop after this pipe leaves.
    /// A client with no subscription cannot stop another window's stream.
    pub fn release(&mut self, local_id: u64, owned: bool) -> bool {
        if let Some(count) = self.counts.get_mut(&local_id) {
            if !owned {
                return false;
            }
            *count -= 1;
            if *count != 0 {
                return false;
            }
            self.counts.remove(&local_id);
            self.listeners.remove(&local_id);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_one_window_keeps_the_other_windows_stream() {
        let mut viewers = Viewers::default();
        viewers.acquire(11);
        viewers.acquire(11);
        viewers.acquire(22);
        assert!(!viewers.release(11, true));
        assert!(!viewers.release(11, false));
        assert!(viewers.release(22, true));
        assert!(viewers.release(11, true));
        assert!(viewers.counts.is_empty());
    }

    #[test]
    fn sound_remains_enabled_until_the_last_listening_window_mutes_or_leaves() {
        let mut viewers = Viewers::default();
        viewers.acquire(11);
        viewers.acquire(11);
        assert!(viewers.set_audio(11, false, true));
        assert!(viewers.set_audio(11, true, true));
        assert!(viewers.set_audio(11, false, true));
        assert!(viewers.set_audio(11, true, false));
        assert!(!viewers.release(11, true));
        assert!(viewers.audio_enabled(11));
        assert!(!viewers.set_audio(11, true, false));
        assert!(!viewers.set_audio(11, false, false));
        assert!(viewers.release(11, true));
        assert!(viewers.listeners.is_empty());
    }
}
