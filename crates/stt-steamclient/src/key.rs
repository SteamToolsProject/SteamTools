//! ConfigStoreGetBinary hook: 拦截 DecryptionKey 读取, 并为 SteamStub 的
//! appticket 读取补 forge 票 / 对齐票内身份.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CString};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

use stt_core::DepotId;
use stt_hook::InlineHook;
use stt_metadata::PatternStore;

use crate::verified::resolve_verified_symbol;
use crate::{DownloadCapability, DownloadCapabilityStatus, DownloadKitReport};

const SYMBOL: &str = "ConfigStoreGetBinary";
const KEY_SIZE: usize = 32;
const MAX_KEY_NAME: usize = 1024;
/// EConfigStore::k_EConfigStoreUserLocal.
const USER_LOCAL_STORE: i32 = 3;
/// 单张缓存票上限, 与 donor 上限一致.
const MAX_TICKET_BYTES: usize = 64 * 1024;
/// 票内 SteamID 偏移与最小可读长度.
const APP_TICKET_STEAM_ID_OFFSET: usize = 8;
const APP_TICKET_MIN_STEAM_ID: usize = APP_TICKET_STEAM_ID_OFFSET + 8;
/// 按子串找 DecryptionKey, 顺带接受正斜杠.
const DECRYPTION_KEY_MARK_BACK: &[u8] = b"\\DecryptionKey";
const DECRYPTION_KEY_MARK_FWD: &[u8] = b"/DecryptionKey";
/// apptickets 缓存键前缀, 反斜杠与正斜杠都接受.
const APPTICKET_PREFIX_BACK: &[u8] = b"apptickets\\";
const APPTICKET_PREFIX_FWD: &[u8] = b"apptickets/";

type ConfigStoreGetBinaryFn =
    unsafe extern "C" fn(*mut c_void, i32, *const c_char, *mut u8, u32) -> i32;

static TARGET: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ATTACHED: AtomicBool = AtomicBool::new(false);
static CALLS: AtomicU64 = AtomicU64::new(0);
static SERVED: AtomicU64 = AtomicU64::new(0);
/// 命中路径但没找到 key 或 buffer 太小.
static PATH_HIT_MISS: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_LEN: AtomicU64 = AtomicU64::new(0);
static APPTICKET_FORGED: AtomicU64 = AtomicU64::new(0);
static APPTICKET_NO_DONOR: AtomicU64 = AtomicU64::new(0);
static APPTICKET_SID_REWRITTEN: AtomicU64 = AtomicU64::new(0);
static HOOK: Mutex<Option<InlineHook>> = Mutex::new(None);
static KEYS: OnceLock<RwLock<HashMap<DepotId, [u8; KEY_SIZE]>>> = OnceLock::new();
/// 从 ConfigStoreGetBinary 参数里捕获的本地 store 指针, 供读 appticket 用.
static LOCAL_STORE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// 本次会话从 ConfigStore 读到的原生 AppTicket; 授权结束时持久化用.
static LIVE_APP_TICKETS: OnceLock<RwLock<HashMap<u32, Vec<u8>>>> = OnceLock::new();

fn live_app_tickets() -> &'static RwLock<HashMap<u32, Vec<u8>>> {
    LIVE_APP_TICKETS.get_or_init(|| RwLock::new(HashMap::new()))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DepotKeySnapshotReport {
    pub accepted: usize,
    pub rejected: usize,
}

fn keys() -> &'static RwLock<HashMap<DepotId, [u8; KEY_SIZE]>> {
    KEYS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 本会话从原函数返回里捕获到的真实 depot key; 只用于导出本机清单包.
static REAL_KEYS: OnceLock<RwLock<HashMap<DepotId, [u8; KEY_SIZE]>>> = OnceLock::new();

fn real_keys() -> &'static RwLock<HashMap<DepotId, [u8; KEY_SIZE]>> {
    REAL_KEYS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn remember_real_key(depot_id: DepotId, key: [u8; KEY_SIZE]) {
    real_keys()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(depot_id, key);
}

