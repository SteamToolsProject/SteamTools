//! 节点身份: SteamID 派生出的 32 字节 NodeID.

use sha2::{Digest, Sha256};

use crate::wire::NODE_ID_SIZE;

/// VPN 节点身份, 用于冲突仲裁的优先级比较.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId([u8; NODE_ID_SIZE]);

impl NodeId {
    /// 从 SteamID64 与固定盐生成; 盐只影响本协议内部一致性.
    pub fn generate(steam_id: u64, salt: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(steam_id.to_le_bytes());
        hasher.update(salt);
        let digest = hasher.finalize();
        let mut out = [0u8; NODE_ID_SIZE];
        out.copy_from_slice(&digest);
        Self(out)
    }

    pub fn from_bytes(bytes: [u8; NODE_ID_SIZE]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; NODE_ID_SIZE] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|&b| b == 0)
    }

    /// 冲突仲裁: 数值更大的一方胜出.
    pub fn has_priority(&self, other: &Self) -> bool {
        self.0 > other.0
    }

    /// 日志用短串, 不暴露完整身份.
    pub fn short_hex(&self) -> String {
        self.0[..4].iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_is_deterministic_and_salted() {
        let a = NodeId::generate(42, b"salt");
        let b = NodeId::generate(42, b"salt");
        let c = NodeId::generate(42, b"other");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(!a.is_empty());
    }

    #[test]
    fn priority_is_lexicographic() {
        let low = NodeId::from_bytes([0u8; 32]);
        let mut high_bytes = [0u8; 32];
        high_bytes[31] = 1;
        let high = NodeId::from_bytes(high_bytes);
        assert!(high.has_priority(&low));
        assert!(!low.has_priority(&high));
        assert!(!low.has_priority(&low));
    }
}
