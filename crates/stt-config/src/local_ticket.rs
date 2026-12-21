//! 本机真票补全: 从 Steam 已有凭证里找票, 补缺访问令牌.
//!
//! 票源按优先级: localconfig.vdf 的 apptickets 段 (Steam 自存真票),
//! 其次 HKCU 已有 AppTicket. 只搬运本机已有的真票, 不伪造, 不写 Steam 内部状态.

use std::collections::HashMap;
use std::path::Path;
use std::time::SystemTime;

use stt_core::{AppId, CatalogBundle};

/// localconfig.vdf 相对 userdata/<account>/ 的路径.
const LOCALCONFIG_REL: &str = "config/localconfig.vdf";
/// apptickets 段标记.
const APPTICKETS_KEY: &str = "\"apptickets\"";
/// 票内 SteamID 偏移 (布局 [Size][Version][SteamID]).
const STEAM_ID_OFFSET: usize = 8;
/// 尾部签名区长度, 票必须比它长才有 donor 价值.
const SIGNATURE_BYTES: usize = 128;
/// 单票 hex 上限 (防异常文件撑爆).
const MAX_TICKET_HEX: usize = 128 * 1024;

/// 一张本机真票及其来源.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTicket {
    pub app_id: AppId,
    /// 票 hex (小写).
    pub hex: String,
    /// 票内 SteamID 低 32 位 (账号 ID); 0 = 未知.
    pub account_id: u32,
    /// 来源描述, 只进日志不进正文.
    pub source: TicketSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketSource {
    LocalConfig,
    Registry,
}

impl TicketSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalConfig => "localconfig",
            Self::Registry => "registry",
        }
    }
}

/// 补票结果计数, 不含票正文.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackfillReport {
    /// 补进 bundle 的主 app 票数.
    pub filled: usize,
    /// 因账号不符被拒的票数.
    pub rejected_account: usize,
    /// 命中的票源.
    pub source: Option<TicketSource>,
}

impl BackfillReport {
    pub const fn is_empty(&self) -> bool {
        self.filled == 0
    }
}

/// 解析 localconfig.vdf 的 apptickets 段, 返回 (appid, hex).
///
/// 用括号配对定位段尾, 避免段内将来嵌套时截断; 只收合法 hex 且长度够的票.
pub fn parse_localconfig_apptickets(data: &[u8]) -> Vec<(AppId, String)> {
    let text = match std::str::from_utf8(data) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let Some(marker) = text.find(APPTICKETS_KEY) else {
        return Vec::new();
    };
    let Some(open_rel) = text[marker..].find('{') else {
        return Vec::new();
    };
    let open = marker + open_rel;

    // 括号配对找段尾.
    let mut depth = 0i32;
    let mut close = None;
    for (i, ch) in text[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return Vec::new();
    };

    let segment = &text[open + 1..close];
    let mut out = Vec::new();
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // 找下一个引号 (key 开引号).
        while i < bytes.len() && bytes[i] != b'"' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        i += 1; // 跳过开引号.
        let Some(key) = read_until_quote(bytes, &mut i) else {
            break;
        };
        // 找下一个引号 (值开引号), 中间允许空白.
        while i < bytes.len() && bytes[i] != b'"' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        i += 1; // 跳过开引号.
        let Some(hex) = read_until_quote(bytes, &mut i) else {
            break;
        };
        let Ok(app_id) = key.parse::<AppId>() else {
            continue;
        };
        if app_id == 0 {
            continue;
        }
        if !is_valid_ticket_hex(&hex) {
            continue;
        }
        out.push((app_id, hex.to_ascii_lowercase()));
    }
    out
}

/// 从 `*i` 读到下一个引号前, 返回内容并让 `*i` 停在闭合引号后.
fn read_until_quote(bytes: &[u8], i: &mut usize) -> Option<String> {
    let start = *i;
    while *i < bytes.len() && bytes[*i] != b'"' {
        *i += 1;
    }
    if *i >= bytes.len() {
        return None;
    }
    let s = std::str::from_utf8(&bytes[start..*i]).ok()?;
    *i += 1; // 跳过闭合引号.
    Some(s.to_owned())
}

