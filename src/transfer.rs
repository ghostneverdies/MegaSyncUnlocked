use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferItem {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub size: u64,
    pub done: u64,
    pub state: &'static str,
    pub error: Option<String>,
    pub started_utc: String,
    pub finished_utc: Option<String>,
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

    pub fn begin(&mut self, rel_path: &str, size: u64) -> i64 {
        self.next_id += 1;
        let id = self.next_id;
        self.items.push(TransferItem {
            id,
            name: rel_path.rsplit(['/', '\\']).next().unwrap_or(rel_path).to_string(),
            path: rel_path.to_string(),
            size,
            done: 0,
            state: "active",
            error: None,
            started_utc: iso_now(),
            finished_utc: None,
        });
        id
    }

    pub fn add_bytes(&mut self, id: i64, bytes: u64) -> bool {
        if let Some(item) = self.items.iter_mut().find(|t| t.id == id && t.state == "active") {
            item.done += bytes;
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
            item.done = item.size * 2;
            item.state = "done";
            item.finished_utc = Some(iso_now());
            self.trim();
        }
    }

    pub fn fail(&mut self, id: i64, error: &str) {
        if let Some(item) = self.items.iter_mut().find(|t| t.id == id) {
            item.state = "failed";
            item.error = Some(error.to_string());
            item.finished_utc = Some(iso_now());
            self.trim();
        }
    }

    fn trim(&mut self) {
        let mut finished: Vec<TransferItem> = self
            .items
            .iter()
            .filter(|t| t.state != "active")
            .cloned()
            .collect();
        finished.sort_by(|a, b| b.finished_utc.cmp(&a.finished_utc));
        finished.truncate(120);
        let mut active: Vec<TransferItem> = self
            .items
            .iter()
            .filter(|t| t.state == "active")
            .cloned()
            .collect();
        active.extend(finished);
        self.items = active;
    }

    pub fn snapshot(&self) -> Vec<TransferItem> {
        let mut active: Vec<TransferItem> = self
            .items
            .iter()
            .filter(|t| t.state == "active")
            .cloned()
            .collect();
        let mut finished: Vec<TransferItem> = self
            .items
            .iter()
            .filter(|t| t.state != "active")
            .cloned()
            .collect();
        finished.sort_by(|a, b| b.finished_utc.cmp(&a.finished_utc));
        active.extend(finished);
        active.truncate(100);
        active
    }

    pub fn active_count(&self) -> usize {
        self.items.iter().filter(|t| t.state == "active").count()
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.last_raise = None;
    }
}

pub type SharedTransfers = std::sync::Arc<Mutex<TransferTracker>>;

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
        let id = t.begin("dir/a.txt", 100);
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
        let id = t.begin("a", 5);
        t.fail(id, "boom");
        assert!(!t.add_bytes(id, 3));
        assert_eq!(t.snapshot()[0].done, 0);
    }
}
