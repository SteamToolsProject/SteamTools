//! 所有权票 forge: 借 donor 真票, 拼目标 AppID 进签名区前.
//!
//! 利用 steamdrmp 的 off-by-four 票解析漏洞: 票尾部 128 字节是 Valve 签名,
//! 把目标 AppID 插在签名区前 4 字节, DRM 验签时读到的 AppID 就是目标 app.
//! 只挪已有真票的签名区, 不伪造 Valve 签名本身.
//!
//! 字节布局 (OST AppTicket.h):
//!   steamIdOffset = 8, appIdOffset = 16, signatureSize = 128
//!   donor 票: [signedSize 字节][签名 128B], signedSize = donor.len - 128
//!   forge 后: [signedSize 字节][目标 AppID 4B][签名 128B]

use stt_core::AppId;

/// 票内 SteamID 偏移 (布局 [Size u32][Version u32][SteamID u64]).
pub const STEAM_ID_OFFSET: usize = 8;
/// 票内 AppID 偏移 (forge 前真票的约定值).
pub const APP_ID_OFFSET: usize = 16;
/// 尾部签名区长度.
pub const SIGNATURE_SIZE: usize = 128;
/// 票最小长度: 须能容纳签名区, 否则没 forge 价值.
const MIN_TICKET_LEN: usize = SIGNATURE_SIZE + 4;

/// 一张可用 donor 票.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DonorTicket {
    /// 票字节.
    pub bytes: Vec<u8>,
    /// 票内 SteamID (forge 后 spoof GetSteamID 用).
    pub steam_id: u64,
}

/// forge 结果.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgedTicket {
    /// forge 后的票字节.
    pub bytes: Vec<u8>,
    /// 响应里各字段的偏移 (对齐 OST GetAppOwnershipTicket forge 分支).
    pub total_size: u32,
    pub app_id_offset: u32,
    pub steam_id_offset: u32,
    pub signature_offset: u32,
    pub signature_size: u32,
    /// spoof GetSteamID 时返回的值 (donor 票里的 SteamID).
    pub spoof_steam_id: u64,
}

/// 从票字节读 SteamID (布局 [Size][Version][SteamID u64]).
pub fn read_steam_id(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < STEAM_ID_OFFSET + 8 {
        return None;
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&bytes[STEAM_ID_OFFSET..STEAM_ID_OFFSET + 8]);
    Some(u64::from_le_bytes(buf))
}

/// 票内 SteamID 低 32 位 (账号 ID), 用于账号过滤.
pub fn account_id(bytes: &[u8]) -> Option<u32> {
    Some(read_steam_id(bytes)? as u32)
}

/// 票是否够长能做 donor.
pub fn is_usable_donor(bytes: &[u8]) -> bool {
    bytes.len() > SIGNATURE_SIZE && bytes.len() >= MIN_TICKET_LEN
}

/// 把 donor 票 forge 成目标 app 的票.
///
/// `want_account` 为 Some 时, donor 票内账号不符的拒收 (家庭共享出借者票
/// 会导致更早的 54). 返回 None 表示无可用 donor.
pub fn forge_ticket(
    target_app: AppId,
    donor: &DonorTicket,
    want_account: Option<u32>,
) -> Option<ForgedTicket> {
    if !is_usable_donor(&donor.bytes) {
        return None;
    }
    // 账号过滤: donor 票内账号须等于当前账号 (若指定); 0 账号票也拒.
    if let Some(account) = want_account {
        let donor_account = account_id(&donor.bytes)?;
        if donor_account != account {
            return None;
        }
    }

    let signed_size = donor.bytes.len() - SIGNATURE_SIZE;
    let mut out = Vec::with_capacity(donor.bytes.len() + 4);
    out.extend_from_slice(&donor.bytes[..signed_size]);
    out.extend_from_slice(&target_app.to_le_bytes());
    out.extend_from_slice(&donor.bytes[signed_size..]);

    // 偏移对齐 OST forge 分支:
    //   totalSize = data.len - 4 (去掉插入的 AppID 4 字节)
    //   appIdOffset = totalSize - signatureSize
    //   steamIdOffset = 8
    //   signatureOffset = appIdOffset + 4
    let total_size = (out.len() - 4) as u32;
    let app_id_offset = total_size - SIGNATURE_SIZE as u32;
    Some(ForgedTicket {
        bytes: out,
        total_size,
        app_id_offset,
        steam_id_offset: STEAM_ID_OFFSET as u32,
        signature_offset: app_id_offset + 4,
        signature_size: SIGNATURE_SIZE as u32,
        spoof_steam_id: donor.steam_id,
    })
}

/// ConfigStore/SteamStub 路径用: 主数据区的 appid 字段也改成目标 app.
///
/// 插入法只在签名区前多塞了一份 AppID; 按常规偏移读到的仍是 donor 的 appid,
/// 壳按老偏移校验时会对不上, 所以把 [APP_ID_OFFSET, +4) 一并改掉.
pub fn patch_config_store_app_id(target_app: AppId, mut bytes: Vec<u8>) -> Vec<u8> {
    let Some(signed_size) = bytes.len().checked_sub(SIGNATURE_SIZE) else {
        return bytes;
    };
    if APP_ID_OFFSET + 4 <= signed_size {
        bytes[APP_ID_OFFSET..APP_ID_OFFSET + 4].copy_from_slice(&target_app.to_le_bytes());
    }
    bytes
}

