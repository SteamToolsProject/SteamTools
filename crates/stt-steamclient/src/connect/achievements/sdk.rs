//! Steamworks flat API v013. 所有指针只在助手主线程的 SDK 会话内有效.
use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_void, CStr, CString};
use std::time::{Duration, Instant};

use stt_platform::DynamicLibrary;

use super::super::{CallbackMsg, SteamApi};
use super::{AchievementSnapshot, Client, Row, MAX_ROWS};
use crate::stats_schema::display;

type Interface = *mut c_void;
type Accessor = unsafe extern "C" fn() -> Interface;
type Number = unsafe extern "C" fn(Interface) -> u32;
type Check = unsafe extern "C" fn(Interface) -> bool;
type Name = unsafe extern "C" fn(Interface, u32) -> *const c_char;
type Attribute = unsafe extern "C" fn(Interface, *const c_char, *const c_char) -> *const c_char;
type Get = unsafe extern "C" fn(Interface, *const c_char, *mut bool, *mut u32) -> bool;
type Set = unsafe extern "C" fn(Interface, *const c_char) -> bool;

struct StatsApi {
    stats: Accessor,
    utils: Accessor,
    apps: Accessor,
    app_id: Number,
    subscribed: Check,
    count: Number,
    name: Name,
    attribute: Attribute,
    get: Get,
    set: Set,
    clear: Set,
    store: Check,
}

impl StatsApi {
    fn load(lib: &DynamicLibrary) -> Result<Self, &'static str> {
        macro_rules! sym {
            ($name:literal, $ty:ty) => {
                std::mem::transmute::<*const c_void, $ty>(lib.symbol($name).ok_or($name)?)
            };
        }
        // # Safety
        // 签名对应 steam_api_flat.h, 会话持有加载这些符号的同一份库.
        unsafe {
            Ok(Self {
                stats: sym!("SteamAPI_SteamUserStats_v013", Accessor),
                utils: sym!("SteamAPI_SteamUtils_v010", Accessor),
                apps: sym!("SteamAPI_SteamApps_v008", Accessor),
                app_id: sym!("SteamAPI_ISteamUtils_GetAppID", Number),
                subscribed: sym!("SteamAPI_ISteamApps_BIsSubscribed", Check),
                count: sym!("SteamAPI_ISteamUserStats_GetNumAchievements", Number),
                name: sym!("SteamAPI_ISteamUserStats_GetAchievementName", Name),
                attribute: sym!(
                    "SteamAPI_ISteamUserStats_GetAchievementDisplayAttribute",
                    Attribute
                ),
                get: sym!("SteamAPI_ISteamUserStats_GetAchievementAndUnlockTime", Get),
                set: sym!("SteamAPI_ISteamUserStats_SetAchievement", Set),
                clear: sym!("SteamAPI_ISteamUserStats_ClearAchievement", Set),
                store: sym!("SteamAPI_ISteamUserStats_StoreStats", Check),
            })
        }
    }
}

pub(super) struct Session {
    api: SteamApi,
    funcs: StatsApi,
    stats: Interface,
    pipe: i32,
    app_id: u32,
    labels: HashMap<String, display::Display>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // # Safety
        // 仅在初始化成功后构造会话, 退出前关闭一次.
        unsafe { (self.api.shutdown)() };
    }
}

impl Session {
    pub(super) fn open(app_id: u32) -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|_| "找不到成就助手")?;
        let dir = exe.parent().ok_or("找不到助手目录")?;
        let library = DynamicLibrary::load(&dir.join("steam_api64.dll"))
            .map_err(|_| "无法加载 Steamworks 运行库")?;
        let funcs = StatsApi::load(&library).map_err(|_| "运行库缺少成就接口")?;
        let api = SteamApi::from_library(library).map_err(|_| "Steamworks 运行库不兼容")?;
        api.init()
            .map_err(|_| "Steam 初始化失败，请检查登录状态和游戏许可。")?;
        // # Safety
        // SteamAPI 已初始化. 回调泵和统计接口只属于这个短期进程.
        let (stats, pipe) = unsafe {
            (api.manual_dispatch_init)();
            ((funcs.stats)(), (api.get_hsteam_pipe)())
        };
        let mut session = Self {
            api,
            funcs,
            stats,
            pipe,
            app_id,
            labels: HashMap::new(),
        };
        if stats.is_null() || pipe == 0 {
            return Err("成就服务未就绪，请稍后重试。".into());
        }
        // 助手在数据目录的 connect 子目录下. 只读取定义, 不读取其他用户的存档.
        if let Some(root) = dir.parent().and_then(|data| data.parent()) {
            let locale = stt_platform::user_interface_language().unwrap_or_default();
            session.labels = display::load(root, app_id, &locale);
        }
        Ok(session)
    }

    fn account(&self) -> Result<(u64, bool), String> {
        // # Safety
        // 访问器来自已初始化的同一会话, 检查每个接口再使用.
        unsafe {
            let user = (self.api.steam_user)();
            if user.is_null() {
                return Err("Steam 用户接口未就绪，请稍后重新读取。".into());
            }
            let account = (self.api.get_steam_id)(user);
            if account == 0 {
                return Err("无法识别当前账号，请先登录 Steam。".into());
            }
            let utils = (self.funcs.utils)();
            let apps = (self.funcs.apps)();
            if utils.is_null() || (self.funcs.app_id)(utils) != self.app_id {
                return Err("Steam 返回的游戏与所选游戏不一致。".into());
            }
            if apps.is_null() || !(self.funcs.subscribed)(apps) {
                return Err("当前账号没有该游戏的可用许可。".into());
            }
            // BLoggedOn 只表示是否连上服务器, 离线账号仍可读取 SDK 缓存.
            Ok((account, (self.api.logged_on)(user) != 0))
        }
    }

    fn attribute(&self, id: &CStr, key: &CStr) -> String {
        // # Safety
        // 立即复制 SDK 持有的字符串, 不跨调用保留指针.
        unsafe {
            let ptr = (self.funcs.attribute)(self.stats, id.as_ptr(), key.as_ptr());
            if ptr.is_null() {
                return String::new();
            }
            CStr::from_ptr(ptr)
                .to_string_lossy()
                .chars()
                .take(512)
                .collect()
        }
    }

    fn stored_result(&self) -> Option<i32> {
        // # Safety
        // 每条回调都在释放前读取, 不依赖参数的对齐或尾部填充.
        unsafe {
            (self.api.manual_dispatch_run_frame)(self.pipe);
            let mut msg = CallbackMsg {
                steam_user: 0,
                callback_id: 0,
                param: std::ptr::null_mut(),
                param_size: 0,
            };
            while (self.api.manual_dispatch_get_next)(self.pipe, &mut msg) != 0 {
                let result =
                    if msg.callback_id == 1102 && !msg.param.is_null() && msg.param_size >= 12 {
                        let data = std::slice::from_raw_parts(msg.param, 12);
                        stored_callback(self.app_id, msg.callback_id, data)
                    } else {
                        None
                    };
                (self.api.manual_dispatch_free_last)(self.pipe);
                if result.is_some() {
                    return result;
                }
            }
        }
        None
    }
}

