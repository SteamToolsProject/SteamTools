//! Denuvo 授权握手窗口状态机 (纯逻辑, 由 pipe 层喂握手事件).

use stt_core::AppId;

/// 第二次握手标志授权窗口结束.
pub const END_DENUVO_VERIFICATION_HANDSHAKE: u32 = 2;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DenuvoAuthStage {
    #[default]
    None,
    Authorizing,
    EndAuthorization,
}

impl DenuvoAuthStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Authorizing => "Authorizing",
            Self::EndAuthorization => "EndAuthorization",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DenuvoAuthState {
    denuvo: bool,
    scanned: bool,
    stage: DenuvoAuthStage,
    handshake_count: u32,
    authorized_app_id: Option<AppId>,
}

impl DenuvoAuthState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn denuvo(&self) -> bool {
        self.denuvo
    }

    pub fn scanned(&self) -> bool {
        self.scanned
    }

    pub fn stage(&self) -> DenuvoAuthStage {
        self.stage
    }

    pub fn handshake_count(&self) -> u32 {
        self.handshake_count
    }

    pub fn authorized_app_id(&self) -> Option<AppId> {
        self.authorized_app_id
    }

    /// 写入一次保护扫描结论; 已由 forcedenuvo 置位时不降级.
    pub fn apply_scan(&mut self, detected: bool) {
        self.scanned = true;
        if detected {
            self.denuvo = true;
        } else if !self.denuvo {
            self.stage = DenuvoAuthStage::None;
        }
    }

    /// Lua 手动指定按 Denuvo 处理, 跳过扫描结论.
    pub fn force_denuvo(&mut self) {
        self.scanned = true;
        self.denuvo = true;
    }

    pub fn in_authorization_window(&self) -> bool {
        self.stage == DenuvoAuthStage::Authorizing
    }

    /// 记一次握手; 返回 true 表示授权窗口刚好结束, 应持久化票与身份.
    pub fn on_handshake(&mut self, app_id: AppId) -> bool {
        self.handshake_count = self.handshake_count.saturating_add(1);
        if !self.denuvo {
            self.stage = DenuvoAuthStage::None;
            return false;
        }
        if self.authorized_app_id.is_none() {
            self.authorized_app_id = Some(app_id);
            self.stage = DenuvoAuthStage::Authorizing;
        }
        if self.stage == DenuvoAuthStage::Authorizing
            && self.handshake_count >= END_DENUVO_VERIFICATION_HANDSHAKE
        {
            self.stage = DenuvoAuthStage::EndAuthorization;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_denuvo_handshakes_stay_idle() {
        let mut state = DenuvoAuthState::new();
        state.apply_scan(false);
        assert!(!state.on_handshake(42));
        assert!(!state.on_handshake(42));
        assert_eq!(state.stage(), DenuvoAuthStage::None);
        assert_eq!(state.authorized_app_id(), None);
        assert_eq!(state.handshake_count(), 2);
    }

    #[test]
    fn detected_denuvo_opens_window_then_ends_on_second_handshake() {
        let mut state = DenuvoAuthState::new();
        state.apply_scan(true);
        assert!(!state.on_handshake(1_903_340));
        assert_eq!(state.stage(), DenuvoAuthStage::Authorizing);
        assert!(state.in_authorization_window());
        assert_eq!(state.authorized_app_id(), Some(1_903_340));

        assert!(state.on_handshake(1_903_340));
        assert_eq!(state.stage(), DenuvoAuthStage::EndAuthorization);
        assert!(!state.in_authorization_window());
        // 第三次握手不再重复触发持久化.
        assert!(!state.on_handshake(1_903_340));
    }

    #[test]
    fn forced_denuvo_survives_negative_scan() {
        let mut state = DenuvoAuthState::new();
        state.force_denuvo();
        state.apply_scan(false);
        assert!(state.denuvo());
        assert!(state.scanned());
        assert!(!state.on_handshake(7));
        assert!(state.on_handshake(7));
    }
}