/// 从 donor 票池里挑一张 forge 目标 app 的票.
///
/// `donors` 是 (appid, 票字节) 列表; 目标 app 自己的票跳过 (它有真票就不会
/// 走到 forge, 拿它当基底只会自杀). 账号过滤同上.
pub fn forge_from_pool(
    target_app: AppId,
    donors: &[(AppId, Vec<u8>)],
    want_account: Option<u32>,
) -> Option<ForgedTicket> {
    for (donor_app, bytes) in donors {
        if *donor_app == target_app {
            continue;
        }
        let donor = DonorTicket {
            bytes: bytes.clone(),
            steam_id: read_steam_id(bytes).unwrap_or(0),
        };
        if let Some(forged) = forge_ticket(target_app, &donor, want_account) {
            return Some(forged);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一张合法 donor 票: [Size][Version][SteamID][填充][签名 128B].
    fn donor_ticket(account: u32, fill: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0u32.to_le_bytes()); // Size
        bytes.extend_from_slice(&4u32.to_le_bytes()); // Version
        bytes.extend_from_slice(&(u64::from(account)).to_le_bytes());
        bytes.extend_from_slice(&[fill; 64]);
        bytes.extend_from_slice(&[0xBB; SIGNATURE_SIZE]);
        bytes
    }

    #[test]
    fn forge_inserts_app_id_before_signature() {
        let donor = DonorTicket {
            bytes: donor_ticket(123, 0xAA),
            steam_id: u64::from(123u32),
        };
        let forged = forge_ticket(1903340, &donor, Some(123)).unwrap();
        // 长度 = donor + 4.
        assert_eq!(forged.bytes.len(), donor.bytes.len() + 4);
        // 签名区 (末 128 字节) 不变.
        assert_eq!(
            &forged.bytes[forged.bytes.len() - SIGNATURE_SIZE..],
            &donor.bytes[donor.bytes.len() - SIGNATURE_SIZE..]
        );
        // 插入的 AppID 在签名区前.
        let app_slot = forged.bytes.len() - SIGNATURE_SIZE - 4;
        assert_eq!(
            u32::from_le_bytes(forged.bytes[app_slot..app_slot + 4].try_into().unwrap()),
            1903340
        );
    }

    #[test]
    fn forge_offsets_match_ost_layout() {
        let donor = DonorTicket {
            bytes: donor_ticket(123, 0xAA),
            steam_id: u64::from(123u32),
        };
        let forged = forge_ticket(42, &donor, None).unwrap();
        assert_eq!(forged.total_size, (forged.bytes.len() - 4) as u32);
        assert_eq!(forged.app_id_offset, forged.total_size - 128);
        assert_eq!(forged.steam_id_offset, 8);
        assert_eq!(forged.signature_offset, forged.app_id_offset + 4);
        assert_eq!(forged.signature_size, 128);
        assert_eq!(forged.spoof_steam_id, 123);
    }

    #[test]
    fn forge_rejects_foreign_account() {
        let donor = DonorTicket {
            bytes: donor_ticket(999, 0xAA),
            steam_id: u64::from(999u32),
        };
        // 当前账号 123, donor 是 999 → 拒.
        assert!(forge_ticket(42, &donor, Some(123)).is_none());
        // 不过滤则接受.
        assert!(forge_ticket(42, &donor, None).is_some());
    }

    #[test]
    fn forge_rejects_short_donor() {
        let donor = DonorTicket {
            bytes: vec![0xAA; 64], // 太短
            steam_id: 0,
        };
        assert!(forge_ticket(42, &donor, None).is_none());
    }

    #[test]
    fn read_steam_id_extracts_account() {
        let bytes = donor_ticket(777, 0);
        assert_eq!(read_steam_id(&bytes), Some(777));
        assert_eq!(account_id(&bytes), Some(777));
        assert_eq!(read_steam_id(&[0; 4]), None); // 太短
    }

    #[test]
    fn forge_from_pool_skips_target_app() {
        let donors = vec![
            (1903340u32, donor_ticket(123, 0xAA)), // 目标自己的票, 应跳过
            (440u32, donor_ticket(123, 0xBB)),     // 可用 donor
        ];
        let forged = forge_from_pool(1903340, &donors, Some(123)).unwrap();
        // 应该用 440 的票 forge, 签名区是 0xBB.
        assert_eq!(forged.bytes[forged.bytes.len() - 1], 0xBB);
    }

    #[test]
    fn forge_from_pool_empty_returns_none() {
        assert!(forge_from_pool(42, &[], None).is_none());
    }

    #[test]
    fn is_usable_donor_checks_length() {
        assert!(is_usable_donor(&donor_ticket(1, 0)));
        let sig_only = vec![0u8; SIGNATURE_SIZE];
        assert!(!is_usable_donor(&sig_only)); // 正好签名区, 不够
        let tiny = vec![0u8; 10];
        assert!(!is_usable_donor(&tiny));
    }

    #[test]
    fn config_store_patch_rewrites_main_app_id_field() {
        let donor = DonorTicket {
            bytes: donor_ticket(123, 0xAA),
            steam_id: u64::from(123u32),
        };
        let forged = forge_ticket(42, &donor, Some(123)).unwrap();
        let patched = patch_config_store_app_id(7_302, forged.bytes);
        assert_eq!(
            u32::from_le_bytes(
                patched[APP_ID_OFFSET..APP_ID_OFFSET + 4]
                    .try_into()
                    .unwrap()
            ),
            7_302
        );
        // 签名区保持不变.
        let sig_start = patched.len() - SIGNATURE_SIZE;
        assert_eq!(
            &patched[sig_start..],
            &donor.bytes[donor.bytes.len() - SIGNATURE_SIZE..]
        );
    }

    #[test]
    fn config_store_patch_skips_short_ticket() {
        // 刚好签名区 + 4 字节, signed_size < APP_ID_OFFSET, 不应越界改写.
        let short = vec![0xAA; SIGNATURE_SIZE + 4];
        assert_eq!(patch_config_store_app_id(42, short.clone()), short);
    }
}
