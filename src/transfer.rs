#[cfg(test)]
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferItem {
    pub id: i64,
    pub file_id: i64,
    pub folder_id: i64,
    pub name: String,
    pub path: String,
    pub size: u64,
    pub done: u64,
    /// One of: `queued`, `active`, `done`, `failed`, `cancelled`.
    pub state: &'static str,
    pub error: Option<String>,
    pub started_utc: String,
    pub finished_utc: Option<String>,
    #[serde(skip)]
    cancelled: Arc<AtomicBool>,
}

impl TransferItem {
    fn is_running(&self) -> bool {
        self.state == "active" || self.state == "queued"
    }
}

pub struct TransferTracker {
    next_id: i64,
    items: Vec<TransferItem>,
    last_raise: Option<Instant>,
}

impl TransferTracker {
    pub fn new() -> Self {
        Self {
            next_id: 0,
            items: Vec::new(),
            last_raise: None,
        }
    }

    /// Registers an upload that is waiting for a free upload slot.
    pub fn queue(&mut self, file_id: i64, folder_id: i64, rel_path: &str, size: u64) -> i64 {
        self.next_id += 1;
        let id = self.next_id;
        self.items.push(TransferItem {
            id,
            file_id,
            folder_id,
            name: rel_path.rsplit(['/', '\\']).next().unwrap_or(rel_path).to_string(),
            path: rel_path.to_string(),
            size,
            done: 0,
            state: "queued",
            error: None,
            started_utc: iso_now(),
            finished_utc: None,
            cancelled: Arc::new(AtomicBool::new(false)),
        });
        id
    }

    /// Moves a queued upload into the active state once it has an upload slot.
    pub fn start(&mut self, id: i64) -> bool {
        if let Some(item) = self.items.iter_mut().find(|t| t.id == id && t.state == "queued") {
            item.state = "active";
            item.started_utc = iso_now();
            return true;
        }
        false
    }

    pub fn add_bytes(&mut self, id: i64, bytes: u64) -> bool {
        if let Some(item) = self.items.iter_mut().find(|t| t.id == id && t.state == "active") {
            item.done = item.done.saturating_add(bytes);
            return self.should_raise();
        }
        false
    }

    fn should_raise(&mut self) -> bool {
        let now = Instant::now();
        let due = self
            .last_raise
            .map(|last| now.duration_since(last).as_millis() >= 700)
            .unwrap_or(true);
        if due {
            self.last_raise = Some(now);
        }
        due
    }

    pub fn complete(&mut self, id: i64) {
        if let Some(item) = self.items.iter_mut().find(|t| t.id == id) {
            item.done = item.size.saturating_mul(2);
            item.state = "done";
            item.error = None;
            item.finished_utc = Some(iso_now());
            self.trim();
        }
    }

    pub fn fail(&mut self, id: i64, error: &str) {
        if let Some(item) = self.items.iter_mut().find(|t| t.id == id && t.is_running()) {
            item.state = "failed";
            item.error = Some(error.to_string());
            item.finished_utc = Some(iso_now());
            self.trim();
        }
    }

    /// Marks a queued or active transfer as cancelled and asks the upload (if running) to stop.
    /// Returns true when something was actually cancelled.
    pub fn cancel(&mut self, id: i64) -> bool {
        if let Some(item) = self.items.iter_mut().find(|t| t.id == id && t.is_running()) {
            item.cancelled.store(true, Ordering::SeqCst);
            item.state = "cancelled";
            item.error = None;
            item.finished_utc = Some(iso_now());
            self.trim();
            return true;
        }
        false
    }