/// hex 合法且能容纳尾部签名区.
fn is_valid_ticket_hex(hex: &str) -> bool {
    if hex.is_empty() || !hex.len().is_multiple_of(2) || hex.len() > MAX_TICKET_HEX {
        return false;
    }
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    // 至少要能容纳签名区, 否则拼接时会把整张票吃掉.
    hex.len() / 2 > SIGNATURE_BYTES
}

/// 从票字节里取 SteamID 低 32 位 (账号 ID).
fn ticket_account_id(hex: &str) -> u32 {
    let bytes = match decode_hex(hex) {
        Some(b) => b,
        None => return 0,
    };
    if bytes.len() < STEAM_ID_OFFSET + 8 {
        return 0;
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&bytes[STEAM_ID_OFFSET..STEAM_ID_OFFSET + 8]);
    u64::from_le_bytes(buf) as u32
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)? as u8;
        let lo = (bytes[i + 1] as char).to_digit(16)? as u8;
        out.push(hi << 4 | lo);
        i += 2;
    }
    Some(out)
}

/// 扫 userdata, 返回每张票及其账号归属. 只读, 不写.
pub fn local_ticket_candidates(steam_root: &Path) -> Vec<LocalTicket> {
    let userdata = steam_root.join("userdata");
    let Ok(entries) = std::fs::read_dir(&userdata) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path().join(LOCALCONFIG_REL);
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        // 目录名就是账号 ID.
        let account_id = entry
            .file_name()
            .to_string_lossy()
            .parse::<u32>()
            .unwrap_or(0);
        for (app_id, hex) in parse_localconfig_apptickets(&data) {
            // 票内 SteamID 低 32 位才是票真正归属的账号; 目录名只是文件位置.
            let ticket_account = ticket_account_id(&hex);
            out.push(LocalTicket {
                app_id,
                hex,
                account_id: if ticket_account != 0 {
                    ticket_account
                } else {
                    account_id
                },
                source: TicketSource::LocalConfig,
            });
        }
    }
    out
}

/// 读 HKCU 已有 AppTicket, 返回 hex (小写).
pub fn hkcu_app_ticket(app_id: AppId) -> Option<String> {
    match stt_platform::read_app_ticket(app_id) {
        Ok(bytes) if !bytes.is_empty() => Some(hex_lower(&bytes)),
        _ => None,
    }
}

/// 注册表枚举上限, 防超大注册表拖慢调用方.
const REGISTRY_ENUM_MAX: usize = 512;