// UserStatsStored_t = k_iSteamUserStatsCallbacks + 2, uint64 GameID, EResult.
fn stored_callback(app_id: u32, callback: i32, data: &[u8]) -> Option<i32> {
    if callback != 1102 || u64::from_le_bytes(data.get(..8)?.try_into().ok()?) != u64::from(app_id)
    {
        return None;
    }
    Some(i32::from_le_bytes(data.get(8..12)?.try_into().ok()?))
}

impl Client for Session {
    fn snapshot(&self) -> Result<AchievementSnapshot, String> {
        let (account, online) = self.account()?;
        // # Safety
        // v013 在初始化时加载当前用户统计. 下标由 SDK 返回的数量限定.
        let count = unsafe { (self.funcs.count)(self.stats) };
        if count as usize > MAX_ROWS {
            return Err("成就数量超过编辑器上限".into());
        }
        let mut rows = Vec::with_capacity(count as usize);
        let mut seen = HashSet::new();
        let default = display::Display::default();
        for index in 0..count {
            // # Safety
            // 名称是 SDK 的 NUL 结尾字符串. 输出参数指向本次调用的局部变量.
            let mut unlocked = false;
            let mut time = 0;
            let key = unsafe {
                let name = (self.funcs.name)(self.stats, index);
                if name.is_null() {
                    return Err("无法读取成就标识".into());
                }
                let key = CStr::from_ptr(name).to_owned();
                if !(self.funcs.get)(self.stats, key.as_ptr(), &mut unlocked, &mut time) {
                    return Err("成就数据未就绪，请稍后重新读取。".into());
                }
                key
            };
            let id = key.to_str().map_err(|_| "无法解析成就标识")?.to_owned();
            if id.is_empty() || id.len() > 512 || !seen.insert(id.clone()) {
                return Err("成就标识无效或重复".into());
            }
            let labels = self.labels.get(&id).unwrap_or(&default);
            rows.push(Row {
                restricted: labels.restricted,
                id,
                name: labels.name.resolve(|| self.attribute(&key, c"name")),
                description: labels.description.resolve(|| self.attribute(&key, c"desc")),
                unlocked,
                time,
            });
        }
        let (current, still_online) = self.account()?;
        if current != account {
            return Err(super::STALE.into());
        }
        Ok(AchievementSnapshot {
            app_id: self.app_id,
            account,
            online: online && still_online,
            rows,
        })
    }

    fn set(&self, id: &str, unlocked: bool) -> bool {
        let Ok(key) = CString::new(id) else {
            return false;
        };
        let update = if unlocked {
            self.funcs.set
        } else {
            self.funcs.clear
        };
        // # Safety
        // 仅对重新枚举并校验过的名称调用, 字符串在调用期间有效.
        unsafe { update(self.stats, key.as_ptr()) }
    }

    fn store(&self, account: u64) -> Result<(), String> {
        let (current, online) = self.account()?;
        if current != account {
            return Err(super::STALE.into());
        }
        if !online {
            return Err(super::DISCONNECTED.into());
        }
        // # Safety
        // 同一会话只提交一次, 随后等待对应游戏的保存回调.
        if !unsafe { (self.funcs.store)(self.stats) } {
            return Err("Steam 未接受保存请求，请稍后重新读取核对。".into());
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            match self.stored_result() {
                Some(1) => return Ok(()),
                Some(code) => return Err(format!("Steam 保存失败（{code}），请重新读取核对。")),
                None => std::thread::sleep(Duration::from_millis(25)),
            }
        }
        Err("等待 Steam 保存回执超时，结果未知，请重新读取核对。".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_sdk_exports_the_required_interfaces() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/steam_api64.dll");
        let lib = DynamicLibrary::load(&path.canonicalize().unwrap()).unwrap();
        StatsApi::load(&lib).unwrap();
        SteamApi::from_library(lib).unwrap();
    }

    #[test]
    fn only_accepts_complete_store_callbacks_for_this_game() {
        let mut data = 42u64.to_le_bytes().to_vec();
        data.extend(8i32.to_le_bytes());
        assert_eq!(stored_callback(42, 1102, &data), Some(8));
        assert_eq!(stored_callback(42, 1102, &data[..11]), None);
        assert_eq!(stored_callback(42, 1103, &data), None);
        assert_eq!(stored_callback(7, 1102, &data), None);
    }
}
