//! RequestEncryptedAppTicket 待回调表: hAsyncCall -> appid, 带 TTL 与容量上限.
//!
//! 文件名避开 .gitignore 的 `*eticket*` (票据数据) 规则.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use stt_core::AppId;

const MAX_PENDING: usize = 64;
const PENDING_TTL: Duration = Duration::from_secs(300);

#[derive(Debug)]
struct PendingTicketStore {
    entries: HashMap<u64, (AppId, Instant)>,
    max_entries: usize,
    ttl: Duration,
}

impl PendingTicketStore {
    fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries,
            ttl,
        }
    }

    fn prune(&mut self, now: Instant) {
        let ttl = self.ttl;
        self.entries
            .retain(|_, (_, recorded)| now.duration_since(*recorded) <= ttl);
    }

    fn record(&mut self, call: u64, app_id: AppId, now: Instant) {
        if call == 0 || app_id == 0 {
            return;
        }
        self.prune(now);
        if !self.entries.contains_key(&call) && self.entries.len() >= self.max_entries {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, recorded))| *recorded)
                .map(|(call, _)| *call)
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(call, (app_id, now));
    }

    fn take(&mut self, call: u64, now: Instant) -> Option<AppId> {
        self.prune(now);
        self.entries.remove(&call).map(|(app_id, _)| app_id)
    }
}

fn global_store() -> &'static Mutex<PendingTicketStore> {
    static STORE: OnceLock<Mutex<PendingTicketStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(PendingTicketStore::new(MAX_PENDING, PENDING_TTL)))
}

/// 记一次 RequestEncryptedAppTicket 的 hAsyncCall.
pub fn record_pending_encrypted_ticket(call: u64, app_id: AppId) {
    global_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .record(call, app_id, Instant::now());
}

/// 取走 hAsyncCall 对应的 appid; 没有或过期返回 None.
pub fn take_pending_encrypted_ticket(call: u64) -> Option<AppId> {
    global_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take(call, Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_then_take_returns_app_id_once() {
        let mut store = PendingTicketStore::new(4, Duration::from_secs(10));
        let now = Instant::now();
        store.record(0x1234, 100, now);
        assert_eq!(store.take(0x1234, now), Some(100));
        assert_eq!(store.take(0x1234, now), None);
    }

    #[test]
    fn expired_entries_are_pruned() {
        let mut store = PendingTicketStore::new(4, Duration::from_secs(10));
        let now = Instant::now();
        store.record(1, 100, now);
        let later = now + Duration::from_secs(11);
        assert_eq!(store.take(1, later), None);
        store.record(1, 100, now);
        store.record(2, 200, later);
        assert_eq!(store.take(2, later), Some(200));
        assert_eq!(store.take(1, later), None);
    }

    #[test]
    fn capacity_drops_oldest_entry() {
        let mut store = PendingTicketStore::new(2, Duration::from_secs(60));
        let now = Instant::now();
        store.record(1, 100, now);
        store.record(2, 200, now + Duration::from_millis(1));
        store.record(3, 300, now + Duration::from_millis(2));
        let later = now + Duration::from_millis(3);
        assert_eq!(store.take(1, later), None);
        assert_eq!(store.take(2, later), Some(200));
        assert_eq!(store.take(3, later), Some(300));
    }

    #[test]
    fn ignores_invalid_call_or_app_id() {
        let mut store = PendingTicketStore::new(4, Duration::from_secs(10));
        let now = Instant::now();
        store.record(0, 100, now);
        store.record(1, 0, now);
        assert_eq!(store.take(0, now), None);
        assert_eq!(store.take(1, now), None);
    }
}