fn key_hex(key: &[u8; KEY_SIZE]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(KEY_SIZE * 2);
    for byte in key {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// 读取本会话从 ConfigStore 捕获到的真实 depot key (hex).
pub fn real_depot_key(depot_id: DepotId) -> Option<String> {
    if depot_id == 0 {
        return None;
    }
    real_keys()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&depot_id)
        .map(key_hex)
}

/// 先在当前线程解码完再替换快照.
pub fn replace_depot_keys(values: HashMap<DepotId, String>) -> DepotKeySnapshotReport {
    let mut decoded = HashMap::with_capacity(values.len());
    let mut report = DepotKeySnapshotReport::default();
    for (depot_id, value) in values {
        match decode_key(&value) {
            Some(key) if depot_id != 0 => {
                decoded.insert(depot_id, key);
                report.accepted += 1;
            }
            _ => report.rejected += 1,
        }
    }
    SNAPSHOT_LEN.store(decoded.len() as u64, Ordering::Relaxed);
    let mut guard = keys()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = decoded;
    report
}

pub fn is_depot_key_hook_attached() -> bool {
    ATTACHED.load(Ordering::SeqCst)
}

/// `(calls, served, path_hit_miss, snapshot_len, appticket_forged, appticket_no_donor, appticket_sid)`.
pub fn depot_key_hook_stats() -> (u64, u64, u64, u64, u64, u64, u64) {
    (
        CALLS.load(Ordering::Relaxed),
        SERVED.load(Ordering::Relaxed),
        PATH_HIT_MISS.load(Ordering::Relaxed),
        SNAPSHOT_LEN.load(Ordering::Relaxed),
        APPTICKET_FORGED.load(Ordering::Relaxed),
        APPTICKET_NO_DONOR.load(Ordering::Relaxed),
        APPTICKET_SID_REWRITTEN.load(Ordering::Relaxed),
    )
}

fn attach_config_store_hook(target: *mut c_void) -> Result<(), String> {
    let mut slot = HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hook) = slot.as_mut() {
        if !hook.is_installed() {
            // # Safety
            // 目标已在首次 attach 前验证过.
            if let Err(error) = unsafe { hook.attach() } {
                return Err(format!("depot key hook reattach 失败: {error}"));
            }
        }
        ATTACHED.store(true, Ordering::SeqCst);
        return Ok(());
    }

    // # Safety
    // DLL, RVA 和入口签名已由 resolve_verified_symbol 验证.
    let mut hook = unsafe { InlineHook::new(target, hk_config_store_get_binary as *const c_void) }
        .map_err(|error| format!("depot key hook 初始化失败: {error}"))?;
    TARGET.store(target, Ordering::SeqCst);
    if let Err(error) = unsafe { hook.attach() } {
        TARGET.store(std::ptr::null_mut(), Ordering::SeqCst);
        return Err(format!("depot key hook attach 失败: {error}"));
    }
    *slot = Some(hook);
    ATTACHED.store(true, Ordering::SeqCst);
    Ok(())
}

/// 票据 forge 需要拦 SteamStub 的 appticket 读取; 不受 depot key 数据门禁约束.
pub fn try_install_config_store_ticket_hook(patterns: &PatternStore) -> Result<(), String> {
    if is_depot_key_hook_attached() {
        return Ok(());
    }
    let target = resolve_verified_symbol(patterns, SYMBOL).map_err(|error| error.to_string())?;
    attach_config_store_hook(target)
}

/// 门禁过了才验证 DLL 并尝试挂 hook.
pub fn try_install_depot_key_hook(report: &mut DownloadKitReport, patterns: &PatternStore) {
    let Some(capability) = report
        .capabilities
        .iter_mut()
        .find(|item| item.capability == DownloadCapability::DepotKey)
    else {
        return;
    };

    if capability.status != DownloadCapabilityStatus::LogicOnly {
        return;
    }
    if is_depot_key_hook_attached() {
        capability.status = DownloadCapabilityStatus::HooksAttached;
        capability.detail = Some("depot key hook 已挂上".to_owned());
        return;
    }

    let target = match resolve_verified_symbol(patterns, SYMBOL) {
        Ok(target) => target,
        Err(error) => {
            capability.detail = Some(error.to_string());
            return;
        }
    };
    match attach_config_store_hook(target) {
        Ok(()) => {
            capability.status = DownloadCapabilityStatus::HooksAttached;
            capability.detail = Some("depot key hook 已挂上".to_owned());
        }
        Err(error) => {
            capability.detail = Some(error);
        }
    }
}

