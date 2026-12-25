//! 在线修复状态: 把 `-onlinefix` 启动的游戏按 Spacewar (480) 运行,
//! 并在联机阶段切换 GetAppID 上报值.
//!
//! 对照上游 `Hooks_Misc` 与 `Hooks_IPC_ISteamUtils`: 启动时 CGameID 改写为
//! 480; 游戏首次走 SteamNetworkingSockets 前 GetAppID 返回真实 AppID, 之后
//! 保留 480 让 P2P 证书匹配; `-realappid` 关闭翻转, 始终返回真实 AppID.

use std::sync::{Mutex, PoisonError};

use stt_core::AppId;

/// Spacewar 的 AppID; 公开可用的联机会话测试应用.
pub const ONLINE_FIX_APP_ID: AppId = 480;

const GAME_ID_APP_ID_MASK: u64 = 0x00FF_FFFF;
const GAME_ID_TYPE_SHIFT: u32 = 24;
const GAME_ID_TYPE_MASK: u64 = 0xFF;

/// CGameID::AppID(true): 仅普通 App 类型 (type=0) 返回低 24 位 AppID.
pub fn game_id_app_id(game_id: u64) -> AppId {
    if game_id_type(game_id) != 0 {
        return 0;
    }
    (game_id & GAME_ID_APP_ID_MASK) as AppId
}

/// CGameID 的高 8 位类型 (0=App, 2=Shortcut).
pub fn game_id_type(game_id: u64) -> u8 {
    ((game_id >> GAME_ID_TYPE_SHIFT) & GAME_ID_TYPE_MASK) as u8
}

/// 改写低 24 位 AppID, 保留 type 与 mod id.
pub fn with_game_id_app_id(game_id: u64, app_id: AppId) -> u64 {
    let app = u64::from(app_id) & GAME_ID_APP_ID_MASK;
    (game_id & !GAME_ID_APP_ID_MASK) | app
}

