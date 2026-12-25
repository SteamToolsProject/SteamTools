//! 库 UX 的纯逻辑状态机.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use stt_core::{AppId, AppRules};

/// 启动早期 appinfo 还没装完, 查不到 CSteamApp 时的宽限时间.
pub const ADDITION_GRACE_PERIOD: Duration = Duration::from_secs(30);
/// RunFrame 每帧最多补推的 app 数, 避免一次推几百个卡住 UI.
pub const MAX_ADDITIONS_PER_FRAME: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdditionDrainOutcome {
    Retry,
    GaveUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalDrainAction {
    SkipSteamOwned,
    /// 清 OwnershipFlags, 已卸载时记 removed.
    ClearOwnership {
        mark_removed_if_uninstalled: bool,
    },
}

#[derive(Debug, Default)]
pub struct LibraryUx {
    inner: Mutex<LibraryUxInner>,
}

#[derive(Debug, Default)]
struct LibraryUxInner {
    pending_additions: Vec<AppId>,
    /// 待补 app 第一次查不到的时间; 宽限期内重试, 超时放弃.
    addition_first_seen: HashMap<AppId, Instant>,
    pending_removals: Vec<AppId>,
    removed_app_ids: HashSet<AppId>,
    /// 配置里受管的 app, RunFrame 跳过.
    owned: HashSet<AppId>,
    /// 购买时间, FillIn 时写入.
    purchase_times: HashMap<AppId, u32>,
}

impl LibraryUx {
    pub fn new() -> Self {
        Self::default()
    }

    /// 从 AppRules 全量同步受管集合与购买时间.
    pub fn sync_from_rules(&self, rules: &AppRules) {
        let mut g = self.lock();
        g.owned.clear();
        g.purchase_times.clear();
        for app_id in rules.owned_iter() {
            g.owned.insert(app_id);
            if let Some(t) = rules.purchase_time(app_id) {
                g.purchase_times.insert(app_id, t);
            }
        }
    }

    /// 受管则跳过移除, 避免刚入库又被摘掉.
    pub fn is_owned(&self, app_id: AppId) -> bool {
        self.lock().owned.contains(&app_id)
    }

    pub fn owned_snapshot(&self) -> Vec<AppId> {
        let g = self.lock();
        let mut v: Vec<_> = g.owned.iter().copied().collect();
        v.sort_unstable();
        v
    }

    pub fn purchase_time(&self, app_id: AppId) -> Option<u32> {
        self.lock().purchase_times.get(&app_id).copied()
    }

    /// 入队待补进库的 app; 重排会重置宽限计时, 并撤销待移除/已移除标记.
    pub fn queue_additions(&self, app_ids: impl IntoIterator<Item = AppId>) -> usize {
        let mut g = self.lock();
        let mut queued = 0usize;
        for app_id in app_ids {
            if app_id == 0 {
                continue;
            }
            if !g.pending_additions.contains(&app_id) {
                g.pending_additions.push(app_id);
                queued += 1;
            }
            g.addition_first_seen.remove(&app_id);
            g.pending_removals.retain(|&id| id != app_id);
            g.removed_app_ids.remove(&app_id);
        }
        queued
    }

    pub fn pending_additions_len(&self) -> usize {
        self.lock().pending_additions.len()
    }

    /// 取本帧最多 max 个待补 app; 查不到时由 defer_addition 放回队尾.
    pub fn take_pending_additions_batch(&self, max: usize) -> Vec<AppId> {
        let mut g = self.lock();
        let n = g.pending_additions.len().min(max);
        g.pending_additions.drain(..n).collect()
    }

    /// GetAppByID 暂时查不到: 宽限期内重试, 超时放弃.
    pub fn defer_addition(&self, app_id: AppId, now: Instant) -> AdditionDrainOutcome {
        let mut g = self.lock();
        match g.addition_first_seen.get(&app_id).copied() {
            None => {
                g.addition_first_seen.insert(app_id, now);
                if !g.pending_additions.contains(&app_id) {
                    g.pending_additions.push(app_id);
                }
                AdditionDrainOutcome::Retry
            }
            Some(first) if now.saturating_duration_since(first) < ADDITION_GRACE_PERIOD => {
                if !g.pending_additions.contains(&app_id) {
                    g.pending_additions.push(app_id);
                }
                AdditionDrainOutcome::Retry
            }
            Some(_) => {
                g.addition_first_seen.remove(&app_id);
                AdditionDrainOutcome::GaveUp
            }
        }
    }

    /// 已成功补进库, 清掉该 app 的宽限计时.
    pub fn finish_addition(&self, app_id: AppId) {
        self.lock().addition_first_seen.remove(&app_id);
    }

    /// 供 BuildComplete 重注入 removed_appid.
    pub fn mark_removed(&self, app_id: AppId) {
        self.lock().removed_app_ids.insert(app_id);
    }

    /// BuildComplete 已把 removed_appid 补进 change, 清掉这批 id 防止阻挡后续新增.
    pub fn clear_removed_ids(&self, app_ids: &[AppId]) {
        let mut g = self.lock();
        for &app_id in app_ids {
            g.removed_app_ids.remove(&app_id);
        }
    }

    /// 入队后由 RunFrame drain.
    pub fn queue_removal(&self, app_id: AppId) {
        let mut g = self.lock();
        if !g.pending_removals.contains(&app_id) {
            g.pending_removals.push(app_id);
        }
        g.pending_additions.retain(|&id| id != app_id);
        g.addition_first_seen.remove(&app_id);
    }

    pub fn cancel_removal(&self, app_id: AppId) {
        let mut g = self.lock();
        g.pending_removals.retain(|&id| id != app_id);
        g.removed_app_ids.remove(&app_id);
    }

    pub fn pending_len(&self) -> usize {
        self.lock().pending_removals.len()
    }

    pub fn removed_len(&self) -> usize {
        self.lock().removed_app_ids.len()
    }

    pub fn is_removed(&self, app_id: AppId) -> bool {
        self.lock().removed_app_ids.contains(&app_id)
    }

    pub fn take_pending_removals(&self) -> Vec<AppId> {
        let mut g = self.lock();
        std::mem::take(&mut g.pending_removals)
    }

    pub fn removed_app_ids_snapshot(&self) -> Vec<AppId> {
        let g = self.lock();
        let mut v: Vec<_> = g.removed_app_ids.iter().copied().collect();
        v.sort_unstable();
        v
    }

    /// 真拥有不摘, 已卸载才记 removed.
    pub fn decide_removal(steam_owned: bool, uninstalled: bool) -> RemovalDrainAction {
        if steam_owned {
            RemovalDrainAction::SkipSteamOwned
        } else {
            RemovalDrainAction::ClearOwnership {
                mark_removed_if_uninstalled: uninstalled,
            }
        }
    }

    pub fn apply_removal_outcome(&self, app_id: AppId, action: RemovalDrainAction) {
        if let RemovalDrainAction::ClearOwnership {
            mark_removed_if_uninstalled: true,
        } = action
        {
            self.lock().removed_app_ids.insert(app_id);
        }
    }

    pub fn purchase_time_for(rules: &AppRules, app_id: AppId) -> Option<u32> {
        // 有 depot key 也算配置项.
        if rules.is_owned(app_id) || rules.app_has_depot_key(app_id) {
            rules.purchase_time(app_id)
        } else {
            None
        }
    }

    /// 配置里重新出现时取消移除.
    pub fn on_rules_app_present(&self, app_id: AppId) {
        self.cancel_removal(app_id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LibraryUxInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_and_drain_pending() {
        let ux = LibraryUx::new();
        ux.queue_removal(1);
        ux.queue_removal(1);
        ux.queue_removal(2);
        assert_eq!(ux.pending_len(), 2);
        let d = ux.take_pending_removals();
        assert_eq!(d, vec![1, 2]);
        assert_eq!(ux.pending_len(), 0);
    }

    #[test]
    fn cancel_clears_pending_and_removed() {
        let ux = LibraryUx::new();
        ux.queue_removal(9);
        ux.apply_removal_outcome(
            9,
            RemovalDrainAction::ClearOwnership {
                mark_removed_if_uninstalled: true,
            },
        );
        assert!(ux.is_removed(9));
        ux.cancel_removal(9);
        assert!(!ux.is_removed(9));
        assert_eq!(ux.pending_len(), 0);
    }

    #[test]
    fn steam_owned_skips_clear() {
        assert_eq!(
            LibraryUx::decide_removal(true, true),
            RemovalDrainAction::SkipSteamOwned
        );
        assert_eq!(
            LibraryUx::decide_removal(false, true),
            RemovalDrainAction::ClearOwnership {
                mark_removed_if_uninstalled: true
            }
        );
    }

    #[test]
    fn purchase_time_only_for_configured_apps() {
        let mut rules = AppRules::new();
        rules.add_app(10);
        rules.set_purchase_time(10, 1700000000);
        assert_eq!(LibraryUx::purchase_time_for(&rules, 10), Some(1700000000));
        assert_eq!(LibraryUx::purchase_time_for(&rules, 11), None);
    }

    #[test]
    fn queue_additions_dedups_and_cancels_removal() {
        let ux = LibraryUx::new();
        ux.queue_removal(5);
        ux.apply_removal_outcome(
            5,
            RemovalDrainAction::ClearOwnership {
                mark_removed_if_uninstalled: true,
            },
        );
        assert!(ux.is_removed(5));
        assert_eq!(ux.queue_additions([5, 6, 6, 7]), 3);
        assert!(!ux.is_removed(5));
        assert_eq!(ux.pending_len(), 0);
        assert_eq!(ux.pending_additions_len(), 3);
        let batch = ux.take_pending_additions_batch(2);
        assert_eq!(batch, vec![5, 6]);
        assert_eq!(ux.take_pending_additions_batch(10), vec![7]);
        assert!(ux.take_pending_additions_batch(10).is_empty());
    }

    #[test]
    fn addition_batch_is_capped() {
        let ux = LibraryUx::new();
        ux.queue_additions(1..=MAX_ADDITIONS_PER_FRAME as u32 + 3);
        let first = ux.take_pending_additions_batch(MAX_ADDITIONS_PER_FRAME);
        assert_eq!(first.len(), MAX_ADDITIONS_PER_FRAME);
        assert_eq!(ux.pending_additions_len(), 3);
    }

    #[test]
    fn addition_wait_retries_then_gives_up_after_grace() {
        let ux = LibraryUx::new();
        ux.queue_additions([42]);
        let start = Instant::now();
        let batch = ux.take_pending_additions_batch(8);
        assert_eq!(batch, vec![42]);
        assert_eq!(ux.defer_addition(42, start), AdditionDrainOutcome::Retry);
        assert_eq!(ux.pending_additions_len(), 1);
        let batch = ux.take_pending_additions_batch(8);
        assert_eq!(batch, vec![42]);
        assert_eq!(
            ux.defer_addition(42, start + Duration::from_secs(29)),
            AdditionDrainOutcome::Retry
        );
        let batch = ux.take_pending_additions_batch(8);
        assert_eq!(batch, vec![42]);
        assert_eq!(
            ux.defer_addition(42, start + ADDITION_GRACE_PERIOD),
            AdditionDrainOutcome::GaveUp
        );
        assert_eq!(ux.pending_additions_len(), 0);
    }

    #[test]
    fn finish_addition_and_clear_removed_ids() {
        let ux = LibraryUx::new();
        ux.queue_additions([77]);
        let now = Instant::now();
        let batch = ux.take_pending_additions_batch(1);
        assert_eq!(batch, vec![77]);
        assert_eq!(ux.defer_addition(77, now), AdditionDrainOutcome::Retry);
        ux.finish_addition(77);
        ux.mark_removed(1);
        ux.mark_removed(2);
        ux.clear_removed_ids(&[1]);
        assert!(!ux.is_removed(1));
        assert!(ux.is_removed(2));
    }
}