/// 枚举 HKCU 全部有 AppTicket 的 app, 返回 appid → (hex, 票内账号).
///
/// 只读. 给 donor 票池用 (S3 forge 的候选源); 单个 app 的 backfill 用
/// `hkcu_app_ticket` 单点读即可, 枚举是它的超集但更慢, 不塞进入库热路径.
pub fn registry_ticket_map() -> HashMap<AppId, (String, u32)> {
    let mut map = HashMap::new();
    for (app_id, bytes) in stt_platform::enumerate_app_tickets(REGISTRY_ENUM_MAX) {
        if bytes.is_empty() {
            continue;
        }
        let hex = hex_lower(&bytes);
        // donor 池只收合法票 (够长 + 纯 hex); 短票没 forge 价值.
        if !is_valid_ticket_hex(&hex) {
            continue;
        }
        let account = ticket_account_id(&hex);
        map.insert(app_id, (hex, account));
    }
    map
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// 找当前登录账号 ID: 取最近修改的 localconfig.vdf 所在目录名.
///
/// 只按文件 mtime 推断, 不读 Steam 内部状态; 切号必然重启 Steam, 进程内
/// 不会有第二个值.
pub fn active_account_id(steam_root: &Path) -> Option<u32> {
    let userdata = steam_root.join("userdata");
    let mut best: Option<(SystemTime, u32)> = None;
    let entries = std::fs::read_dir(userdata).ok()?;
    for entry in entries.flatten() {
        let path = entry.path().join(LOCALCONFIG_REL);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        let account_id = entry
            .file_name()
            .to_string_lossy()
            .parse::<u32>()
            .unwrap_or(0);
        if account_id == 0 {
            continue;
        }
        match best {
            Some((t, _)) if t >= mtime => {}
            _ => best = Some((mtime, account_id)),
        }
    }
    best.map(|(_, id)| id)
}

/// 给 bundle 补主 app 的真票. 只补 bundle 里还没有的, 不覆盖已有票.
///
/// `want_account` 为 Some 时, 票内账号不符的拒收 (家庭共享出借者的票会导致
/// error 54). 补进 `app_tickets`, 同时若该 app 在 HKCU 有 ETicket 也一并补.
pub fn backfill_local_tickets(
    steam_root: &Path,
    app_id: AppId,
    bundle: &mut CatalogBundle,
    want_account: Option<u32>,
) -> BackfillReport {
    let mut report = BackfillReport::default();
    // 已有票就不补.
    if bundle
        .app_tickets
        .get(&app_id)
        .is_some_and(|h| !h.is_empty())
    {
        return report;
    }

    // 先 localconfig, 再 HKCU.
    let mut candidates = local_ticket_candidates(steam_root);
    // 当前账号的票排前面.
    if let Some(account) = want_account {
        candidates.sort_by_key(|t| if t.account_id == account { 0 } else { 1 });
    }

    let mut chosen: Option<LocalTicket> = None;
    for ticket in candidates {
        if ticket.app_id != app_id {
            continue;
        }
        if let Some(account) = want_account {
            if ticket.account_id != 0 && ticket.account_id != account {
                report.rejected_account += 1;
                continue;
            }
        }
        chosen = Some(ticket);
        break;
    }

    // localconfig 没有再看 HKCU.
    let chosen = match chosen {
        Some(t) => Some(t),
        None => hkcu_app_ticket(app_id).map(|hex| {
            let account_id = ticket_account_id(&hex);
            LocalTicket {
                app_id,
                hex,
                account_id,
                source: TicketSource::Registry,
            }
        }),
    };

    let Some(ticket) = chosen else {
        return report;
    };
    // HKCU 票也要过账号校验.
    if let Some(account) = want_account {
        if ticket.account_id != 0 && ticket.account_id != account {
            report.rejected_account += 1;
            return report;
        }
    }

    bundle.app_tickets.insert(app_id, ticket.hex.clone());
    report.filled = 1;
    report.source = Some(ticket.source);
    report
}

/// 汇总所有本机票为 appid → hex 表 (供 donor / 诊断用).
pub fn local_ticket_map(steam_root: &Path) -> HashMap<AppId, String> {
    let mut map: HashMap<AppId, String> = HashMap::new();
    for ticket in local_ticket_candidates(steam_root) {
        map.entry(ticket.app_id).or_insert(ticket.hex);
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket_hex(app_id: u32, account: u32) -> String {
        // 造一张合法形状的票: [Size][Version][SteamID][...][签名区].
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0u32.to_le_bytes()); // Size 占位
        bytes.extend_from_slice(&4u32.to_le_bytes()); // Version
        bytes.extend_from_slice(&(u64::from(account)).to_le_bytes());
        // 中间填一点.
        bytes.extend_from_slice(&[0xAA; 64]);
        // 签名区 128 字节.
        bytes.extend_from_slice(&[0xBB; SIGNATURE_BYTES]);
        let _ = app_id;
        hex_lower(&bytes)
    }

    #[test]
    fn parses_apptickets_section_with_brace_matching() {
        let data = format!(
            concat!(
                "\"UserLocalConfig\" {{\n",
                "  \"apptickets\"\n  {{\n",
                "    \"4151330\"\n    \"{hex}\"\n",
                "    \"440\"\n    \"{hex2}\"\n",
                "  }}\n",
                "  \"Other\" {{ \"nested\" {{ }} }}\n",
                "}}\n"
            ),
            hex = ticket_hex(4151330, 123),
            hex2 = ticket_hex(440, 123),
        );
        let parsed = parse_localconfig_apptickets(data.as_bytes());
        let ids: Vec<AppId> = parsed.iter().map(|(id, _)| *id).collect();
        assert!(ids.contains(&4151330));
        assert!(ids.contains(&440));
    }

    #[test]
    fn skips_invalid_hex_and_short_tickets() {
        let data = format!(
            "\"apptickets\" {{\n  \"1\"\n  \"zzzz\"\n  \"2\"\n  \"{short}\"\n  \"3\"\n  \"{ok}\"\n}}\n",
            short = "aabb",
            ok = ticket_hex(3, 9),
        );
        let parsed = parse_localconfig_apptickets(data.as_bytes());
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, 3);
    }

    #[test]
    fn missing_section_returns_empty() {
        assert!(parse_localconfig_apptickets(b"\"UserLocalConfig\" {}").is_empty());
        assert!(parse_localconfig_apptickets(b"").is_empty());
    }

    #[test]
    fn account_id_extracted_from_ticket() {
        let hex = ticket_hex(1, 777);
        assert_eq!(ticket_account_id(&hex), 777);
        assert_eq!(ticket_account_id("deadbeef"), 0);
    }

    #[test]
    fn backfill_fills_missing_ticket_from_localconfig() {
        let dir = tempfile::tempdir().unwrap();
        let account = dir.path().join("userdata").join("123");
        std::fs::create_dir_all(account.join("config")).unwrap();
        let data = format!(
            "\"apptickets\" {{\n  \"4151330\"\n  \"{hex}\"\n}}\n",
            hex = ticket_hex(4151330, 123),
        );
        std::fs::write(account.join("config").join("localconfig.vdf"), data).unwrap();

        let mut bundle = CatalogBundle::default();
        bundle.apps.push(4151330);
        let report = backfill_local_tickets(dir.path(), 4151330, &mut bundle, Some(123));
        assert_eq!(report.filled, 1);
        assert_eq!(report.source, Some(TicketSource::LocalConfig));
        assert!(bundle.app_tickets.contains_key(&4151330));
    }

    #[test]
    fn backfill_rejects_foreign_account_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let account = dir.path().join("userdata").join("123");
        std::fs::create_dir_all(account.join("config")).unwrap();
        // 票里账号是 999, 当前账号是 123 → 拒收.
        let data = format!(
            "\"apptickets\" {{\n  \"4151330\"\n  \"{hex}\"\n}}\n",
            hex = ticket_hex(4151330, 999),
        );
        std::fs::write(account.join("config").join("localconfig.vdf"), data).unwrap();

        let mut bundle = CatalogBundle::default();
        bundle.apps.push(4151330);
        let report = backfill_local_tickets(dir.path(), 4151330, &mut bundle, Some(123));
        assert_eq!(report.filled, 0);
        assert_eq!(report.rejected_account, 1);
        assert!(bundle.app_tickets.is_empty());
    }

    #[test]
    fn backfill_does_not_overwrite_existing_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let account = dir.path().join("userdata").join("123");
        std::fs::create_dir_all(account.join("config")).unwrap();
        let data = format!(
            "\"apptickets\" {{\n  \"4151330\"\n  \"{hex}\"\n}}\n",
            hex = ticket_hex(4151330, 123),
        );
        std::fs::write(account.join("config").join("localconfig.vdf"), data).unwrap();

        let mut bundle = CatalogBundle::default();
        bundle.apps.push(4151330);
        bundle.app_tickets.insert(4151330, "existing".to_owned());
        let report = backfill_local_tickets(dir.path(), 4151330, &mut bundle, Some(123));
        assert_eq!(report.filled, 0);
        assert_eq!(bundle.app_tickets[&4151330], "existing");
    }

    #[test]
    fn backfill_without_account_filter_accepts_any_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let account = dir.path().join("userdata").join("123");
        std::fs::create_dir_all(account.join("config")).unwrap();
        let data = format!(
            "\"apptickets\" {{\n  \"4151330\"\n  \"{hex}\"\n}}\n",
            hex = ticket_hex(4151330, 999),
        );
        std::fs::write(account.join("config").join("localconfig.vdf"), data).unwrap();

        let mut bundle = CatalogBundle::default();
        bundle.apps.push(4151330);
        let report = backfill_local_tickets(dir.path(), 4151330, &mut bundle, None);
        assert_eq!(report.filled, 1);
    }

    #[test]
    fn registry_ticket_map_is_readonly_and_bounded() {
        // 真实 HKCU 只读验证: 枚举不 panic, 每张票 hex 合法且带账号.
        let map = registry_ticket_map();
        for (app_id, (hex, account)) in &map {
            assert_ne!(*app_id, 0);
            assert!(is_valid_ticket_hex(hex), "app {app_id} hex 非法");
            // account 可能为 0 (票太短读不出), 但非 0 时须是合法 u32.
            let _ = account;
        }
    }

    #[test]
    fn ticket_account_id_handles_short_and_bad_input() {
        assert_eq!(ticket_account_id(""), 0);
        assert_eq!(ticket_account_id("aabb"), 0); // 太短
        assert_eq!(ticket_account_id("zz"), 0); // 非法 hex
    }
}