/// # Safety
/// 由已验证的原函数入口调用, 指针沿用原函数约定.
/// 不看 store 类型, 路径命中且快照里有就直接回 key.
unsafe extern "C" fn hk_config_store_get_binary(
    object: *mut c_void,
    store: i32,
    key_name: *const c_char,
    output: *mut u8,
    output_size: u32,
) -> i32 {
    CALLS.fetch_add(1, Ordering::Relaxed);
    if store == USER_LOCAL_STORE && !object.is_null() {
        LOCAL_STORE.store(object, Ordering::Relaxed);
    }
    if let Some(app_id) = parse_appticket_app_id_from_ptr(key_name) {
        return handle_appticket_request(object, store, key_name, output, output_size, app_id);
    }
    let depot_id = parse_depot_id_from_ptr(key_name);
    if let Some(depot_id) = depot_id {
        if !output.is_null() && output_size >= KEY_SIZE as u32 {
            let key = keys()
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&depot_id)
                .copied();
            if let Some(key) = key {
                std::ptr::copy_nonoverlapping(key.as_ptr(), output, KEY_SIZE);
                SERVED.fetch_add(1, Ordering::Relaxed);
                return KEY_SIZE as i32;
            }
        }
        // 命中了路径但没回 key.
        PATH_HIT_MISS.fetch_add(1, Ordering::Relaxed);
    }

    let target = TARGET.load(Ordering::SeqCst);
    if target.is_null() {
        return 0;
    }
    let got = call_original_while_unhooked(|| {
        let original: ConfigStoreGetBinaryFn = std::mem::transmute(target);
        original(object, store, key_name, output, output_size)
    })
    .unwrap_or(0);
    if let Some(depot_id) = depot_id {
        if got == KEY_SIZE as i32 && !output.is_null() && output_size >= KEY_SIZE as u32 {
            let mut key = [0u8; KEY_SIZE];
            // # Safety
            // 原函数已写入 KEY_SIZE 字节, output 可读.
            std::ptr::copy_nonoverlapping(output, key.as_mut_ptr(), KEY_SIZE);
            remember_real_key(depot_id, key);
        }
    }
    got
}

