//! 大厅请求的计时与回调归属. 建房和进房互斥, 搜索可独立进行.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::NO_CONNECTION;

const LOBBY_WAIT: Duration = Duration::from_secs(30);
const CREATE_MAX_ATTEMPTS: u8 = 3;
const MAX_RETIRED_CALLS: usize = 32;

pub(super) struct TimedCall {
    pub id: u64,
    deadline: Instant,
}

impl TimedCall {
    pub fn new(id: u64, now: Instant) -> Self {
        Self {
            id,
            deadline: now + LOBBY_WAIT,
        }
    }
}

pub(super) struct PendingCreate {
    deadline: Instant,
    next_check: Instant,
    attempts: u8,
    pub call: Option<u64>,
}

impl PendingCreate {
    pub fn new(now: Instant) -> Self {
        Self {
            deadline: now + LOBBY_WAIT,
            next_check: now,
            attempts: 0,
            call: None,
        }
    }

    pub fn poll(&mut self, now: Instant, online: impl FnOnce() -> bool) -> bool {
        if self.call.is_some() || now < self.next_check || now >= self.deadline {
            return false;
        }
        if !online() {
            self.next_check = now + Duration::from_millis(500);
            return false;
        }
        self.attempts += 1;
        true
    }

    pub fn retry(&mut self, now: Instant, ok: u8, io_failure: u8, result: i32) -> bool {
        // 仅明确未连接时重试. 超时或读取失败时, 服务器可能已经建房.
        if ok == 0
            || io_failure != 0
            || result != NO_CONNECTION
            || self.attempts >= CREATE_MAX_ATTEMPTS
            || now >= self.deadline
        {
            return false;
        }
        self.call = None;
        self.next_check = now + Duration::from_secs(2 * u64::from(self.attempts));
        true
    }

    pub fn offline_error(&self) -> String {
        let detail = if self.attempts == 0 {
            "等待联网超时"
        } else {
            "result=3"
        };
        format!("Steam 未连接到服务器 ({detail}). 请检查 Steam 在线状态和网络后重新建房")
    }
}

pub(super) enum PendingRoom {
    Create(PendingCreate),
    Join { lobby_id: u64, call: TimedCall },
}