    /// True once the user cancelled this transfer; the upload loop polls this to stop.
    pub fn is_cancelled(&self, id: i64) -> bool {
        self.items
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.cancelled.load(Ordering::SeqCst))
            .unwrap_or(false)
    }

    pub fn get(&self, id: i64) -> Option<TransferItem> {
        self.items.iter().find(|t| t.id == id).cloned()
    }

    fn trim(&mut self) {
        let mut finished: Vec<TransferItem> = self
            .items
            .iter()
            .filter(|t| !t.is_running())
            .cloned()
            .collect();
        finished.sort_by(|a, b| b.finished_utc.cmp(&a.finished_utc));
        finished.truncate(120);
        let mut running: Vec<TransferItem> = self
            .items
            .iter()
            .filter(|t| t.is_running())
            .cloned()
            .collect();
        running.extend(finished);
        self.items = running;
    }

    pub fn snapshot(&self) -> Vec<TransferItem> {
        let mut running: Vec<TransferItem> = self
            .items
            .iter()
            .filter(|t| t.is_running())
            .cloned()
            .collect();
        let mut finished: Vec<TransferItem> = self
            .items
            .iter()
            .filter(|t| !t.is_running())
            .cloned()
            .collect();
        finished.sort_by(|a, b| b.finished_utc.cmp(&a.finished_utc));
        running.extend(finished);
        running.truncate(100);
        running
    }

    /// Uploads in flight or waiting for a slot.
    pub fn active_count(&self) -> usize {
        self.items.iter().filter(|t| t.is_running()).count()
    }

    /// Drops finished items that no longer need to be shown. Called by "Clear finished".
    pub fn clear_finished(&mut self) {
        self.items.retain(|t| t.is_running());
        self.last_raise = None;
    }

    /// Cancels every queued/active transfer. Used when pausing sync so uploads stop immediately
    /// instead of continuing in the background.
    pub fn cancel_running(&mut self) -> usize {
        let mut n = 0usize;
        for item in &mut self.items {
            if item.is_running() {
                item.cancelled.store(true, Ordering::SeqCst);
                item.state = "cancelled";
                item.error = None;
                item.finished_utc = Some(iso_now());
                n += 1;
            }
        }
        if n > 0 {
            self.trim();
        }
        n
    }

    /// Number of failed/cancelled items, keyed by nothing in particular; used only by tests.
    #[cfg(test)]
    fn finished_ids(&self) -> HashMap<i64, &'static str> {
        self.items
            .iter()
            .filter(|t| !t.is_running())
            .map(|t| (t.id, t.state))
            .collect()
    }
}

pub type SharedTransfers = Arc<Mutex<TransferTracker>>;

fn iso_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).unwrap())
        .to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_accumulates_and_completes_at_double_size() {
        let mut t = TransferTracker::new();
        let id = t.queue(7, 1, "dir/a.txt", 100);
        assert_eq!(t.snapshot()[0].state, "queued");
        assert!(t.start(id));
        assert!(t.add_bytes(id, 10)); // first update always raises
        assert!(!t.add_bytes(id, 10)); // throttled within 700 ms
        assert_eq!(t.snapshot()[0].done, 20);
        t.complete(id);
        let item = &t.snapshot()[0];
        assert_eq!((item.state, item.done), ("done", 200));
        assert_eq!(t.active_count(), 0);
    }

    #[test]
    fn bytes_after_finish_are_ignored() {
        let mut t = TransferTracker::new();
        let id = t.queue(1, 1, "a", 5);
        t.start(id);
        t.fail(id, "boom");
        assert!(!t.add_bytes(id, 3));
        assert_eq!(t.snapshot()[0].done, 0);
    }

    #[test]
    fn queued_transfer_can_be_cancelled_before_it_starts() {
        let mut t = TransferTracker::new();
        let id = t.queue(1, 1, "a.bin", 10);
        assert_eq!(t.active_count(), 1);
        assert!(t.cancel(id));
        assert!(t.is_cancelled(id));
        assert!(!t.start(id), "a cancelled transfer must not start");
        assert_eq!(t.active_count(), 0);
        assert_eq!(t.finished_ids().get(&id), Some(&"cancelled"));
        assert!(!t.cancel(id), "cancelling twice is a no-op");
    }

    #[test]
    fn cancelling_an_active_transfer_signals_the_upload_and_failure_is_ignored_afterwards() {
        let mut t = TransferTracker::new();
        let id = t.queue(1, 1, "big.iso", 1000);
        t.start(id);
        assert!(t.add_bytes(id, 100));
        assert!(t.cancel(id));
        assert!(t.is_cancelled(id));
        // The aborted upload reports an error afterwards; it must not overwrite "cancelled".
        t.fail(id, "cancelled by user");
        let item = t.get(id).unwrap();
        assert_eq!(item.state, "cancelled");
        assert_eq!(item.error, None);
    }

    #[test]
    fn queued_and_active_count_as_running_and_clear_finished_keeps_them() {
        let mut t = TransferTracker::new();
        let a = t.queue(1, 1, "a", 1);
        let b = t.queue(2, 1, "b", 1);
        t.start(a);
        t.complete(a);
        assert_eq!(t.active_count(), 1);
        t.clear_finished();
        let ids: Vec<i64> = t.snapshot().iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![b]);
    }
}