/// appticket 路径: 先拿原生结果, 已有票时对齐票内身份, 缺票时按 donor forge.
///
/// # Safety
/// 由已验证的原函数入口调用, key_name 为可读 C 字符串; output 须可写 output_size 字节.
unsafe fn handle_appticket_request(
    object: *mut c_void,
    store: i32,
    key_name: *const c_char,
    output: *mut u8,
    output_size: u32,
    app_id: u32,
) -> i32 {
    let target = TARGET.load(Ordering::SeqCst);
    if target.is_null() {
        return 0;
    }
    // # Safety
    // 补丁由 call_original_while_unhooked 在调用期间卸下.
    let got = unsafe {
        call_original_while_unhooked(|| {
            let original: ConfigStoreGetBinaryFn = std::mem::transmute(target);
            original(object, store, key_name, output, output_size)
        })
    }
    .unwrap_or(0);
    if output.is_null() || output_size == 0 {
        return got;
    }
    if got > 0 {
        let got_len = got as usize;
        if got_len <= output_size as usize && got_len >= APP_TICKET_MIN_STEAM_ID {
            // # Safety
            // output 至少 got_len 字节可写.
            let bytes = unsafe { std::slice::from_raw_parts_mut(output, got_len) };
            live_app_tickets()
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(app_id, bytes.to_vec());
            if let Some(wanted) = wanted_steam_id(app_id) {
                let current = u64::from_le_bytes(
                    bytes[APP_TICKET_STEAM_ID_OFFSET..APP_TICKET_MIN_STEAM_ID]
                        .try_into()
                        .unwrap_or([0; 8]),
                );
                if current != 0 && current != wanted {
                    bytes[APP_TICKET_STEAM_ID_OFFSET..APP_TICKET_MIN_STEAM_ID]
                        .copy_from_slice(&wanted.to_le_bytes());
                    APPTICKET_SID_REWRITTEN.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        return got;
    }
    if !crate::hooks::is_configured(app_id) {
        return got;
    }
    let Some(bytes) = crate::ipc::hooks::forge_config_store_ticket(app_id) else {
        APPTICKET_NO_DONOR.fetch_add(1, Ordering::Relaxed);
        return got;
    };
    if bytes.len() > output_size as usize {
        APPTICKET_NO_DONOR.fetch_add(1, Ordering::Relaxed);
        return got;
    }
    // # Safety
    // bytes.len() <= output_size, output 非空.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len()) };
    APPTICKET_FORGED.fetch_add(1, Ordering::Relaxed);
    bytes.len() as i32
}

/// 票内身份对齐目标: per-app SteamID 凭据优先, 其次凭据库里的 AppTicket.
fn wanted_steam_id(app_id: u32) -> Option<u64> {
    if !crate::hooks::is_configured(app_id) || crate::hooks::is_native_owned(app_id) {
        return None;
    }
    if let Some(steam_id) = stt_platform::read_steam_id(app_id) {
        if steam_id != 0 {
            return Some(steam_id);
        }
    }
    let ticket = stt_platform::read_app_ticket(app_id).ok()?;
    if ticket.len() < APP_TICKET_MIN_STEAM_ID {
        return None;
    }
    let steam_id = u64::from_le_bytes(
        ticket[APP_TICKET_STEAM_ID_OFFSET..APP_TICKET_MIN_STEAM_ID]
            .try_into()
            .ok()?,
    );
    (steam_id != 0).then_some(steam_id)
}

/// 本次会话实时读到的原生 AppTicket; 缓存未命中时现场从 ConfigStore 取.
pub(crate) fn cached_live_app_ticket(app_id: u32) -> Option<Vec<u8>> {
    if let Some(bytes) = live_app_tickets()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&app_id)
        .cloned()
    {
        return Some(bytes);
    }
    read_local_app_ticket(app_id)
}

/// 从已捕获的本地 ConfigStore 读 `apptickets\<app_id>` 缓存票.
///
/// 返回原始票字节, 由调用方做长度与账号过滤; 未捕获 store 或未 attach 时返回 None.
pub(crate) fn read_local_app_ticket(app_id: u32) -> Option<Vec<u8>> {
    if app_id == 0 || !ATTACHED.load(Ordering::SeqCst) {
        return None;
    }
    let store = LOCAL_STORE.load(Ordering::SeqCst);
    let target = TARGET.load(Ordering::SeqCst);
    if store.is_null() || target.is_null() {
        return None;
    }
    let key_name = CString::new(format!("apptickets\\{app_id}")).ok()?;
    let mut buffer = vec![0u8; MAX_TICKET_BYTES];
    // # Safety
    // 补丁由 call_original_while_unhooked 在调用期间卸下; store 指针来自
    // ConfigStoreGetBinary 参数且非空; key_name 在本作用域内有效.
    let got = unsafe {
        call_original_while_unhooked(|| {
            let original: ConfigStoreGetBinaryFn = std::mem::transmute(target);
            original(
                store,
                USER_LOCAL_STORE,
                key_name.as_ptr(),
                buffer.as_mut_ptr(),
                MAX_TICKET_BYTES as u32,
            )
        })
    }?;
    if got <= 0 || got as usize > MAX_TICKET_BYTES {
        return None;
    }
    buffer.truncate(got as usize);
    Some(buffer)
}

/// # Safety
/// 调用期间补丁已卸下, 只能调原入口.
unsafe fn call_original_while_unhooked(call: impl FnOnce() -> i32) -> Option<i32> {
    let mut slot = HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let hook = slot.as_mut()?;
    if hook.detach().is_err() {
        return None;
    }
    let result = call();
    if hook.attach().is_err() {
        ATTACHED.store(false, Ordering::SeqCst);
    }
    Some(result)
}

/// # Safety
/// key_name 须是可读的 C 字符串.
unsafe fn parse_depot_id_from_ptr(key_name: *const c_char) -> Option<DepotId> {
    let bytes = unsafe { c_string_bytes(key_name) }?;
    parse_depot_key_path(bytes)
}

/// # Safety
/// key_name 须是可读的 C 字符串.
unsafe fn parse_appticket_app_id_from_ptr(key_name: *const c_char) -> Option<u32> {
    let bytes = unsafe { c_string_bytes(key_name) }?;
    parse_appticket_path(bytes)
}

/// # Safety
/// ptr 须为 NUL 结尾的可读 C 字符串, 长度不超过 MAX_KEY_NAME.
unsafe fn c_string_bytes<'a>(ptr: *const c_char) -> Option<&'a [u8]> {
    if ptr.is_null() {
        return None;
    }
    for len in 0..=MAX_KEY_NAME {
        if unsafe { *(ptr.add(len) as *const u8) } == 0 {
            return Some(unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) });
        }
    }
    None
}

/// 解析 `apptickets\<appid>` / `apptickets/<appid>`; 大小写不敏感.
fn parse_appticket_path(path: &[u8]) -> Option<u32> {
    let rest = if path.len() >= APPTICKET_PREFIX_BACK.len()
        && path[..APPTICKET_PREFIX_BACK.len()].eq_ignore_ascii_case(APPTICKET_PREFIX_BACK)
    {
        &path[APPTICKET_PREFIX_BACK.len()..]
    } else if path.len() >= APPTICKET_PREFIX_FWD.len()
        && path[..APPTICKET_PREFIX_FWD.len()].eq_ignore_ascii_case(APPTICKET_PREFIX_FWD)
    {
        &path[APPTICKET_PREFIX_FWD.len()..]
    } else {
        return None;
    };
    if rest.is_empty() || !rest.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut value = 0u32;
    for &digit in rest {
        value = value
            .checked_mul(10)?
            .checked_add(u32::from(digit - b'0'))?;
    }
    (value != 0).then_some(value)
}