impl PendingRoom {
    fn handle(&self) -> Option<u64> {
        match self {
            Self::Create(req) => req.call,
            Self::Join { call, .. } => Some(call.id),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReplyKind {
    Current,
    Retired,
}

#[derive(Default)]
pub(super) struct LobbyRequests {
    pub room: Option<PendingRoom>,
    pub search: Option<TimedCall>,
    retired: VecDeque<PendingRoom>,
    deferred_leave: Option<u64>,
}

impl LobbyRequests {
    pub fn room_timeout(&self, now: Instant) -> Option<String> {
        match self.room.as_ref()? {
            PendingRoom::Create(req) if now >= req.deadline => Some(if req.call.is_some() {
                "等待 Steam 建房结果超时, 请稍后再试".into()
            } else {
                req.offline_error()
            }),
            PendingRoom::Join { call, .. } if now >= call.deadline => {
                Some("加入房间超时, 请稍后重试".into())
            }
            _ => None,
        }
    }

    pub fn expire_search(&mut self, now: Instant) -> bool {
        self.search.take_if(|call| now >= call.deadline).is_some()
    }

    pub fn cancel_room(&mut self) -> Option<u64> {
        // 本地取消无法撤销已发出的调用. 留下句柄, 迟到的成功回调还需要退房.
        if let Some(room) = self.room.take().filter(|req| req.handle().is_some()) {
            if self.retired.len() == MAX_RETIRED_CALLS {
                self.retired.pop_front();
            }
            self.retired.push_back(room);
        }
        self.deferred_leave.take()
    }

    pub fn take_room(&mut self, handle: u64) -> Option<(PendingRoom, ReplyKind)> {
        if let Some(req) = self.room.take_if(|req| req.handle() == Some(handle)) {
            return Some((req, ReplyKind::Current));
        }
        let i = self
            .retired
            .iter()
            .position(|r| r.handle() == Some(handle))?;
        Some((self.retired.remove(i)?, ReplyKind::Retired))
    }

    pub fn should_leave_late(&mut self, lobby: u64, active: u64) -> bool {
        if lobby == 0 || lobby == active {
            return false;
        }
        // 正在重进同一房间, 先保留旧请求已确认的成员资格. 重试失败或取消时再退出.
        if matches!(self.room, Some(PendingRoom::Join { lobby_id, .. }) if lobby_id == lobby) {
            self.deferred_leave = Some(lobby);
            return false;
        }
        true
    }

    pub fn confirm_join(&mut self) {
        self.deferred_leave = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_waits_for_steam_then_retries_disconnected_result_only() {
        let now = Instant::now();
        let mut req = PendingCreate::new(now);
        assert!(!req.poll(now, || false));
        assert_eq!(req.attempts, 0);
        assert!(!req.poll(now, || panic!("too early")));
        let online = now + Duration::from_secs(1);
        assert!(req.poll(online, || true));
        req.call = Some(42);
        assert!(!req.poll(online + LOBBY_WAIT, || panic!("in flight")));
        for (ok, io, result) in [(1, 0, 1), (0, 0, 3), (1, 1, 3), (1, 0, 16), (1, 0, 25)] {
            assert!(!req.retry(online, ok, io, result));
            assert_eq!(req.call, Some(42));
        }
        assert!(req.retry(online, 1, 0, 3));
        assert!(!req.poll(online, || true));
        assert!(req.poll(online + Duration::from_secs(2), || true));
        assert_eq!(req.attempts, 2);
    }

    #[test]
    fn create_stops_after_attempt_limit() {
        let mut at = Instant::now();
        let mut req = PendingCreate::new(at);
        for attempt in 1..=CREATE_MAX_ATTEMPTS {
            assert!(req.poll(at, || true));
            req.call = Some(u64::from(attempt));
            assert_eq!(req.retry(at, 1, 0, 3), attempt < CREATE_MAX_ATTEMPTS);
            at = req.next_check;
        }
        assert!(req.offline_error().contains("result=3"));
    }

    #[test]
    fn offline_cancel_leaves_no_call_or_retry() {
        let now = Instant::now();
        let mut requests = LobbyRequests::default();
        let mut create = PendingCreate::new(now);
        assert!(!create.poll(now, || false));
        requests.room = Some(PendingRoom::Create(create));
        assert!(requests
            .room_timeout(now + LOBBY_WAIT)
            .unwrap()
            .contains("联网超时"));
        assert_eq!(requests.cancel_room(), None);
        assert!(requests.room.is_none() && requests.retired.is_empty());
    }

    #[test]
    fn late_create_cannot_replace_a_new_join() {
        let now = Instant::now();
        let mut create = PendingCreate::new(now);
        assert!(create.poll(now, || true));
        create.call = Some(42);
        let mut requests = LobbyRequests {
            room: Some(PendingRoom::Create(create)),
            ..Default::default()
        };
        assert!(requests.room_timeout(now).is_none());
        assert!(requests
            .room_timeout(now + LOBBY_WAIT)
            .unwrap()
            .contains("建房结果超时"));
        assert_eq!(requests.cancel_room(), None);
        requests.room = Some(PendingRoom::Join {
            lobby_id: 7,
            call: TimedCall::new(43, now + LOBBY_WAIT),
        });
        assert_eq!(requests.take_room(42).unwrap().1, ReplyKind::Retired);
        assert!(requests.take_room(42).is_none());
        assert!(requests.should_leave_late(8, 0));
        assert!(!requests.should_leave_late(7, 0));
        assert!(!requests.should_leave_late(8, 8));
        assert_eq!(requests.take_room(43).unwrap().1, ReplyKind::Current);
        requests.confirm_join();
        assert_eq!(requests.cancel_room(), None);
    }

    #[test]
    fn retrying_same_lobby_releases_late_membership_on_cancel_or_failure() {
        let now = Instant::now();
        let join = |id| PendingRoom::Join {
            lobby_id: 7,
            call: TimedCall::new(id, now),
        };
        for failed in [false, true] {
            let mut requests = LobbyRequests {
                room: Some(join(1)),
                search: Some(TimedCall::new(3, now)),
                ..Default::default()
            };
            assert_eq!(requests.cancel_room(), None);
            requests.room = Some(join(2));
            assert_eq!(requests.take_room(1).unwrap().1, ReplyKind::Retired);
            assert!(!requests.should_leave_late(7, 0));
            assert!(requests.should_leave_late(8, 0));
            if failed {
                assert_eq!(requests.take_room(2).unwrap().1, ReplyKind::Current);
            }
            assert_eq!(requests.cancel_room(), Some(7));
            assert_eq!(requests.cancel_room(), None);
            assert_eq!(requests.search.unwrap().id, 3);
        }
    }

    #[test]
    fn search_timeout_does_not_cancel_join() {
        let now = Instant::now();
        let mut requests = LobbyRequests {
            room: Some(PendingRoom::Join {
                lobby_id: 7,
                call: TimedCall::new(2, now + Duration::from_secs(1)),
            }),
            search: Some(TimedCall::new(1, now)),
            ..Default::default()
        };
        assert!(requests.expire_search(now + LOBBY_WAIT));
        assert!(requests.search.is_none());
        assert!(requests.room_timeout(now + LOBBY_WAIT).is_none());
        assert!(requests.room_timeout(now + LOBBY_WAIT * 2).is_some());
        assert_eq!(requests.cancel_room(), None);
        assert_eq!(requests.take_room(2).unwrap().1, ReplyKind::Retired);
    }
}
