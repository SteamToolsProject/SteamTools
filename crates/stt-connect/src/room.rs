//! 房间状态机与对外事件, 不依赖传输实现.

use crate::node_id::NodeId;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RoomPhase {
    #[default]
    Idle,
    Reconnecting,
    Creating,
    Joining,
    Joined,
    Leaving,
    Failed,
}

impl RoomPhase {
    /// 辅助进程与面板共用同一组状态名.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Reconnecting => "reconnecting",
            Self::Creating => "creating",
            Self::Joining => "joining",
            Self::Joined => "joined",
            Self::Leaving => "leaving",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomEvent {
    LobbyCreated { lobby_id: u64 },
    LobbyJoined { lobby_id: u64 },
    LobbyLeft { lobby_id: u64 },
    MemberJoined { steam_id: u64, name: String },
    MemberLeft { steam_id: u64 },
    ChatMessage { sender_id: u64, text: String },
    PinnedMessage { text: String },
    Failed { reason: String },
}

#[derive(Debug, Default)]
pub struct RoomState {
    phase: RoomPhase,
    lobby_id: u64,
    lobby_name: String,
    mode: String,
    host_id: u64,
    members: Vec<(u64, String)>,
    pinned: String,
    failure: String,
    events: Vec<RoomEvent>,
}

impl RoomState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phase(&self) -> RoomPhase {
        self.phase
    }

    pub fn lobby_id(&self) -> u64 {
        self.lobby_id
    }

    pub fn lobby_name(&self) -> &str {
        &self.lobby_name
    }

    pub fn mode(&self) -> &str {
        &self.mode
    }

    pub fn host_id(&self) -> u64 {
        self.host_id
    }

    pub fn members(&self) -> &[(u64, String)] {
        &self.members
    }

    pub fn pinned(&self) -> &str {
        &self.pinned
    }

    pub fn failure(&self) -> &str {
        &self.failure
    }

    pub fn set_phase(&mut self, phase: RoomPhase) {
        self.phase = phase;
    }

    pub fn set_lobby(&mut self, lobby_id: u64, name: String, mode: String, host_id: u64) {
        self.lobby_id = lobby_id;
        self.lobby_name = name;
        self.mode = mode;
        self.host_id = host_id;
        self.phase = RoomPhase::Joined;
        self.failure.clear();
        self.events.push(RoomEvent::LobbyJoined { lobby_id });
    }

    fn clear_lobby(&mut self) {
        self.members.clear();
        self.lobby_id = 0;
        self.lobby_name.clear();
        self.host_id = 0;
        self.mode.clear();
        self.pinned.clear();
    }

    pub fn leave(&mut self) {
        let lobby_id = self.lobby_id;
        self.clear_lobby();
        self.failure.clear();
        self.phase = RoomPhase::Idle;
        if lobby_id != 0 {
            self.events.push(RoomEvent::LobbyLeft { lobby_id });
        }
    }

    pub fn fail(&mut self, reason: impl Into<String>) {
        self.clear_lobby();
        self.failure = reason.into();
        self.phase = RoomPhase::Failed;
        self.events.push(RoomEvent::Failed {
            reason: self.failure.clone(),
        });
    }

    pub fn upsert_member(&mut self, steam_id: u64, name: String) {
        if let Some(entry) = self.members.iter_mut().find(|(id, _)| *id == steam_id) {
            entry.1 = name;
        } else {
            self.members.push((steam_id, name.clone()));
            self.events.push(RoomEvent::MemberJoined { steam_id, name });
        }
    }

    pub fn remove_member(&mut self, steam_id: u64) {
        let before = self.members.len();
        self.members.retain(|(id, _)| *id != steam_id);
        if self.members.len() != before {
            self.events.push(RoomEvent::MemberLeft { steam_id });
        }
    }

    pub fn set_pinned(&mut self, text: impl Into<String>) {
        self.pinned = text.into();
        self.events.push(RoomEvent::PinnedMessage {
            text: self.pinned.clone(),
        });
    }

    pub fn push_chat(&mut self, sender_id: u64, text: impl Into<String>) {
        let text = text.into();
        self.events.push(RoomEvent::ChatMessage { sender_id, text });
    }

    pub fn take_events(&mut self) -> Vec<RoomEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn node_id(steam_id: u64, salt: &[u8]) -> NodeId {
        NodeId::generate(steam_id, salt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_leave_transitions() {
        let mut room = RoomState::new();
        assert_eq!(room.phase(), RoomPhase::Idle);
        room.set_lobby(42, "my room".into(), "tun".into(), 7);
        assert_eq!(room.phase(), RoomPhase::Joined);
        assert_eq!(room.lobby_id(), 42);
        room.leave();
        assert_eq!(room.phase(), RoomPhase::Idle);
        assert!(room.members().is_empty());
    }

    #[test]
    fn failed_room_drops_members_and_leaving_clears_the_error() {
        let mut room = RoomState::new();
        room.set_lobby(42, "room".into(), "tun".into(), 7);
        room.set_pinned("note");
        room.upsert_member(7, "host".into());
        room.fail("offline");
        assert_eq!(room.phase(), RoomPhase::Failed);
        assert_eq!(room.failure(), "offline");
        assert_eq!((room.lobby_id(), room.host_id()), (0, 0));
        assert!(room.lobby_name().is_empty() && room.mode().is_empty());
        assert!(room.pinned().is_empty() && room.members().is_empty());
        room.leave();
        assert!(room.failure().is_empty());
        assert!(matches!(
            room.take_events().last(),
            Some(RoomEvent::Failed { .. })
        ));
    }

    #[test]
    fn members_and_chat_emit_events() {
        let mut room = RoomState::new();
        room.upsert_member(1, "a".into());
        room.upsert_member(1, "b".into());
        room.push_chat(1, "hi");
        room.remove_member(1);
        let events = room.take_events();
        assert!(matches!(events[0], RoomEvent::MemberJoined { .. }));
        assert!(matches!(events[1], RoomEvent::ChatMessage { .. }));
        assert!(matches!(events[2], RoomEvent::MemberLeft { .. }));
    }
}