/// 找 DecryptionKey 前的数字段当 depot id, 也接受正斜杠.
fn parse_depot_key_path(path: &[u8]) -> Option<DepotId> {
    let (mark, sep) = find_bytes(path, DECRYPTION_KEY_MARK_BACK)
        .map(|pos| (pos, b'\\'))
        .or_else(|| find_bytes(path, DECRYPTION_KEY_MARK_FWD).map(|pos| (pos, b'/')))?;
    if mark == 0 {
        return None;
    }
    let before = &path[..mark];
    let separator = before.iter().rposition(|&byte| byte == sep)?;
    let depot = &before[separator + 1..];
    if depot.is_empty() || !depot.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut value = 0u32;
    for &digit in depot {
        value = value
            .checked_mul(10)?
            .checked_add(u32::from(digit - b'0'))?;
    }
    (value != 0).then_some(value)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=(haystack.len() - needle.len())).find(|&i| &haystack[i..i + needle.len()] == needle)
}

fn decode_key(value: &str) -> Option<[u8; KEY_SIZE]> {
    let bytes = value.as_bytes();
    if bytes.len() != KEY_SIZE * 2 {
        return None;
    }
    let mut key = [0u8; KEY_SIZE];
    let (pairs, _) = bytes.as_chunks::<2>();
    for (index, [hi, lo]) in pairs.iter().enumerate() {
        key[index] = hex_nibble(*hi)?
            .checked_mul(16)?
            .checked_add(hex_nibble(*lo)?)?;
    }
    Some(key)
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_decryption_key_path_returns_depot_id() {
        assert_eq!(
            parse_depot_key_path(b"depots\\228980\\DecryptionKey"),
            Some(228_980)
        );
        assert_eq!(
            parse_depot_key_path(b"Software\\Valve\\Steam\\Depots\\2453061\\DecryptionKey"),
            Some(2_453_061)
        );
    }

    #[test]
    fn forward_slash_path_is_accepted() {
        assert_eq!(
            parse_depot_key_path(b"depots/228980/DecryptionKey"),
            Some(228_980)
        );
    }

    #[test]
    fn ost_find_allows_trailing_noise_after_mark() {
        assert_eq!(
            parse_depot_key_path(b"depots\\228980\\DecryptionKey\\extra"),
            Some(228_980)
        );
    }

    #[test]
    fn non_decimal_depot_id_is_rejected() {
        assert_eq!(parse_depot_key_path(b"depots\\22x980\\DecryptionKey"), None);
    }

    #[test]
    fn zero_depot_id_is_rejected() {
        assert_eq!(parse_depot_key_path(b"depots\\0\\DecryptionKey"), None);
    }

    #[test]
    fn key_decoder_accepts_upper_and_lower_hex() {
        let key = decode_key(&"aB".repeat(KEY_SIZE)).unwrap();
        assert_eq!(key, [0xAB; KEY_SIZE]);
    }

    #[test]
    fn key_hex_round_trips_for_export() {
        let raw = [0xAB; KEY_SIZE];
        let hex = key_hex(&raw);
        assert_eq!(hex, "ab".repeat(KEY_SIZE));
        assert_eq!(decode_key(&hex), Some(raw));
    }

    #[test]
    fn key_decoder_rejects_non_hex() {
        assert!(decode_key(&"zz".repeat(KEY_SIZE)).is_none());
    }

    #[test]
    fn snapshot_rejects_bad_keys_without_retaining_text() {
        let report = replace_depot_keys(HashMap::from([
            (1, "ab".repeat(KEY_SIZE)),
            (2, "bad".to_owned()),
        ]));
        assert_eq!(report.accepted, 1);
        assert_eq!(report.rejected, 1);
        assert_eq!(SNAPSHOT_LEN.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn appticket_path_parses_both_slashes_and_case() {
        assert_eq!(parse_appticket_path(b"apptickets\\7"), Some(7));
        assert_eq!(parse_appticket_path(b"apptickets/228980"), Some(228_980));
        assert_eq!(
            parse_appticket_path(b"AppTickets\\1903340"),
            Some(1_903_340)
        );
    }

    #[test]
    fn appticket_path_rejects_noise_and_zero() {
        assert_eq!(parse_appticket_path(b"apptickets\\12x"), None);
        assert_eq!(parse_appticket_path(b"apptickets\\"), None);
        assert_eq!(parse_appticket_path(b"apptickets\\0"), None);
        assert_eq!(parse_appticket_path(b"apptickets\\42\\extra"), None);
        assert_eq!(parse_appticket_path(b"other\\42"), None);
        assert_eq!(parse_appticket_path(b""), None);
    }
}
