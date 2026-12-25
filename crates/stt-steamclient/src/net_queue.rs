//! 入站待投递包队列: 多个 consumer 共用, 由 RecvPkt hook 借用 carrier 投递.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock, PoisonError};

/// 待投递队列上限.
pub(crate) const MAX_PENDING_PACKETS: usize = 64;
/// 单包上限, 与 net_send/net_recv 共用.
pub(crate) const MAX_PENDING_PACKET_SIZE: usize = 8 + 1024 + 65_536;

pub(crate) struct PendingInbound {
    pub packet: Vec<u8>,
    /// 投递成功后写入日志的事件名.
    pub log_tag: Option<&'static str>,
}

fn queue() -> &'static Mutex<VecDeque<PendingInbound>> {
    static QUEUE: OnceLock<Mutex<VecDeque<PendingInbound>>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// 入队一个待投递包; 队列满或包非法时返回 false.
pub(crate) fn enqueue(packet: Vec<u8>, log_tag: Option<&'static str>) -> bool {
    if packet.is_empty() || packet.len() > MAX_PENDING_PACKET_SIZE {
        return false;
    }
    let mut q = queue().lock().unwrap_or_else(PoisonError::into_inner);
    if q.len() >= MAX_PENDING_PACKETS {
        return false;
    }
    q.push_back(PendingInbound { packet, log_tag });
    true
}

/// 取走当前全部待投递包.
pub(crate) fn drain() -> Vec<PendingInbound> {
    let mut q = queue().lock().unwrap_or_else(PoisonError::into_inner);
    q.drain(..).collect()
}

/// 清空队列 (测试用).
#[cfg(test)]
pub(crate) fn clear() {
    let mut q = queue().lock().unwrap_or_else(PoisonError::into_inner);
    q.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enqueue_and_drain_round_trip() {
        clear();
        assert!(enqueue(vec![1, 2, 3], Some("tag_a")));
        assert!(enqueue(vec![4, 5], None));
        let drained = drain();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].packet, vec![1, 2, 3]);
        assert_eq!(drained[0].log_tag, Some("tag_a"));
        assert_eq!(drained[1].packet, vec![4, 5]);
        assert!(drain().is_empty());
    }

    #[test]
    fn rejects_empty_and_oversized_packets() {
        clear();
        assert!(!enqueue(Vec::new(), None));
        assert!(!enqueue(vec![0; MAX_PENDING_PACKET_SIZE + 1], None));
        assert!(drain().is_empty());
    }

    #[test]
    fn queue_is_bounded() {
        clear();
        for i in 0..MAX_PENDING_PACKETS {
            assert!(enqueue(vec![i as u8], None));
        }
        assert!(!enqueue(vec![0xff], None));
        assert_eq!(drain().len(), MAX_PENDING_PACKETS);
    }
}