/// 命令行里是否含指定开关; 按空白切词, 去掉包裹引号, 忽略大小写.
pub fn has_launch_flag(cmd_line: &str, flag: &str) -> bool {
    cmd_line
        .split_whitespace()
        .any(|token| token.trim_matches('"').eq_ignore_ascii_case(flag))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LaunchState {
    real_app_id: AppId,
    networking_sockets_active: bool,
    suppress_app_id_flip: bool,
}

impl LaunchState {
    fn on_spawn(&mut self, app_id: AppId, cmd_line: &str) -> bool {
        if app_id == 0 || !has_launch_flag(cmd_line, "-onlinefix") {
            *self = Self::default();
            return false;
        }
        *self = Self {
            real_app_id: app_id,
            networking_sockets_active: false,
            suppress_app_id_flip: has_launch_flag(cmd_line, "-realappid"),
        };
        true
    }

    fn notify_networking_sockets(&mut self) -> bool {
        if self.real_app_id == 0 {
            return false;
        }
        let was_active = self.networking_sockets_active;
        self.networking_sockets_active = true;
        !was_active
    }

    fn is_active(&self) -> bool {
        self.real_app_id != 0
    }

    fn real_app_id(&self) -> Option<AppId> {
        self.is_active().then_some(self.real_app_id)
    }

    fn should_report_onlinefix_app_id(&self) -> bool {
        !self.suppress_app_id_flip && self.real_app_id != 0 && self.networking_sockets_active
    }

    fn remap_opted_in_app_id(&self, app_id: AppId) -> AppId {
        if app_id == ONLINE_FIX_APP_ID && self.real_app_id != 0 {
            self.real_app_id
        } else {
            app_id
        }
    }

    fn remap_overlay_cgame_id(&self, game_id: u64) -> Option<u64> {
        if self.real_app_id == 0 || game_id_app_id(game_id) != ONLINE_FIX_APP_ID {
            return None;
        }
        Some(with_game_id_app_id(game_id, self.real_app_id))
    }

    fn onlinefix_ticket_app_id(&self, request_app_id: AppId) -> Option<AppId> {
        (request_app_id == ONLINE_FIX_APP_ID && self.real_app_id != 0).then_some(self.real_app_id)
    }
}

static STATE: Mutex<LaunchState> = Mutex::new(LaunchState {
    real_app_id: 0,
    networking_sockets_active: false,
    suppress_app_id_flip: false,
});

fn with_state<T>(f: impl FnOnce(&mut LaunchState) -> T) -> T {
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    f(&mut state)
}

/// SpawnProcess 命中: 返回 true 表示需要把 CGameID 改成 480.
pub(crate) fn on_spawn_process(app_id: AppId, cmd_line: &str) -> bool {
    with_state(|state| state.on_spawn(app_id, cmd_line))
}

pub(crate) fn is_active() -> bool {
    with_state(|state| state.is_active())
}

pub(crate) fn real_app_id() -> Option<AppId> {
    with_state(|state| state.real_app_id())
}

pub(crate) fn suppress_app_id_flip() -> bool {
    with_state(|state| state.suppress_app_id_flip)
}

/// 记录游戏开始使用 SteamNetworkingSockets; 返回是否首次置位.
pub(crate) fn notify_networking_sockets_used() -> bool {
    with_state(|state| state.notify_networking_sockets())
}

pub(crate) fn should_report_onlinefix_app_id() -> bool {
    with_state(|state| state.should_report_onlinefix_app_id())
}

pub(crate) fn remap_opted_in_app_id(app_id: AppId) -> AppId {
    with_state(|state| state.remap_opted_in_app_id(app_id))
}

pub(crate) fn remap_overlay_cgame_id(game_id: u64) -> Option<u64> {
    with_state(|state| state.remap_overlay_cgame_id(game_id))
}

pub(crate) fn onlinefix_ticket_app_id(request_app_id: AppId) -> Option<AppId> {
    with_state(|state| state.onlinefix_ticket_app_id(request_app_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_flag_matches_whole_token_case_insensitive() {
        assert!(has_launch_flag("-onlinefix", "-onlinefix"));
        assert!(has_launch_flag(
            "game.exe -ONLINEFIX -realappid",
            "-onlinefix"
        ));
        assert!(has_launch_flag("game.exe \"-onlinefix\"", "-onlinefix"));
        assert!(has_launch_flag("-onlinefix -REALAPPID", "-realappid"));
        assert!(!has_launch_flag("-onlinefixx", "-onlinefix"));
        assert!(!has_launch_flag(
            "C:\\games\\-onlinefix\\game.exe",
            "-onlinefix"
        ));
        assert!(!has_launch_flag("", "-onlinefix"));
    }

    #[test]
    fn game_id_helpers_preserve_type_and_mod() {
        let raw = (0x2u64 << 24) | (0x1234_5678u64 << 32) | 100;
        assert_eq!(game_id_type(raw), 2);
        assert_eq!(game_id_app_id(raw), 0);

        let app = 0x0000_0000_0012_3456u64;
        assert_eq!(game_id_app_id(app), 0x12_3456);
        let rewritten = with_game_id_app_id(app, 480);
        assert_eq!(game_id_app_id(rewritten), 480);
        assert_eq!(game_id_type(rewritten), 0);

        let shortcut = (0x2u64 << 24) | (7u64 << 32) | 100;
        let rewritten = with_game_id_app_id(shortcut, 480);
        assert_eq!(game_id_type(rewritten), 2);
        assert_eq!(rewritten >> 32, 7);
        assert_eq!(rewritten & 0x00FF_FFFF, 480);
    }

    #[test]
    fn spawn_flag_enables_then_networking_sockets_keeps_480() {
        let mut state = LaunchState::default();
        assert!(!state.on_spawn(1_903_340, "game.exe"));
        assert!(!state.is_active());

        assert!(state.on_spawn(1_903_340, "game.exe -onlinefix"));
        assert!(state.is_active());
        assert_eq!(state.real_app_id(), Some(1_903_340));
        assert!(!state.should_report_onlinefix_app_id());

        assert!(state.notify_networking_sockets());
        assert!(state.should_report_onlinefix_app_id());
        // 再次置位不重复计数.
        assert!(!state.notify_networking_sockets());
    }

    #[test]
    fn realappid_suppresses_onlinefix_flip() {
        let mut state = LaunchState::default();
        assert!(state.on_spawn(1_903_340, "game.exe -onlinefix -realappid"));
        assert!(state.suppress_app_id_flip);
        assert!(state.notify_networking_sockets());
        assert!(!state.should_report_onlinefix_app_id());
        assert_eq!(state.real_app_id(), Some(1_903_340));
    }

    #[test]
    fn non_onlinefix_spawn_clears_state() {
        let mut state = LaunchState::default();
        assert!(state.on_spawn(100, "-onlinefix"));
        assert!(state.is_active());
        assert!(!state.on_spawn(200, "game.exe"));
        assert!(!state.is_active());
        assert_eq!(state.real_app_id(), None);
        assert!(!state.should_report_onlinefix_app_id());
    }

    #[test]
    fn empty_app_id_is_never_active() {
        let mut state = LaunchState::default();
        assert!(!state.on_spawn(0, "-onlinefix"));
        assert!(!state.is_active());
        assert!(!state.notify_networking_sockets());
        assert!(!state.should_report_onlinefix_app_id());
    }

    #[test]
    fn remaps_only_spacewar_targets() {
        let mut state = LaunchState::default();
        assert_eq!(state.remap_opted_in_app_id(480), 480);
        assert!(state.remap_overlay_cgame_id(480).is_none());

        assert!(state.on_spawn(1_903_340, "-onlinefix"));
        assert_eq!(state.remap_opted_in_app_id(480), 1_903_340);
        assert_eq!(state.remap_opted_in_app_id(100), 100);
        let overlay = (0x2u64 << 32) | 480;
        assert_eq!(
            state.remap_overlay_cgame_id(overlay),
            Some((0x2u64 << 32) | 1_903_340)
        );
        assert!(state.remap_overlay_cgame_id(100).is_none());
        assert_eq!(state.onlinefix_ticket_app_id(480), Some(1_903_340));
        assert_eq!(state.onlinefix_ticket_app_id(100), None);
    }
}
