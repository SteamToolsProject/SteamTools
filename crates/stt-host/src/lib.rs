//! 宿主 DLL 入口, DllMain 只起工作线程.

// crate 名由产物 DLL 决定, 只能用 allow, expect 会报 unfulfilled.
#![allow(non_snake_case)]

mod achievements;
mod connect_bundle;
mod host_log;
#[cfg(feature = "download-request-code")]
mod manifest_code;

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use host_log::{HostLogLevel, HostLogger};
use stt_catalog::{
    ensure_community_snapshots, CaigamerCatalogProvider, CatalogError, CatalogLimits,
    CatalogProvider, CatalogProviderChain, CatalogTraceEntry, CatalogTraceOutcome,
    CatmisteamCatalogProvider, CommunityCatalogProvider, CommunitySnapshotState,
    CustomHttpCatalogProvider, MockCatalogProvider, ProviderErrorKind,
};
use stt_config::{
    add_dlcs_to_library, add_to_library_with_mode, apply_intent, dlc_candidates,
    import_local_texts, list_related_dlcs, remove_from_library, CatalogDlcMode, CatalogMode,
    CatalogSection, ConfigIntent, ConfigSnapshot, ConfigState, DlcCandidates, DlcExpandOptions,
    HostConfig, LuaCatalogProvider, LuaHttpClient, LuaHttpErrorKind, LuaHttpMethod, LuaHttpRequest,
    LuaHttpResponse, MissingDownloadData, PatternSection, StoreAccelEgress, StoreAccelSection,
    ToolId,
};
use stt_core::{AppId, AppRules};
use stt_steamclient::ipc_hooks::{IpcInstallReport, IpcInstallStatus};
use stt_steamclient::{LicenseQueue, UiLicenseAction};
use stt_steamui::{StorePendingJob, UiInfobar, UiTone};

static LICENSE_QUEUE: OnceLock<Arc<LicenseQueue>> = OnceLock::new();
/// 配置内 app 集合, CheckAppOwnership 只读这份.
static CONFIGURED_APPS: OnceLock<Arc<RwLock<HashSet<AppId>>>> = OnceLock::new();
static LIBRARY_UX: OnceLock<stt_steamui::LibraryUx> = OnceLock::new();
/// 只在 init 工作线程中创建.
static HOST_LOGGER: OnceLock<HostLogger> = OnceLock::new();
/// 后台 worker 写, 配置页快照读.
static UPDATE_STATUS: OnceLock<Mutex<String>> = OnceLock::new();
/// 面板与入库共用的最近操作文案.
static SHARED_NOTE: OnceLock<Arc<Mutex<String>>> = OnceLock::new();
static STORE_ACCEL_RUNTIME: OnceLock<Mutex<StoreAccelRuntime>> = OnceLock::new();

#[derive(Default)]
struct StoreAccelRuntime {
    generation: u64,
    active: Option<StoreAccelInstance>,
}

struct StoreAccelInstance {
    generation: u64,
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn store_accel_runtime() -> &'static Mutex<StoreAccelRuntime> {
    STORE_ACCEL_RUNTIME.get_or_init(|| Mutex::new(StoreAccelRuntime::default()))
}

fn license_queue() -> Option<Arc<LicenseQueue>> {
    LICENSE_QUEUE.get().map(Arc::clone)
}

fn library_ux() -> &'static stt_steamui::LibraryUx {
    LIBRARY_UX.get_or_init(stt_steamui::LibraryUx::new)
}

fn configured_apps() -> Option<Arc<RwLock<HashSet<AppId>>>> {
    CONFIGURED_APPS.get().map(Arc::clone)
}

/// package0 要同时覆盖主 app 与全部 depot, 只注入 app 会显示 0 B.
fn package_ids_from_state(state: &ConfigState) -> Vec<AppId> {
    state.with_rules(|rules| {
        let mut ids = HashSet::new();
        for app_id in rules.owned_iter() {
            ids.insert(app_id);
            for &depot_id in rules.app_depots(app_id) {
                ids.insert(depot_id);
            }
        }
        for (depot_id, _) in rules.depot_keys_iter() {
            ids.insert(depot_id);
        }
        let mut out: Vec<AppId> = ids.into_iter().collect();
        out.sort_unstable();
        out
    })
}

/// 单次入库要写入 package0 的 id: 主 app + 其 depot.
fn package_ids_for_app(state: &ConfigState, app_id: AppId) -> Vec<AppId> {
    state.with_rules(|rules| {
        let mut ids = vec![app_id];
        for &depot_id in rules.app_depots(app_id) {
            if depot_id != app_id && !ids.contains(&depot_id) {
                ids.push(depot_id);
            }
        }
        ids.sort_unstable();
        ids
    })
}

fn sync_configured_from_state(state: &ConfigState, steam_root: &Path) {
    // 先收集 id 再锁一次, 持写锁再调 set_configured_apps 会自死锁.
    let ids = package_ids_from_state(state);
    let forced_denuvo: Vec<AppId> = state.with_rules(|rules| rules.forced_denuvo_iter().collect());
    stt_steamclient::set_forced_denuvo_apps(forced_denuvo);
    let stats_steam_ids: Vec<(AppId, u64)> =
        state.with_rules(|rules| rules.stats_steam_ids_iter().collect());
    stt_steamclient::replace_stats_steam_ids(stats_steam_ids);
    let legacy_keys: Vec<(AppId, String)> = state.with_rules(|rules| {
        rules
            .legacy_cd_keys_iter()
            .map(|(app_id, key)| (app_id, key.to_owned()))
            .collect()
    });
    stt_steamclient::replace_legacy_cd_keys(legacy_keys);
    let host = state.host();
    stt_steamclient::set_presence_broadcast(host.presence.display != "none");
    let family_app_ids = if host.family_share.enabled {
        host.family_share.appids.clone()
    } else {
        Vec::new()
    };
    stt_steamclient::replace_family_share_apps(family_app_ids);
    stt_steamclient::configure_stats(host.stats.enable_api, steam_root);
    stt_steamclient::sync_cloud_apps(ids.iter().copied());
    stt_steamclient::configure_cloud(
        host.cloud.enabled,
        host.cloud.normalized_mode(),
        &host.cloud.root,
        steam_root,
    );
    stt_steamclient::configure_inject(
        host.inject.enabled,
        &host.inject.library_x64,
        &host.inject.library_x86,
        steam_root,
    );
    sync_connect_from_state(state, steam_root);
    if let Some(set) = configured_apps() {
        {
            let mut g = set
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.clear();
            g.extend(ids.iter().copied());
        }
        // 直写 HashSet 不走 set/add API, 必须手动刷 forge 闸门.
        stt_steamclient::refresh_configured_gate();
    } else {
        // runtime 未注册时仍推一份给 hooks 侧.
        stt_steamclient::set_configured_apps(ids);
    }
}

static CONNECT_WORKER_RUNNING: AtomicBool = AtomicBool::new(false);

/// 把 `[connect]` 与联机开关同步给 Steam 适配层; 开着就确保后台泵在跑.
fn sync_connect_from_state(state: &ConfigState, steam_root: &Path) {
    let connect = &state.host().connect;
    let enabled = state.tools().is_enabled(ToolId::Connect);
    let connect_dir = stt_platform::data_dir(steam_root).join("connect");
    stt_steamclient::set_connect_library_path(Some(connect_dir.join("steam_api64.dll")));
    stt_steamclient::set_connect_tun_library_path(Some(connect_dir.join("wintun.dll")));
    stt_steamclient::set_connect_helper_path(Some(
        connect_dir.join(stt_steamclient::CONNECT_HELPER_FILE_NAME),
    ));
    stt_steamclient::configure_connect(stt_steamclient::ConnectConfig {
        enabled,
        mode: connect.mode.clone(),
        bind_port: connect.bind_port,
        local_port: connect.local_port,
        room_name: connect.room_name.clone(),
        publish: connect.publish,
        remote_port: connect.remote_port,
    });
    if !enabled {
        return;
    }
    ensure_connect_worker(steam_root);
}

fn ensure_connect_worker(steam_root: &Path) {
    if CONNECT_WORKER_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    if !spawn_connect_worker(steam_root) {
        CONNECT_WORKER_RUNNING.store(false, Ordering::Release);
    }
}

fn apply_ui_license_action(action: UiLicenseAction) {
    let ux = library_ux();
    match action {
        UiLicenseAction::CancelRemoval(id) => ux.cancel_removal(id),
        UiLicenseAction::QueueRemoval(id) => ux.queue_removal(id),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatalogJobResult {
    Success,
    Partial,
    Failure,
}

impl CatalogJobResult {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Partial => "partial",
            Self::Failure => "failure",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Success => "成功",
            Self::Partial => "部分成功",
            Self::Failure => "失败",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LibraryAddedResult {
    result: CatalogJobResult,
    detail: String,
}

/// 入库后入队并 notify, package 降级算部分成功. owned_apps 含主 app 与并入的 DLC.
fn on_library_added(
    steam_root: &Path,
    state: &ConfigState,
    primary: AppId,
    owned_apps: &[AppId],
) -> LibraryAddedResult {
    sync_download_runtime(state);
    let mut inject = HashSet::new();
    let apps = if owned_apps.is_empty() {
        std::slice::from_ref(&primary)
    } else {
        owned_apps
    };
    for &app_id in apps {
        for id in package_ids_for_app(state, app_id) {
            inject.insert(id);
        }
    }
    let mut inject_ids: Vec<AppId> = inject.into_iter().collect();
    inject_ids.sort_unstable();
    for &id in &inject_ids {
        stt_steamclient::add_configured_app(id);
    }
    let Some(q) = license_queue() else {
        append_host_log(steam_root, "package=notify skip=no_license_queue");
        return LibraryAddedResult {
            result: CatalogJobResult::Partial,
            detail: "license_queue_unavailable".to_owned(),
        };
    };
    for &id in &inject_ids {
        q.queue_addition(id);
    }
    let plan = stt_steamclient::notify_license_changed(&q);
    append_host_log(
        steam_root,
        &format!(
            "{} package_ids={}",
            plan.summary_line(),
            inject_ids
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ),
    );
    // 库 UI 跟 owned 全集; present 只点主 app 触发刷新.
    state.with_rules(|rules| library_ux().sync_from_rules(rules));
    library_ux().on_rules_app_present(primary);
    let queued = library_ux().queue_additions(apps.iter().copied());
    append_host_log(
        steam_root,
        &format!("library_additions queued={queued} reason=add"),
    );
    if plan.client_applied {
        LibraryAddedResult {
            result: CatalogJobResult::Success,
            detail: "package_notified".to_owned(),
        }
    } else {
        let detail = plan
            .skip_reason
            .map(|reason| format!("package_notify_{reason}"))
            .unwrap_or_else(|| "package_notify_not_applied".to_owned());
        LibraryAddedResult {
            result: CatalogJobResult::Partial,
            detail,
        }
    }
}

fn catalog_job_note(
    result: CatalogJobResult,
    app_id: AppId,
    dlc_suffix: &str,
    detail: &str,
    dlc_only: bool,
) -> String {
    let action = if dlc_only {
        "解锁 DLC"
    } else {
        "添加入库"
    };
    format!(
        "{}: {action} {app_id}{dlc_suffix}: {detail}",
        result.label()
    )
}

fn catalog_button_label(
    result: CatalogJobResult,
    app_id: AppId,
    has_all_download_data: bool,
    dlc_only: bool,
) -> String {
    match result {
        CatalogJobResult::Success if dlc_only => "已解锁 DLC".to_owned(),
        CatalogJobResult::Success if has_all_download_data => "已添加入库".to_owned(),
        CatalogJobResult::Success => "已添加·缺下载数据".to_owned(),
        CatalogJobResult::Partial if dlc_only => "已解锁·未同步".to_owned(),
        CatalogJobResult::Partial => "已添加·未同步".to_owned(),
        CatalogJobResult::Failure if dlc_only => format!("解锁失败 {app_id}"),
        CatalogJobResult::Failure => format!("添加失败 {app_id}"),
    }
}

/// 信息条队列上限, 防止没人消费时无限涨.
const INFOBAR_QUEUE_CAP: usize = 8;

/// 推一条信息条到队列; 同 id 覆盖旧条.
fn push_infobar(queue: &Arc<Mutex<VecDeque<UiInfobar>>>, bar: UiInfobar) {
    let mut q = queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    q.retain(|item| item.id != bar.id);
    q.push_back(bar);
    while q.len() > INFOBAR_QUEUE_CAP {
        q.pop_front();
    }
}

/// 信息条正文截断, 去掉换行.
fn clip_infobar_text(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .take(120)
        .collect();
    if text.chars().count() > 120 {
        out.push('…');
    }
    out
}

/// 商店页结果信息条: 与点击时的进度条同 id, 直接覆盖.
fn store_result_infobar(
    app_id: AppId,
    dlc_only: bool,
    result: CatalogJobResult,
    has_all_download_data: bool,
    dlc_suffix: &str,
    detail: &str,
) -> UiInfobar {
    let id = format!("stt-job-{app_id}");
    match result {
        CatalogJobResult::Success if has_all_download_data => {
            let title = if dlc_only {
                "已解锁 DLC"
            } else {
                "已添加入库"
            };
            UiInfobar::new(id, UiTone::Success, title)
                .message(format!("AppID {app_id}{dlc_suffix}"))
                .duration(4000)
        }
        CatalogJobResult::Success => UiInfobar::new(id, UiTone::Warning, "已添加·缺下载数据")
            .message(format!("AppID {app_id} · 缺少下载数据, 暂时无法下载"))
            .duration(6000),
        CatalogJobResult::Partial => {
            let title = if dlc_only {
                "已解锁·未同步"
            } else {
                "已添加·未同步"
            };
            UiInfobar::new(id, UiTone::Warning, title)
                .message("清单已落盘, Steam 客户端稍后显示")
                .duration(6000)
        }
        CatalogJobResult::Failure => {
            let title = if dlc_only {
                "解锁失败"
            } else {
                "添加失败"
            };
            UiInfobar::new(id, UiTone::Danger, title)
                .message(format!("AppID {app_id} · {}", clip_infobar_text(detail)))
                .duration(0)
        }
    }
}

/// 库右键 / 面板动作的结果信息条.
fn library_result_infobar(
    source: CatalogJobSource,
    app_id: AppId,
    dlc_only: bool,
    result: CatalogJobResult,
    dlc_suffix: &str,
    detail: &str,
) -> UiInfobar {
    let id = format!("stt-job-{app_id}");
    let (title, tone, message, duration) = match (source, result) {
        (CatalogJobSource::ConfigRefresh, CatalogJobResult::Success) => (
            "已刷新清单",
            UiTone::Success,
            format!("AppID {app_id}{dlc_suffix}"),
            4000,
        ),
        (CatalogJobSource::ConfigRefresh, CatalogJobResult::Partial) => (
            "已刷新·未同步",
            UiTone::Warning,
            "清单已落盘, Steam 客户端稍后显示".to_owned(),
            6000,
        ),
        (CatalogJobSource::ConfigRefresh, CatalogJobResult::Failure) => (
            "刷新失败",
            UiTone::Danger,
            format!("AppID {app_id} · {}", clip_infobar_text(detail)),
            0,
        ),
        (_, CatalogJobResult::Success) if dlc_only => (
            "已解锁 DLC",
            UiTone::Success,
            format!("AppID {app_id}{dlc_suffix}"),
            4000,
        ),
        (_, CatalogJobResult::Success) => (
            "已补全 DLC",
            UiTone::Success,
            format!("AppID {app_id}{dlc_suffix}"),
            4000,
        ),
        (_, CatalogJobResult::Partial) if dlc_only => (
            "已解锁·未同步",
            UiTone::Warning,
            "清单已落盘, Steam 客户端稍后显示".to_owned(),
            6000,
        ),
        (_, CatalogJobResult::Partial) => (
            "已补全·未同步",
            UiTone::Warning,
            "清单已落盘, Steam 客户端稍后显示".to_owned(),
            6000,
        ),
        (_, CatalogJobResult::Failure) if dlc_only => (
            "解锁失败",
            UiTone::Danger,
            format!("AppID {app_id} · {}", clip_infobar_text(detail)),
            0,
        ),
        (_, CatalogJobResult::Failure) => (
            "补全失败",
            UiTone::Danger,
            format!("AppID {app_id} · {}", clip_infobar_text(detail)),
            0,
        ),
    };
    UiInfobar::new(id, tone, title)
        .message(message)
        .duration(duration)
}

/// 导入结果信息条: 与导入进度条同 id, 直接覆盖.
fn import_result_infobar(note: &str) -> UiInfobar {
    if let Some(rest) = note.strip_prefix("失败:") {
        return UiInfobar::new("stt-import", UiTone::Danger, "导入失败")
            .message(clip_infobar_text(rest.trim()))
            .duration(0);
    }
    let detail = note.strip_prefix("已导入 ").unwrap_or(note);
    if note.contains("部分失败") {
        return UiInfobar::new("stt-import", UiTone::Warning, "已导入·部分失败")
            .message(clip_infobar_text(detail))
            .duration(6000);
    }
    UiInfobar::new("stt-import", UiTone::Success, "已导入")
        .message(clip_infobar_text(detail))
        .duration(4000)
}

/// 意图失败的信息条; 导入/导出用各自的进度条 id 覆盖.
fn intent_error_infobar(intent: &ConfigIntent, error: &str) -> UiInfobar {
    let (id, title) = match intent {
        ConfigIntent::ImportLua { .. } | ConfigIntent::ImportPackageChunk { .. } => {
            ("stt-import".to_owned(), "导入失败")
        }
        ConfigIntent::ExportPackage(_) => (
            format!("stt-job-{}", intent.app_target().unwrap_or(0)),
            "导出失败",
        ),
        _ if intent.is_connect_action() => ("stt-connect-feedback".to_owned(), "联机操作失败"),
        _ => ("stt-config-error".to_owned(), "操作失败"),
    };
    UiInfobar::new(id, UiTone::Danger, title)
        .message(clip_infobar_text(error))
        .duration(0)
}

/// 配置保存成功的信息条; 开关/分段控件本身有反馈, 不弹.
fn config_saved_infobar(intent: &ConfigIntent) -> Option<UiInfobar> {
    let (title, message) = match intent {
        ConfigIntent::SetCatalogUrlTemplate(_) => ("已保存", "接口地址已更新".to_owned()),
        ConfigIntent::SetCloudRoot(_) => ("已保存", "云存档目录已更新".to_owned()),
        ConfigIntent::SetInjectLibraryX64(_) => ("已保存", "注入库 x64 路径已更新".to_owned()),
        ConfigIntent::SetInjectLibraryX86(_) => ("已保存", "注入库 x86 路径已更新".to_owned()),
        _ => return None,
    };
    Some(
        UiInfobar::new("stt-config-saved", UiTone::Success, title)
            .message(message)
            .duration(4000),
    )
}

/// 缺数据后缀. 状态用 missing_access_token=1, 写成 access_token=missing 会被脱敏藏掉.
fn missing_log_suffix(missing: &MissingDownloadData) -> String {
    if missing.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    if !missing.depot_keys.is_empty() {
        let ids: Vec<String> = missing.depot_keys.iter().map(u32::to_string).collect();
        parts.push(format!("depot_keys={}", ids.join(",")));
    }
    if missing.access_token {
        parts.push("missing_access_token=1".to_owned());
    }
    format!(" missing={}", parts.join(" "))
}

/// 证据等级提示后缀, 只报已验证和有冲突两种需要用户知道的.
fn evidence_note_suffix(evidence: stt_catalog::CatalogEvidence) -> &'static str {
    match evidence {
        stt_catalog::CatalogEvidence::Verified => "; 数据已验证",
        stt_catalog::CatalogEvidence::Conflicted => "; 数据源有冲突",
        _ => "",
    }
}

/// 入库后异步预检每个 depot 的 manifest request code, 结果只进日志.
#[cfg(feature = "download-request-code")]
fn spawn_request_code_preflight(
    steam_root: &Path,
    state: &ConfigState,
    app_id: AppId,
    owned_apps: &[AppId],
) {
    let targets: Vec<(stt_core::DepotId, u64)> = state.with_rules(|rules| {
        let mut targets = Vec::new();
        for &owned in owned_apps {
            for &depot_id in rules.app_depots(owned) {
                if let Some(over) = rules.manifest_override(depot_id) {
                    targets.push((depot_id, over.manifest_gid));
                }
            }
        }
        targets
    });
    if targets.is_empty() {
        return;
    }
    let root = steam_root.to_path_buf();
    let state = state.clone();
    let spawn = std::thread::Builder::new()
        .name("request-code-preflight".into())
        .spawn(move || {
            let (ok, fail) =
                manifest_code::preflight_request_codes(&root, &state, app_id, &targets);
            append_host_log(
                &root,
                &format!("request_code_preflight app_id={app_id} ok={ok} fail={fail}"),
            );
        });
    if let Err(error) = spawn {
        append_host_log(
            steam_root,
            &format!("request_code_preflight=spawn_err {error}"),
        );
    }
}

/// 移除后用全量 id 做差, 顺带清孤儿 depot.
fn on_library_removed(steam_root: &Path, state: &ConfigState, app_id: AppId) {
    sync_download_runtime(state);
    sync_configured_from_state(state, steam_root);
    state.with_rules(|rules| library_ux().sync_from_rules(rules));
    let Some(q) = license_queue() else {
        append_host_log(steam_root, "package=notify skip=no_license_queue");
        return;
    };
    // 主 app 一定要出队; 其余用 reconcile 对齐 (含 depot).
    q.queue_removal(app_id);
    let keep = package_ids_from_state(state);
    q.reconcile_owned(keep.iter().copied());
    let plan = stt_steamclient::notify_license_changed(&q);
    append_host_log(steam_root, &plan.summary_line());
    library_ux().queue_removal(app_id);
}

/// 重载后只补缺再 notify. 禁 reconcile_owned, 会误删仍受管 id.
fn on_rules_reloaded(
    steam_root: &Path,
    state: &ConfigState,
    patterns: &stt_metadata::PatternStore,
) {
    sync_download_runtime(state);
    append_host_log(
        steam_root,
        &format!(
            "download_kit_reload {}",
            build_download_report(state, patterns).summary_line()
        ),
    );
    sync_configured_from_state(state, steam_root);
    let Some(q) = license_queue() else {
        return;
    };
    // package0 对齐 app+depot; 库 UI 仍只跟 owned app.
    let package_ids = package_ids_from_state(state);
    let owned: Vec<AppId> = state.with_rules(|r| r.owned_iter().collect());
    // 只补缺, 真正的 remove 留给用户点移除.
    q.ensure_configured(package_ids.iter().copied());
    // 从配置消失的 app 走 UI 移除队列 (RunFrame drain 清 ownership).
    let before: std::collections::HashSet<AppId> =
        library_ux().owned_snapshot().into_iter().collect();
    state.with_rules(|rules| library_ux().sync_from_rules(rules));
    let after: std::collections::HashSet<AppId> =
        library_ux().owned_snapshot().into_iter().collect();
    for id in before.difference(&after) {
        library_ux().queue_removal(*id);
    }
    // 重载后取消仍在配置里的 app 的 UI 移除标记.
    for id in &owned {
        library_ux().on_rules_app_present(*id);
    }
    let added: Vec<AppId> = after.difference(&before).copied().collect();
    if !added.is_empty() {
        let queued = library_ux().queue_additions(added.iter().copied());
        append_host_log(
            steam_root,
            &format!("library_additions queued={queued} reason=reload"),
        );
    }
    // 即使 pending 空也要 notify, 把被 wipe 的 id 补回.
    let plan = stt_steamclient::notify_license_changed(&q);
    append_host_log(steam_root, &plan.summary_line());
}

const WATCH_DEBOUNCE: Duration = Duration::from_millis(500);
const WATCH_POLL: Duration = Duration::from_millis(250);
/// 统计类日志的采样窗口: 计数一直在涨, 攒到窗口末尾写一条.
const STATS_LOG_INTERVAL: Duration = Duration::from_secs(30);
/// 等待状态日志的心跳间隔: 状态变化立即写, 同状态只按此周期打.
const WAIT_LOG_HEARTBEAT: Duration = Duration::from_secs(60);

/// 等待状态的日志节流: 状态或原因变化立刻打, 同状态每 60s 一条心跳.
#[derive(Debug)]
struct WaitLog {
    last: Option<(String, String)>,
    last_log_at: Instant,
}

impl WaitLog {
    fn new(now: Instant) -> Self {
        Self {
            last: None,
            last_log_at: now,
        }
    }

    fn should_log(&mut self, status: &str, detail: &str, now: Instant) -> bool {
        let changed = self.last.as_ref().is_none_or(|(prev_status, prev_detail)| {
            prev_status != status || prev_detail != detail
        });
        if !changed && now.saturating_duration_since(self.last_log_at) < WAIT_LOG_HEARTBEAT {
            return false;
        }
        self.last = Some((status.to_owned(), detail.to_owned()));
        self.last_log_at = now;
        true
    }
}

pub fn init_placeholder() -> AppRules {
    AppRules::new()
}

pub fn bootstrap_config(steam_root: &Path) -> stt_config::Result<ConfigState> {
    let state = ConfigState::new();
    state.load_host_from_steam_root(steam_root)?;
    Ok(state)
}

fn tools_enabled_line(state: &ConfigState) -> String {
    let tools = state.tools();
    let enabled: Vec<&str> = ToolId::ALL
        .iter()
        .copied()
        .filter(|id| tools.is_enabled(*id))
        .map(ToolId::as_str)
        .collect();
    format!("tools_enabled={}\n", enabled.join(","))
}

fn catalog_mode_line(state: &ConfigState) -> String {
    format!("catalog_mode={}", state.host().catalog.mode.as_str())
}

struct WinHttpLuaClient {
    options: stt_platform::WinHttpRequestOptions,
}

impl LuaHttpClient for WinHttpLuaClient {
    fn execute(&self, request: LuaHttpRequest) -> Result<LuaHttpResponse, LuaHttpErrorKind> {
        let method = match request.method {
            LuaHttpMethod::Get => stt_platform::HttpMethod::Get,
            LuaHttpMethod::Post => stt_platform::HttpMethod::Post,
        };
        let response = stt_platform::winhttp_request(
            method,
            &request.url,
            &request.headers,
            &request.body,
            self.options,
        )
        .map_err(map_lua_http_error)?;
        Ok(LuaHttpResponse {
            status: response.status,
            body: response.body,
        })
    }
}

fn map_lua_http_error(error: stt_platform::HttpError) -> LuaHttpErrorKind {
    match error {
        stt_platform::HttpError::Timeout { .. } => LuaHttpErrorKind::Timeout,
        stt_platform::HttpError::RequestTooLarge { .. } => LuaHttpErrorKind::RequestTooLarge,
        stt_platform::HttpError::ResponseTooLarge { .. } => LuaHttpErrorKind::ResponseTooLarge,
        stt_platform::HttpError::InvalidUrl(_) | stt_platform::HttpError::InvalidOptions(_) => {
            LuaHttpErrorKind::InvalidRequest
        }
        stt_platform::HttpError::Windows { .. } => LuaHttpErrorKind::Unavailable,
    }
}

fn catalog_http_options(config: &CatalogSection) -> stt_platform::WinHttpRequestOptions {
    stt_platform::WinHttpRequestOptions {
        timeouts: stt_platform::WinHttpTimeouts {
            resolve_ms: config.timeout_resolve_ms,
            connect_ms: config.timeout_connect_ms,
            send_ms: config.timeout_send_ms,
            receive_ms: config.timeout_recv_ms,
        },
        max_request_body_bytes: 256 * 1024,
        max_response_body_bytes: config
            .max_response_bytes
            .min(CatalogLimits::default().max_wire_bytes),
    }
}

/// 内置社区聚合, 内部已含默认 enricher 列表.
fn community_provider(steam_root: &Path, config: &CatalogSection) -> CommunityCatalogProvider {
    let request_options = catalog_http_options(config);
    let options = stt_platform::WinHttpGetOptions {
        timeouts: request_options.timeouts,
        max_body_bytes: request_options.max_response_body_bytes,
    };
    CommunityCatalogProvider::new(stt_platform::data_dir(steam_root).join("cache"), options)
}

/// 整段失败时先试 lua 直下, 与内部 enricher 不是一回事勿合并.
fn catmisteam_provider(config: &CatalogSection) -> CatmisteamCatalogProvider {
    let request_options = catalog_http_options(config);
    CatmisteamCatalogProvider::new(stt_platform::WinHttpGetOptions {
        timeouts: request_options.timeouts,
        max_body_bytes: request_options.max_response_body_bytes,
    })
}

/// 整段失败时才用的完整源兜底, 与内部 enricher 不是一回事勿合并.
fn caigamer_provider(config: &CatalogSection) -> CaigamerCatalogProvider {
    let request_options = catalog_http_options(config);
    CaigamerCatalogProvider::new(stt_platform::WinHttpGetOptions {
        timeouts: request_options.timeouts,
        max_body_bytes: request_options.max_response_body_bytes,
    })
}

fn spawn_community_snapshot_refresh(steam_root: &Path, state: &ConfigState) {
    let host = state.host();
    if !matches!(
        host.catalog.mode,
        CatalogMode::CustomHttp | CatalogMode::Lua | CatalogMode::Community
    ) {
        return;
    }
    let root = steam_root.to_path_buf();
    let cache = stt_platform::data_dir(steam_root).join("cache");
    let timeouts = catalog_http_options(&host.catalog).timeouts;
    let spawn = std::thread::Builder::new()
        .name("community-cache".to_owned())
        .spawn(move || {
            let report = ensure_community_snapshots(&cache, timeouts);
            append_host_log(
                &root,
                &format!(
                    "community_cache=depotkeys {}",
                    community_snapshot_text(&report.depot_keys)
                ),
            );
            append_host_log(
                &root,
                &format!(
                    "community_cache=appaccesstokens {}",
                    community_snapshot_text(&report.access_tokens)
                ),
            );
        });
    if let Err(error) = spawn {
        append_host_log(
            steam_root,
            &format!("community_cache=worker unavailable {error}"),
        );
    }
}

/// 后台检查更新并 swap, 网络在独立线程不阻塞 init.
fn spawn_update_worker(steam_root: &Path, state: &ConfigState) {
    let config = state.host().update;
    if !config.enabled {
        set_update_status("已关闭");
        append_host_log(steam_root, "update=disabled");
        return;
    }
    let root = steam_root.to_path_buf();
    let spawn = std::thread::Builder::new()
        .name("update-check".to_owned())
        .spawn(move || {
            let outcome = stt_update::worker::run(&root, &stt_update::PlatformFetcher);
            append_host_log(&root, &outcome.summary());
            set_update_status(&status_for_panel(&outcome));
        });
    if let Err(error) = spawn {
        append_host_log(steam_root, &format!("update=worker unavailable {error}"));
    }
}

/// 配置页显示的一行: 尽量用人话, 不暴露内部细节.
fn status_for_panel(outcome: &stt_update::worker::UpdateOutcome) -> String {
    use stt_update::worker::UpdateOutcome;

    match outcome {
        UpdateOutcome::Applied {
            tag,
            files,
            skipped,
        } => {
            let host_updated = files.iter().any(|name| name == stt_update::HOST_FILE_NAME);
            let mut text = if host_updated {
                format!("{tag} 已就绪, 重启 Steam 生效")
            } else {
                format!("注入器 {tag} 已更新, 重启 Steam 生效")
            };
            if !skipped.is_empty() {
                text.push_str(" (部分组件未更新)");
            }
            text
        }
        UpdateOutcome::Latest => "已是最新版本".to_owned(),
        UpdateOutcome::Failed(reason) => {
            format!("更新检查失败 ({reason})")
        }
    }
}

fn set_update_status(text: &str) {
    let slot = UPDATE_STATUS.get_or_init(|| Mutex::new(String::new()));
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = text.to_owned();
}

fn update_status() -> String {
    let slot = UPDATE_STATUS.get_or_init(|| Mutex::new(String::new()));
    let guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.clone()
}

fn community_snapshot_text(state: &CommunitySnapshotState) -> String {
    match state {
        CommunitySnapshotState::Cached { entries } => format!("cached entries={entries}"),
        CommunitySnapshotState::Downloaded { source, entries } => {
            format!("downloaded source={source} entries={entries}")
        }
        CommunitySnapshotState::Unavailable => "unavailable".to_owned(),
    }
}

/// 完整源链顺序. Community 成功时外层完整源不跑.
fn with_community_fallback(
    provider: Box<dyn CatalogProvider>,
    steam_root: &Path,
    config: &CatalogSection,
) -> Box<dyn CatalogProvider> {
    Box::new(CatalogProviderChain::new(vec![
        provider,
        Box::new(community_provider(steam_root, config)),
        Box::new(catmisteam_provider(config)),
        Box::new(caigamer_provider(config)),
    ]))
}

fn build_catalog_provider(
    steam_root: &Path,
    config: &CatalogSection,
) -> stt_catalog::CatalogResult<Box<dyn CatalogProvider>> {
    match config.mode {
        CatalogMode::Disabled => Err(CatalogError::Provider {
            provider: "disabled".to_owned(),
            kind: ProviderErrorKind::Unavailable,
            detail: "catalog source is disabled".to_owned(),
        }),
        CatalogMode::Mock => Ok(Box::new(
            MockCatalogProvider::new().with_auto_generate(true),
        )),
        CatalogMode::CustomHttp => {
            let request_options = catalog_http_options(config);
            let options = stt_platform::WinHttpGetOptions {
                timeouts: request_options.timeouts,
                max_body_bytes: request_options.max_response_body_bytes,
            };
            let provider = Box::new(CustomHttpCatalogProvider::new(
                config.url_template.clone(),
                options,
            )?);
            Ok(with_community_fallback(provider, steam_root, config))
        }
        CatalogMode::Lua => {
            let path = ConfigState::default_lua_dir(steam_root).join("catalog.lua");
            let source = std::fs::read_to_string(path).map_err(|_| CatalogError::Provider {
                provider: "lua".to_owned(),
                kind: ProviderErrorKind::Unavailable,
                detail: "config/lua/catalog.lua is unavailable".to_owned(),
            })?;
            let client: Arc<dyn LuaHttpClient> = Arc::new(WinHttpLuaClient {
                options: catalog_http_options(config),
            });
            let provider = Box::new(LuaCatalogProvider::new(source, Some(client))?);
            Ok(with_community_fallback(provider, steam_root, config))
        }
        CatalogMode::Community => Ok(Box::new(CatalogProviderChain::new(vec![
            Box::new(community_provider(steam_root, config)),
            Box::new(catmisteam_provider(config)),
            Box::new(caigamer_provider(config)),
        ]))),
    }
}

fn default_dlc_mode(state: &ConfigState) -> CatalogDlcMode {
    if state.host().catalog.auto_dlc {
        CatalogDlcMode::Full
    } else {
        CatalogDlcMode::GameOnly
    }
}

fn dlc_expand_budget(state: &ConfigState) -> DlcExpandOptions {
    let host = state.host();
    DlcExpandOptions {
        enabled: true,
        max_dlc: host.catalog.max_dlc as usize,
        timeout: std::time::Duration::from_millis(u64::from(host.catalog.dlc_timeout_ms)),
    }
}

fn add_from_config(
    state: &ConfigState,
    steam_root: &Path,
    app_id: AppId,
    dlc_mode: CatalogDlcMode,
    dlc_only: bool,
) -> stt_config::Result<stt_config::AddToLibraryOutcome> {
    let host = state.host();
    let provider = build_catalog_provider(steam_root, &host.catalog)?;
    let http = catalog_http_get_options(&host.catalog);
    let budget = dlc_expand_budget(state);
    if dlc_only {
        add_dlcs_to_library(
            state,
            steam_root,
            provider.as_ref(),
            app_id,
            dlc_mode,
            budget,
            http,
        )
    } else {
        add_to_library_with_mode(
            state,
            steam_root,
            provider.as_ref(),
            app_id,
            dlc_mode,
            budget,
            http,
        )
    }
}

fn list_dlcs_from_config(
    state: &ConfigState,
    steam_root: &Path,
    app_id: AppId,
) -> stt_config::Result<stt_config::DlcListOutcome> {
    let host = state.host();
    let provider = build_catalog_provider(steam_root, &host.catalog)?;
    let http = catalog_http_get_options(&host.catalog);
    Ok(list_related_dlcs(
        steam_root,
        app_id,
        provider.as_ref(),
        http,
        host.catalog.max_dlc as usize,
    ))
}

fn catalog_http_get_options(config: &CatalogSection) -> stt_platform::WinHttpGetOptions {
    let req = catalog_http_options(config);
    stt_platform::WinHttpGetOptions {
        timeouts: req.timeouts,
        max_body_bytes: req.max_response_body_bytes,
    }
}

fn catalog_trace_text(trace: &[CatalogTraceEntry]) -> String {
    trace
        .iter()
        .map(|entry| match entry.outcome {
            CatalogTraceOutcome::Hit => format!("{}:hit", entry.provider),
            CatalogTraceOutcome::Failed(kind) => {
                format!("{}:failed:{kind:?}", entry.provider)
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn catalog_error_text(error: &stt_config::ConfigError) -> String {
    match error {
        stt_config::ConfigError::Catalog(CatalogError::ChainExhausted { trace }) => format!(
            "catalog provider chain exhausted trace={}",
            catalog_trace_text(trace)
        ),
        _ => error.to_string(),
    }
}

/// 调试通道给谁用: 入库按钮和配置页都靠它, 有一个开着就得装 hook.
fn needs_cef_channel(state: &ConfigState) -> bool {
    let tools = state.tools();
    tools.is_enabled(ToolId::CatalogAdd) || tools.is_enabled(ToolId::ConfigUi)
}

/// 本会话的通道名, 给日志和配置页显示.
fn channel_label(use_pipe: bool) -> String {
    if use_pipe {
        "pipe".to_owned()
    } else {
        stt_steamui::cdp_host_port()
    }
}

fn init_host_logger(steam_root: &Path) -> io::Result<()> {
    if HOST_LOGGER.get().is_some() {
        return Ok(());
    }
    let logger = HostLogger::new(&stt_platform::host_log_path(steam_root), "debug")?;
    let _ = HOST_LOGGER.set(logger);
    if HOST_LOGGER.get().is_some() {
        Ok(())
    } else {
        Err(io::Error::other("host logger was not initialized"))
    }
}

fn set_host_log_level(level: &str) -> bool {
    HOST_LOGGER
        .get()
        .map(|logger| logger.set_level(level))
        .unwrap_or(false)
}

fn append_host_log_at(steam_root: &Path, level: HostLogLevel, line: &str) {
    if let Some(logger) = HOST_LOGGER.get() {
        logger.log(steam_root, level, line);
        return;
    }

    // init 前只有测试辅助或极早期错误会走这里, 保留同步兜底.
    let path = stt_platform::host_log_path(steam_root);
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| writeln!(f, "{line}"));
}

fn append_host_log(steam_root: &Path, line: &str) {
    append_host_log_at(steam_root, HostLogLevel::infer_legacy(line), line);
}

pub fn run_init(steam_root: &Path) -> std::io::Result<()> {
    let data = stt_platform::ensure_data_dir(steam_root)?;
    init_host_logger(steam_root)?;
    append_host_log(
        steam_root,
        &format!(
            "host_init=starting version={} pid={}",
            env!("CARGO_PKG_VERSION"),
            std::process::id()
        ),
    );

    // 抢在 webhelper 被拉起前装 hook, 后面联网要 4-6s 会错过首拉.
    // 先用默认开装好, config 就绪后校正开关.
    let use_pipe = !stt_platform::cef_pipe_fallback_marker(steam_root).is_file();
    let early = stt_steamui::install_cef_debug_hook(true, use_pipe);
    append_host_log(steam_root, &early.summary_line());

    let state = match bootstrap_config(steam_root) {
        Ok(s) => s,
        Err(e) => {
            append_host_log(
                steam_root,
                &format!(
                    "host_init=failed data_dir={} config_error={e}",
                    data.display()
                ),
            );
            return Ok(());
        }
    };
    let log_level = state.host().log.level;
    if !set_host_log_level(&log_level) {
        append_host_log_at(
            steam_root,
            HostLogLevel::Error,
            &format!("host_init=invalid_log_level value={log_level} fallback=debug"),
        );
    }

    reconcile_store_accel(steam_root, false, None, &state);

    // 校正开关并等 webhelper.
    let channel_on = needs_cef_channel(&state);
    let cef = stt_steamui::wait_cef_debug_hook(channel_on, use_pipe, Duration::from_millis(2000));

    // 先恢复中断的脚本变更, 再迁移能确认归属的旧文件.
    let rename = stt_config::migrate_legacy_lua_names(steam_root);
    if !rename.renamed.is_empty() || !rename.errors.is_empty() {
        let detail: Vec<String> = rename
            .renamed
            .iter()
            .map(|(from, to)| format!("{from}->{to}"))
            .chain(rename.errors.iter().map(|e| format!("err={e}")))
            .collect();
        append_host_log(
            steam_root,
            &format!("lua_rename detail={}", detail.join(",")),
        );
    }

    let lua_report = state.reload_lua_dirs(steam_root);

    let cfg_path = HostConfig::resolve_path(steam_root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "(defaults)".into());
    let mut config_lines = tools_enabled_line(&state);
    config_lines.push_str(&catalog_mode_line(&state));
    config_lines.push('\n');

    append_host_log(
        steam_root,
        &format!(
            "host_init=bootstrapped data_dir={} host_config={} {} lua_dirs={} lua_files_ok={} lua_files_err={} owned_count={} rules_epoch={} legacy_data_dir_present={} watch=pending debounce_ms={} poll_ms={}",
            data.display(),
            cfg_path,
            config_lines.trim(),
            lua_report.dirs_scanned,
            lua_report.files_ok,
            lua_report.files_err,
            state.owned_count(),
            state.rules_epoch(),
            stt_platform::legacy_data_dir_exists(steam_root),
            WATCH_DEBOUNCE.as_millis(),
            WATCH_POLL.as_millis(),
        ),
    );

    if lua_report.files_err > 0 {
        for e in &lua_report.errors {
            append_host_log(steam_root, &format!("lua_error={e}"));
        }
    }

    spawn_community_snapshot_refresh(steam_root, &state);
    spawn_update_worker(steam_root, &state);
    log_module_hashes(steam_root);
    log_install_env(steam_root);
    let patterns = log_pattern_probe(steam_root, &state.host().pattern);
    // 移除保护要查原生/共享许可, 必须在 library detour 装上之前注册.
    stt_steamui::register_license_validator(stt_steamclient::has_valid_license);
    let library_ux_report = log_library_ux_plan(steam_root, &state, &patterns);
    // 先打阶段日志再装, 避免 attach 卡住没痕迹.
    append_host_log(steam_root, "package=setup begin");
    let package = setup_package_layer(steam_root, &state, &patterns);
    append_host_log(steam_root, "package=setup end");
    setup_ipc_layer(steam_root, &state, &patterns);
    let connect_dir = stt_platform::data_dir(steam_root).join("connect");
    stt_steamclient::set_connect_library_path(Some(connect_dir.join("steam_api64.dll")));
    stt_steamclient::set_connect_tun_library_path(Some(connect_dir.join("wintun.dll")));
    stt_steamclient::set_connect_helper_path(Some(
        connect_dir.join(stt_steamclient::CONNECT_HELPER_FILE_NAME),
    ));
    sync_configured_from_state(&state, steam_root);
    #[cfg(feature = "download-request-code")]
    manifest_code::spawn_resolver_worker(steam_root, &state);
    let download = plan_download_layer(steam_root, &state, &patterns);
    match stt_hook::run_harmless_self_test() {
        Ok(n) => append_host_log(steam_root, &format!("hook_self_test=ok calls={n}")),
        Err(e) => append_host_log(steam_root, &format!("hook_self_test=err {e}")),
    }

    if let Ok(inbox) = stt_platform::ensure_inbox_dir(steam_root) {
        append_host_log(
            steam_root,
            &format!(
                "catalog_add=inbox ready path={} (drop *.txt with one app_id per line)",
                inbox.display()
            ),
        );
    }

    // 只做面板内拖放导入.
    if state.tools().is_enabled(ToolId::LuaDrop) {
        append_host_log(steam_root, "lua_drop=enabled (panel drop zone on Lua page)");
    } else {
        append_host_log(steam_root, "lua_drop=disabled");
    }

    match stt_platform::write_store_inject_js(steam_root, stt_steamui::STORE_INJECT_JS) {
        Ok(path) => append_host_log(
            steam_root,
            &format!("catalog_add=store_inject ready path={}", path.display()),
        ),
        Err(e) => append_host_log(steam_root, &format!("catalog_add=store_inject err {e}")),
    }

    // 端口只活在本会话, 并剥掉 Steam 自带的 remote-allow-origins. 这里只报状态.
    append_host_log(steam_root, &cef.summary_line());
    if stt_platform::cef_remote_debugging_flag_path(steam_root).is_file() {
        append_host_log(
            steam_root,
            "cef_debug=legacy_flag present (delete .cef-enable-remote-debugging; \
             it keeps 8080 open for every Steam session)",
        );
    }
    let details = tool_details(ToolDetailsContext {
        steam_root,
        state: &state,
        library_ux: &library_ux_report,
        package: &package,
        download: &download,
        use_pipe,
        caught: cef.caught_webhelper(),
    });
    spawn_store_cdp_bridge(steam_root, &state, use_pipe, details);
    append_host_log(
        steam_root,
        &format!(
            "config_ui={} channel={} (entry is injected into the client window)",
            if state.tools().is_enabled(ToolId::ConfigUi) {
                "on"
            } else {
                "off"
            },
            channel_label(use_pipe)
        ),
    );
    append_host_log(
        steam_root,
        &format!(
            "catalog_add=store_inject channel={} caught_webhelper={} \
             (store lives in steamwebhelper)",
            if use_pipe {
                "pipe".to_string()
            } else {
                stt_steamui::cdp_host_port()
            },
            cef.caught_webhelper()
        ),
    );

    append_host_log(
        steam_root,
        &format!(
            "status=init complete package={:?} attached={} watch=started",
            package.status,
            stt_steamclient::is_attached()
        ),
    );
    run_watch_loop(steam_root, &state, use_pipe, patterns);
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum CatalogJobSource {
    StoreCdp,
    ConfigRefresh,
    /// 面板补全 DLC: 强制全量重拉.
    CompleteDlc,
    Inbox,
}

impl CatalogJobSource {
    const fn as_str(self) -> &'static str {
        match self {
            Self::StoreCdp => "store_cdp",
            Self::ConfigRefresh => "config_refresh",
            Self::CompleteDlc => "complete_dlc",
            Self::Inbox => "inbox",
        }
    }
}

#[derive(Debug, Clone)]
struct CatalogJob {
    app_id: AppId,
    source: CatalogJobSource,
    dlc_mode: CatalogDlcMode,
    /// 真拥有的主游戏只写 DLC, 不写主游戏本身.
    dlc_only: bool,
}

fn queue_catalog_job(sender: &SyncSender<CatalogJob>, job: CatalogJob) -> stt_config::Result<()> {
    sender.try_send(job).map_err(|error| {
        let detail = match error {
            TrySendError::Full(_) => "catalog worker queue is full",
            TrySendError::Disconnected(_) => "catalog worker is unavailable",
        };
        stt_config::ConfigError::Invalid(detail.into())
    })
}

fn spawn_catalog_worker(
    steam_root: &Path,
    state: &ConfigState,
    note: &Arc<Mutex<String>>,
    infobars: &Arc<Mutex<VecDeque<UiInfobar>>>,
) -> (SyncSender<CatalogJob>, Receiver<String>) {
    const QUEUE_CAPACITY: usize = 32;
    let (jobs_tx, jobs_rx) = mpsc::sync_channel::<CatalogJob>(QUEUE_CAPACITY);
    let (feedback_tx, feedback_rx) = mpsc::channel::<String>();
    let root = steam_root.to_path_buf();
    let state = state.clone();
    let note = Arc::clone(note);
    let infobars = Arc::clone(infobars);

    let spawn = std::thread::Builder::new()
        .name("catalog-worker".into())
        .spawn(move || {
            while let Ok(job) = jobs_rx.recv() {
                match add_from_config(&state, &root, job.app_id, job.dlc_mode.clone(), job.dlc_only)
                {
                    Ok(out) => {
                        let applied =
                            on_library_added(&root, &state, job.app_id, &out.owned_apps);
                        let missing_log = missing_log_suffix(&out.missing);
                        let dlc_suffix = out.dlc.summary_suffix();
                        let ticket_log = if out.ticket_backfill.is_empty() {
                            String::new()
                        } else {
                            format!(
                                " local_ticket={} source={}",
                                out.ticket_backfill.filled,
                                out.ticket_backfill
                                    .source
                                    .map(|s| s.as_str())
                                    .unwrap_or("none")
                            )
                        };
                        append_host_log(
                            &root,
                            &format!(
                                "catalog_add={} result={} source={} app_id={} provider={} trace={} lua={} epoch={} owned={} manifest_files={} pruned={} evidence={} verified={} dlc_unlock={} dlc_full={} dlc_skip={} dlc_list={} detail={}{missing_log}{ticket_log} dlc_only={}",
                                if applied.result == CatalogJobResult::Success {
                                    "ok"
                                } else {
                                    "partial"
                                },
                                applied.result.as_str(),
                                job.source.as_str(),
                                job.app_id,
                                out.provider_id,
                                catalog_trace_text(&out.provider_trace),
                                out.lua_path.display(),
                                out.epoch,
                                out.owned_count,
                                out.manifest_files_written,
                                out.pruned_depots
                                    .iter()
                                    .map(u32::to_string)
                                    .collect::<Vec<_>>()
                                    .join(","),
                                out.evidence.as_str(),
                                out.verified_depots
                                    .iter()
                                    .map(u32::to_string)
                                    .collect::<Vec<_>>()
                                    .join(","),
                                out.dlc.unlock_only.len(),
                                out.dlc.downloadable.len(),
                                out.dlc.skipped.len(),
                                out.dlc.list_source,
                                applied.detail,
                                job.dlc_only
                            ),
                        );
                        // 后台预检 request code, 只记日志不阻断入库结果.
                        #[cfg(feature = "download-request-code")]
                        spawn_request_code_preflight(&root, &state, job.app_id, &out.owned_apps);
                        let mut note_detail = "已写入 SteamTools 管理".to_owned();
                        if applied.result == CatalogJobResult::Partial {
                            note_detail.push_str(
                                "; 清单已落盘, Steam 客户端尚未同步显示, 稍后在库中即可看到",
                            );
                        }
                        if !out.missing.is_empty() {
                            note_detail.push_str(&format!(
                                "; 缺 {}, 暂时无法下载, 可右键「刷新清单」重试",
                                out.missing.describe()
                            ));
                        }
                        note_detail.push_str(evidence_note_suffix(out.evidence));
                        set_shared_note(
                            &note,
                            catalog_job_note(
                                applied.result,
                                job.app_id,
                                &dlc_suffix,
                                &note_detail,
                                job.dlc_only,
                            ),
                        );
                        if matches!(job.source, CatalogJobSource::StoreCdp) {
                            let _ = feedback_tx.send(stt_steamui::store_button_result_js(
                                job.app_id,
                                true,
                                &catalog_button_label(
                                    applied.result,
                                    job.app_id,
                                    out.missing.is_empty(),
                                    job.dlc_only,
                                ),
                            ));
                            let bar = store_result_infobar(
                                job.app_id,
                                job.dlc_only,
                                applied.result,
                                out.missing.is_empty(),
                                &dlc_suffix,
                                &applied.detail,
                            );
                            let _ = feedback_tx.send(stt_steamui::ui_infobar_js(&bar));
                            // 有清单但缺下载数据 (key/token): 商店页弹窗提示,
                            // 免得用户以为能直接下载.
                            if !out.missing.is_empty() {
                                let text = out.missing.describe();
                                let _ = feedback_tx.send(stt_steamui::store_missing_key_warn_js(
                                    job.app_id,
                                    &text,
                                ));
                            }
                        } else if !matches!(job.source, CatalogJobSource::Inbox) {
                            let bar = library_result_infobar(
                                job.source,
                                job.app_id,
                                job.dlc_only,
                                applied.result,
                                &dlc_suffix,
                                &applied.detail,
                            );
                            push_infobar(&infobars, bar);
                        }
                    }
                    Err(error) => {
                        let error_text = catalog_error_text(&error);
                        append_host_log(
                            &root,
                            &format!(
                                "catalog_add=err result={} source={} app_id={} {error_text}",
                                CatalogJobResult::Failure.as_str(),
                                job.source.as_str(),
                                job.app_id
                            ),
                        );
                        set_shared_note(
                            &note,
                            catalog_job_note(
                                CatalogJobResult::Failure,
                                job.app_id,
                                "",
                                &error_text,
                                job.dlc_only,
                            ),
                        );
                        if matches!(job.source, CatalogJobSource::StoreCdp) {
                            let _ = feedback_tx.send(stt_steamui::store_button_result_js(
                                job.app_id,
                                false,
                                &catalog_button_label(
                                    CatalogJobResult::Failure,
                                    job.app_id,
                                    true,
                                    job.dlc_only,
                                ),
                            ));
                            let bar = store_result_infobar(
                                job.app_id,
                                job.dlc_only,
                                CatalogJobResult::Failure,
                                true,
                                "",
                                &error_text,
                            );
                            let _ = feedback_tx.send(stt_steamui::ui_infobar_js(&bar));
                        } else if !matches!(job.source, CatalogJobSource::Inbox) {
                            let bar = library_result_infobar(
                                job.source,
                                job.app_id,
                                job.dlc_only,
                                CatalogJobResult::Failure,
                                "",
                                &error_text,
                            );
                            push_infobar(&infobars, bar);
                        }
                    }
                }
            }
        });

    if let Err(error) = spawn {
        append_host_log(steam_root, &format!("catalog_worker=spawn_err {error}"));
    }
    (jobs_tx, feedback_rx)
}

/// epoch 与 generation 都对上才算新鲜, 只看 epoch 会撞上回退后的旧条目.
#[derive(Debug, Clone, Copy)]
struct DlcAuditEntry {
    missing: u32,
    failed: bool,
    epoch: u64,
    generation: u64,
    checked_at: Instant,
}

/// 审计缓存. generation 只在宿主侧递增, 防 epoch 回退撞旧条目.
#[derive(Debug, Default)]
struct DlcAuditState {
    entries: HashMap<AppId, DlcAuditEntry>,
    /// 在途去重表, 靠 token 对不上判定迟到结果.
    pending: HashMap<AppId, u64>,
    /// 下一个审计 token, 只增不回绕 (饱和到顶后停在顶值, 撞上概率忽略).
    next_audit_token: u64,
    generation: u64,
    last_seen_epoch: Option<u64>,
    last_seen_fingerprint: Option<u64>,
}

impl DlcAuditState {
    /// epoch 或指纹变了才递增代数. 首次观察不递增.
    fn sync_generation(&mut self, epoch: u64, fingerprint: u64) -> u64 {
        match (self.last_seen_epoch, self.last_seen_fingerprint) {
            (None, _) => {
                self.last_seen_epoch = Some(epoch);
                self.last_seen_fingerprint = Some(fingerprint);
            }
            (Some(seen_epoch), Some(seen_fingerprint))
                if seen_epoch != epoch || seen_fingerprint != fingerprint =>
            {
                self.last_seen_epoch = Some(epoch);
                self.last_seen_fingerprint = Some(fingerprint);
                self.generation = self.generation.saturating_add(1);
            }
            (Some(_), None) => {
                self.last_seen_fingerprint = Some(fingerprint);
            }
            _ => {}
        }
        self.generation
    }

    /// 条目是否与当前 epoch/代数一致. 失败条目也算一致, 只是不展示.
    fn is_fresh(entry: &DlcAuditEntry, epoch: u64, generation: u64) -> bool {
        entry.epoch == epoch && entry.generation == generation
    }

    /// 事件路径无条件递增代数, 同值替换靠轮询指纹检出.
    fn bump_generation(&mut self, epoch: u64) {
        self.last_seen_epoch = Some(epoch);
        self.generation = self.generation.saturating_add(1);
    }

    /// 登记在途审计, 已在途返回 None.
    fn insert_pending(&mut self, app_id: AppId) -> Option<u64> {
        if self.pending.contains_key(&app_id) {
            return None;
        }
        // token 从 1 起, 0 留作无 token 哨兵.
        let token = self.next_audit_token.saturating_add(1).max(1);
        self.next_audit_token = token;
        self.pending.insert(app_id, token);
        Some(token)
    }

    /// 发送失败回滚: 只删 token 仍对得上的在途登记, 免得误删期间新登记的请求.
    fn rollback_pending(&mut self, app_id: AppId, token: u64) {
        if self.pending.get(&app_id) == Some(&token) {
            self.pending.remove(&app_id);
        }
    }

    /// token 对得上才落盘, 迟到结果直接丢弃.
    fn complete_audit(&mut self, app_id: AppId, token: u64, entry: DlcAuditEntry) -> bool {
        if self.pending.get(&app_id) != Some(&token) {
            return false;
        }
        self.pending.remove(&app_id);
        self.entries.insert(app_id, entry);
        true
    }

    /// 清条目与在途登记, 防迟到结果复活已移除 app.
    fn clear(&mut self, app_id: AppId) {
        self.entries.remove(&app_id);
        self.pending.remove(&app_id);
    }
}

/// 内容指纹: epoch 同值替换时靠它检出变化.
fn rules_fingerprint(rules: &AppRules) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut ids: Vec<AppId> = rules.owned_iter().collect();
    ids.sort_unstable();
    for id in ids {
        hash ^= u64::from(id).wrapping_add(0x9e37_79b9_7f4a_7c15);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        hash ^= hash >> 29;
    }
    hash
}

/// 一次审计请求: 代数随请求走, 审计途中 rules 换代时结果自动作废.
#[derive(Debug, Clone, Copy)]
struct DlcAuditRequest {
    app_id: AppId,
    generation: u64,
    /// 落盘时核对的 token, 对不上说明期间被清理过.
    token: u64,
}

/// 失败条目隔这么久才允许重审, 免得断网时每轮快照都重打一遍.
const DLC_AUDIT_RETRY: Duration = Duration::from_secs(300);

/// 成功审计过了这么久也重审, 才能发现新出的 DLC.
const DLC_AUDIT_TTL: Duration = Duration::from_secs(6 * 3600);

/// 失败冷却是否到期, 用饱和减法防时钟回退.
fn audit_retry_due(entry: &DlcAuditEntry, now: Instant) -> bool {
    entry.failed && now.saturating_duration_since(entry.checked_at) >= DLC_AUDIT_RETRY
}

/// 成功条目是否过了有效期.
fn audit_expired(entry: &DlcAuditEntry, now: Instant) -> bool {
    now.saturating_duration_since(entry.checked_at) >= DLC_AUDIT_TTL
}

struct DlcAuditDone {
    candidates: usize,
    missing: u32,
    failed: bool,
    truncated: bool,
    epoch: u64,
    list_source: String,
}

/// 仅解锁不算缺失, 否则按钮永远消不掉. 先取 epoch 再比对, 撞重载只会作废旧结果.
fn audit_app_dlcs(
    state: &ConfigState,
    steam_root: &Path,
    app_id: AppId,
) -> stt_config::Result<DlcAuditDone> {
    let host = state.host();
    let provider = build_catalog_provider(steam_root, &host.catalog)?;
    let http = catalog_http_get_options(&host.catalog);
    let found = dlc_candidates(
        app_id,
        provider.as_ref(),
        http,
        host.catalog.max_dlc as usize,
    );
    let epoch = state.rules_epoch();
    let (missing, failed) = state.with_rules(|rules| dlc_audit_result(rules, &found, app_id));
    Ok(DlcAuditDone {
        candidates: found.ids.len(),
        missing,
        failed,
        truncated: found.truncated,
        epoch,
        list_source: found.list_source,
    })
}

/// 列表不可信 (none 或截断) 时记失败不计数, 别把低估值当依据.
fn dlc_audit_result(rules: &AppRules, found: &DlcCandidates, main_app: AppId) -> (u32, bool) {
    if found.truncated || !matches!(found.list_source.as_str(), "metadata" | "store") {
        return (0, true);
    }
    (rules_missing_dlc_count(rules, &found.ids, main_app), false)
}

fn rules_missing_dlc_count(rules: &AppRules, candidates: &[AppId], main_app: AppId) -> u32 {
    candidates
        .iter()
        .filter(|&&id| id != main_app && !rules.is_owned(id))
        .count() as u32
}

/// DLC 审计的慢线程: 一次审一个 app, 与 catalog worker 分开, 不挡用户操作.
fn spawn_dlc_audit_worker(
    steam_root: &Path,
    state: &ConfigState,
    audits: &Arc<Mutex<DlcAuditState>>,
) -> Sender<DlcAuditRequest> {
    let (tx, rx) = mpsc::channel::<DlcAuditRequest>();
    let root = steam_root.to_path_buf();
    let state = state.clone();
    let audits = Arc::clone(audits);
    let spawn = std::thread::Builder::new()
        .name("dlc-audit-worker".into())
        .spawn(move || {
            while let Ok(request) = rx.recv() {
                let app_id = request.app_id;
                let result = audit_app_dlcs(&state, &root, app_id);
                // 日志与 epoch 在锁外算, 别拉长临界区.
                let (entry, log_line) = match result {
                    Ok(done) => {
                        // 不可信列表记失败走冷却, 不当 missing=0 成功.
                        let outcome = if done.failed { "err" } else { "ok" };
                        (
                            DlcAuditEntry {
                                missing: done.missing,
                                failed: done.failed,
                                epoch: done.epoch,
                                generation: request.generation,
                                checked_at: Instant::now(),
                            },
                            format!(
                                "dlc_audit={outcome} app_id={app_id} candidates={} missing={} source={} truncated={}",
                                done.candidates, done.missing, done.list_source, done.truncated
                            ),
                        )
                    }
                    Err(error) => (
                        DlcAuditEntry {
                            missing: 0,
                            failed: true,
                            epoch: state.rules_epoch(),
                            generation: request.generation,
                            checked_at: Instant::now(),
                        },
                        format!(
                            "dlc_audit=err app_id={app_id} {}",
                            catalog_error_text(&error)
                        ),
                    ),
                };
                append_host_log(&root, &log_line);
                // token 对不上就丢弃迟到结果, 别复活已移除 app.
                let mut g = audits
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.complete_audit(app_id, request.token, entry);
            }
        });
    if let Err(error) = spawn {
        append_host_log(steam_root, &format!("dlc_audit_worker=spawn_err {error}"));
    }
    tx
}

fn decode_package_chunk(data: &str) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() % 4 != 0 {
        return None;
    }
    let bytes = data.as_bytes();
    let (chunks, _) = bytes.as_chunks::<4>();
    let total_chunks = chunks.len();
    let mut out = Vec::with_capacity(total_chunks * 3);
    for (chunk_index, chunk) in chunks.iter().enumerate() {
        let b0 = base64_digit(chunk[0])?;
        let b1 = base64_digit(chunk[1])?;
        let last = chunk_index + 1 == total_chunks;
        if !last && (chunk[2] == b'=' || chunk[3] == b'=') {
            return None;
        }
        match (chunk[2], chunk[3]) {
            (b'=', b'=') => out.push((b0 << 2) | (b1 >> 4)),
            (x, b'=') => {
                let b2 = base64_digit(x)?;
                out.push((b0 << 2) | (b1 >> 4));
                out.push((b1 << 4) | (b2 >> 2));
            }
            (x, y) => {
                let b2 = base64_digit(x)?;
                let b3 = base64_digit(y)?;
                out.push((b0 << 2) | (b1 >> 4));
                out.push((b1 << 4) | (b2 >> 2));
                out.push((b2 << 6) | b3);
            }
        }
    }
    Some(out)
}

fn base64_digit(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

struct PendingPackageUpload {
    upload_id: String,
    name: String,
    total: u32,
    total_bytes: u64,
    chunks: Vec<Option<Vec<u8>>>,
    received: usize,
    last_activity: std::time::Instant,
}

struct HostPanel {
    steam_root: std::path::PathBuf,
    state: ConfigState,
    channel: String,
    /// 最近操作文案, 用 Arc<Mutex> 让回调与快照共用同一份.
    note: Arc<Mutex<String>>,
    /// 勘察样本只留第一份.
    recon_done: bool,
    /// 各工具的运行状态 (init 时算一次), 给工具中心显示.
    details: stt_config::ToolDetails,
    /// Catalog 拉取只入队, 不阻塞 CDP/面板回调.
    catalog_jobs: SyncSender<CatalogJob>,
    /// 受管缓存, 算一次要扫目录别每轮来.
    managed: Vec<u32>,
    /// 只解锁了 DLC 的已拥有主游戏.
    dlc_only: Vec<u32>,
    managed_names: Arc<std::collections::BTreeMap<u32, String>>,
    managed_original_names: Arc<std::collections::BTreeMap<u32, String>>,
    managed_capsules: Arc<std::collections::BTreeMap<u32, String>>,
    managed_revision: Option<u64>,
    dlc_audits: Arc<Mutex<DlcAuditState>>,
    dlc_audit_tx: Sender<DlcAuditRequest>,
    /// 面板正在分块上传的清单包.
    pending_package: Option<PendingPackageUpload>,
    /// 待 Steam UI 弹出的提示.
    notice: Arc<Mutex<Option<stt_steamui::UiNotice>>>,
    /// 待推到 Steam 视图的信息条.
    infobars: Arc<Mutex<VecDeque<UiInfobar>>>,
    /// 最近导出的清单包路径, 供弹窗按钮定位.
    export_paths: Arc<Mutex<HashMap<u32, PathBuf>>>,
}

fn set_shared_note(note: &Arc<Mutex<String>>, text: impl Into<String>) {
    // poison 也恢复: note 只是 UI 文案, 丢一次旧值比卡死回调划算.
    let mut g = note
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = text.into();
}

fn shared_note(note: &Arc<Mutex<String>>) -> String {
    note.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// 进程内唯一 note 槽: 面板 / catalog / 导入都写这儿, 配置页才能看见.
fn global_note() -> Arc<Mutex<String>> {
    SHARED_NOTE
        .get_or_init(|| Arc::new(Mutex::new(String::new())))
        .clone()
}

/// 主游戏不在规则里但 lua 头带 dlc-only 标记.
fn is_dlc_only_managed(state: &ConfigState, steam_root: &Path, app_id: AppId) -> bool {
    !state.with_rules(|rules| rules.is_owned(app_id))
        && stt_config::is_dlc_only_lua_file(&stt_config::catalog_lua_path(steam_root, app_id))
}

impl HostPanel {
    /// 受管列表; rules 没变就用上一次的.
    fn managed_cached(&mut self) -> &[u32] {
        let revision = self.state.rules_revision();
        if self.managed_revision != Some(revision) {
            (self.managed, self.dlc_only) =
                stt_config::managed_app_lists(&self.state, &self.steam_root);
            let names = stt_config::managed_app_names(&self.steam_root, &self.managed);
            self.managed_names = Arc::new(names.display);
            self.managed_original_names = Arc::new(names.originals);
            self.managed_capsules = Arc::new(stt_config::app_capsule_data_uris(
                &self.steam_root,
                &self.managed,
            ));
            self.managed_revision = Some(revision);
        }
        &self.managed
    }

    /// 给未审/过期/冷却结束的受管 app 排队审计.
    fn request_dlc_audits(&self, managed: &[u32]) {
        self.request_dlc_audits_at(managed, Instant::now());
    }

    /// 同上, 时刻可注入以便合成冷却测试.
    fn request_dlc_audits_at(&self, managed: &[u32], now: Instant) {
        let epoch = self.state.rules_epoch();
        let fingerprint = self.state.with_rules(rules_fingerprint);
        let mut queued = Vec::new();
        {
            let mut g = self
                .dlc_audits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // epoch 或内容变化都递增代数, 旧条目靠代数对不上作废.
            let generation = g.sync_generation(epoch, fingerprint);
            for &id in managed {
                let needs = match g.entries.get(&id) {
                    None => true,
                    // 失败条目先过冷却再重审, 成功条目过期立即重审.
                    Some(entry) if entry.failed => audit_retry_due(entry, now),
                    Some(entry) if !DlcAuditState::is_fresh(entry, epoch, generation) => true,
                    Some(entry) if audit_expired(entry, now) => true,
                    Some(_) => false,
                };
                if needs {
                    if let Some(token) = g.insert_pending(id) {
                        queued.push(DlcAuditRequest {
                            app_id: id,
                            generation,
                            token,
                        });
                    }
                }
            }
        }
        for request in queued {
            // 发送失败必须回滚在途登记, 否则永远卡 pending.
            if self.dlc_audit_tx.send(request).is_err() {
                self.dlc_audits
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .rollback_pending(request.app_id, request.token);
            }
        }
    }

    /// 清条目与在途登记, 防迟到结果复活 app.
    fn clear_dlc_audit(&self, app_id: AppId) {
        self.dlc_audits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear(app_id);
    }

    /// 只含仍受管且有缺失的 app, 与受管列表取交集.
    fn missing_dlc_view(&self, managed: &[u32]) -> std::collections::BTreeMap<u32, u32> {
        let epoch = self.state.rules_epoch();
        let fingerprint = self.state.with_rules(rules_fingerprint);
        let mut g = self
            .dlc_audits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = g.sync_generation(epoch, fingerprint);
        g.entries
            .iter()
            .filter(|(&id, entry)| {
                managed.contains(&id)
                    && !entry.failed
                    && DlcAuditState::is_fresh(entry, epoch, generation)
                    && entry.missing > 0
            })
            .map(|(&id, entry)| (id, entry.missing))
            .collect()
    }

    /// 右键菜单用: 受管 app 的缺失 DLC 数; 过期或没审过返回 None 并触发重审.
    fn missing_dlc(&mut self, app_id: u32) -> Option<u32> {
        self.missing_dlc_at(app_id, Instant::now())
    }

    fn missing_dlc_at(&mut self, app_id: u32, now: Instant) -> Option<u32> {
        if !self.managed_cached().contains(&app_id) {
            return None;
        }
        self.request_dlc_audits_at(&[app_id], now);
        let epoch = self.state.rules_epoch();
        let fingerprint = self.state.with_rules(rules_fingerprint);
        let mut g = self
            .dlc_audits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = g.sync_generation(epoch, fingerprint);
        g.entries
            .get(&app_id)
            .filter(|entry| {
                !entry.failed
                    && DlcAuditState::is_fresh(entry, epoch, generation)
                    && !audit_expired(entry, now)
            })
            .map(|entry| entry.missing)
    }

    fn apply_app_intent(&self, intent: &ConfigIntent, app_id: u32) -> stt_config::Result<String> {
        match intent {
            ConfigIntent::RefreshApp(_) => {
                // 刷新先清旧审计, 不然旧缺失数还当新鲜.
                self.clear_dlc_audit(app_id);
                set_shared_note(&self.note, format!("正在刷新 {app_id}"));
                let dlc_only = is_dlc_only_managed(&self.state, &self.steam_root, app_id);
                let dlc_mode = if dlc_only {
                    // 只写 DLC 的游戏按已选 DLC 重拉, 不另加候选.
                    let existing = stt_config::dlc_only_app_ids_from_lua(&self.steam_root, app_id);
                    if existing.is_empty() {
                        CatalogDlcMode::Full
                    } else {
                        CatalogDlcMode::Selected(existing)
                    }
                } else {
                    default_dlc_mode(&self.state)
                };
                queue_catalog_job(
                    &self.catalog_jobs,
                    CatalogJob {
                        app_id,
                        source: CatalogJobSource::ConfigRefresh,
                        dlc_mode,
                        dlc_only,
                    },
                )?;
                push_infobar(
                    &self.infobars,
                    UiInfobar::new(
                        format!("stt-job-{app_id}"),
                        UiTone::Progress,
                        "正在刷新清单",
                    )
                    .message(format!("AppID {app_id}"))
                    .duration(0),
                );
                Ok(format!("已排队刷新 {app_id}"))
            }
            ConfigIntent::CompleteDlc(_) => {
                // 补全意图一到就清审计, 不然按钮消不掉.
                self.clear_dlc_audit(app_id);
                // 主游戏不在规则里 = 真拥有只解锁 DLC; 菜单里的解锁也走这条.
                let dlc_only = !self.state.with_rules(|rules| rules.is_owned(app_id));
                let (now, queued) = if dlc_only {
                    (
                        format!("正在解锁 {app_id} 的 DLC"),
                        format!("已排队解锁 {app_id} 的 DLC"),
                    )
                } else {
                    (
                        format!("正在补全 {app_id} 的 DLC"),
                        format!("已排队补全 {app_id} 的 DLC"),
                    )
                };
                set_shared_note(&self.note, now);
                queue_catalog_job(
                    &self.catalog_jobs,
                    CatalogJob {
                        app_id,
                        source: CatalogJobSource::CompleteDlc,
                        // 补全的语义就是全量 DLC, 不看全局 auto_dlc 开关.
                        dlc_mode: CatalogDlcMode::Full,
                        dlc_only,
                    },
                )?;
                let title = if dlc_only {
                    "正在解锁 DLC"
                } else {
                    "正在补全 DLC"
                };
                push_infobar(
                    &self.infobars,
                    UiInfobar::new(format!("stt-job-{app_id}"), UiTone::Progress, title)
                        .message(format!("AppID {app_id} · 已加入队列"))
                        .duration(0),
                );
                Ok(queued)
            }
            ConfigIntent::RemoveApp(_) => {
                let dlc_only = is_dlc_only_managed(&self.state, &self.steam_root, app_id);
                let out = remove_from_library(&self.state, &self.steam_root, app_id)?;
                if out.preserved_count > 0 {
                    let note = format!(
                        "AppID {app_id} · 已移除 {} 个脚本，保留 {} 个来源不明或已修改的脚本",
                        out.removed_count, out.preserved_count
                    );
                    push_infobar(
                        &self.infobars,
                        UiInfobar::new(
                            format!("stt-job-{app_id}"),
                            UiTone::Warning,
                            "已保留共享脚本",
                        )
                        .message(note.clone())
                        .duration(6000),
                    );
                    return Ok(note);
                }
                on_library_removed(&self.steam_root, &self.state, app_id);
                // 条目与在途登记一起清, 只删条目会复活已移除 app.
                self.clear_dlc_audit(app_id);
                let title = if dlc_only {
                    "已移除 DLC 解锁"
                } else {
                    "已移除入库"
                };
                push_infobar(
                    &self.infobars,
                    UiInfobar::new(format!("stt-job-{app_id}"), UiTone::Success, title)
                        .message(format!("AppID {app_id}"))
                        .duration(4000),
                );
                Ok(format!("已移除 {app_id} (owned={})", out.owned_count))
            }
            ConfigIntent::ExportPackage(_) => self.start_package_export(app_id),
            ConfigIntent::OpenExportFolder(_) => self.open_export_folder(app_id),
            _ => Err(stt_config::ConfigError::Invalid("不是 app 意图".into())),
        }
    }

    fn start_package_export(&self, app_id: u32) -> stt_config::Result<String> {
        let managed = self
            .state
            .with_rules(|rules| stt_steamclient::configured_in_rules(rules, app_id));
        let prefer_local = stt_steamclient::has_valid_license(app_id) || !managed;
        let lua_dirs = [ConfigState::default_lua_dir(&self.steam_root)];
        set_shared_note(&self.note, format!("正在导出 {app_id} 的清单包…"));
        push_infobar(
            &self.infobars,
            UiInfobar::new(
                format!("stt-job-{app_id}"),
                UiTone::Progress,
                "正在导出清单包",
            )
            .message(format!("AppID {app_id}"))
            .duration(0),
        );
        let root = self.steam_root.clone();
        let note = Arc::clone(&self.note);
        let notice = Arc::clone(&self.notice);
        let export_paths = Arc::clone(&self.export_paths);
        let infobars = Arc::clone(&self.infobars);
        let spawn = std::thread::Builder::new()
            .name(format!("stt-export-{app_id}"))
            .spawn(move || {
                #[cfg(feature = "download-key")]
                let key_lookup: Option<fn(u32) -> Option<String>> =
                    Some(stt_steamclient::real_depot_key);
                #[cfg(not(feature = "download-key"))]
                let key_lookup: Option<fn(u32) -> Option<String>> = None;
                match stt_config::export_app_package(
                    &root,
                    app_id,
                    &lua_dirs,
                    prefer_local,
                    key_lookup,
                ) {
                    Ok(outcome) => {
                        append_host_log(&root, &outcome.summary_line());
                        set_shared_note(&note, outcome.note_line());
                        push_infobar(
                            &infobars,
                            UiInfobar::new(
                                format!("stt-job-{app_id}"),
                                UiTone::Success,
                                "已导出清单包",
                            )
                            .message(format!("AppID {app_id}"))
                            .duration(4000),
                        );
                        let mut meta = Vec::new();
                        if outcome.manifest_files > 0 {
                            meta.push(format!("{} 个 manifest", outcome.manifest_files));
                        }
                        if outcome.keys_from_real > 0 {
                            meta.push(format!("{} 个本机密钥", outcome.keys_from_real));
                        }
                        let mut warnings = Vec::new();
                        if !outcome.missing_keys.is_empty() {
                            let ids = outcome
                                .missing_keys
                                .iter()
                                .map(u32::to_string)
                                .collect::<Vec<_>>()
                                .join(", ");
                            warnings.push(format!("缺少密钥: {ids}"));
                        }
                        if !outcome.missing_manifests.is_empty() {
                            let ids = outcome
                                .missing_manifests
                                .iter()
                                .map(u32::to_string)
                                .collect::<Vec<_>>()
                                .join(", ");
                            warnings.push(format!("缺少 manifest: {ids}"));
                        }
                        export_paths
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(app_id, outcome.path.clone());
                        *notice
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(stt_steamui::UiNotice {
                                app_id,
                                title: "导出完成".into(),
                                headline: outcome.name.clone(),
                                subtitle: format!("清单包已保存 · {}", outcome.source_label()),
                                path: outcome.path.display().to_string(),
                                meta,
                                warning: warnings.join("\n"),
                            });
                    }
                    Err(error) => {
                        append_host_log(&root, &format!("package_export=err app={app_id} {error}"));
                        set_shared_note(&note, format!("失败: {error}"));
                        push_infobar(
                            &infobars,
                            UiInfobar::new(format!("stt-job-{app_id}"), UiTone::Danger, "导出失败")
                                .message(clip_infobar_text(&error.to_string()))
                                .duration(0),
                        );
                    }
                }
            });
        if let Err(error) = spawn {
            append_host_log(
                &self.steam_root,
                &format!("package_export=spawn_err app={app_id} {error}"),
            );
            set_shared_note(&self.note, format!("失败: 导出线程启动失败 {error}"));
            return Err(stt_config::ConfigError::Invalid(format!(
                "导出线程启动失败: {error}"
            )));
        }
        Ok(format!("正在导出 {app_id} 的清单包"))
    }

    fn export_folder_path(&self, app_id: u32) -> stt_config::Result<PathBuf> {
        let path = self
            .export_paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&app_id)
            .cloned()
            .ok_or_else(|| stt_config::ConfigError::Invalid(format!("没有 {app_id} 的导出记录")))?;
        let exports_dir = stt_platform::data_dir(&self.steam_root).join("exports");
        if !path.starts_with(&exports_dir) || !path.is_file() {
            return Err(stt_config::ConfigError::Invalid(format!(
                "导出文件不存在: {}",
                path.display()
            )));
        }
        Ok(path)
    }

    fn open_export_folder(&self, app_id: u32) -> stt_config::Result<String> {
        let path = self.export_folder_path(app_id)?;
        let mut command = std::process::Command::new("explorer.exe");
        // 只给路径本身加引号, 避免 explorer 把 /select, 与路径一起当成一个带引号参数.
        command.raw_arg(format!("/select,\"{}\"", path.display()));
        command.spawn().map_err(|error| {
            stt_config::ConfigError::Invalid(format!("打开资源管理器失败: {error}"))
        })?;
        append_host_log(
            &self.steam_root,
            &format!(
                "package_export=open_folder app={app_id} path={}",
                path.display()
            ),
        );
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_owned();
        push_infobar(
            &self.infobars,
            UiInfobar::new("stt-export-folder", UiTone::Success, "已打开导出目录")
                .message(clip_infobar_text(&name))
                .duration(4000),
        );
        Ok(format!("已打开导出目录 {}", path.display()))
    }

    fn apply_connect_intent(&mut self, intent: &ConfigIntent) -> stt_config::Result<String> {
        if !self.state.tools().is_enabled(ToolId::Connect) {
            return Err(stt_config::ConfigError::Invalid(
                "联机组网工具未开启".into(),
            ));
        }
        // 工具刚开时后台泵可能还在启动, 这里再确保一次.
        ensure_connect_worker(&self.steam_root);
        match intent {
            ConfigIntent::ConnectCreate => stt_steamclient::connect_create_lobby()
                .map(|()| "已请求创建房间".to_owned())
                .map_err(stt_config::ConfigError::Invalid),
            ConfigIntent::ConnectRefresh => stt_steamclient::connect_refresh_lobbies()
                .map(|()| "正在搜索房间".to_owned())
                .map_err(stt_config::ConfigError::Invalid),
            ConfigIntent::ConnectJoin { lobby_id } => {
                let id = lobby_id
                    .parse::<u64>()
                    .map_err(|_| stt_config::ConfigError::Invalid("房间号无效".into()))?;
                stt_steamclient::connect_join_lobby(id)
                    .map(|()| "已请求加入房间".to_owned())
                    .map_err(stt_config::ConfigError::Invalid)
            }
            ConfigIntent::ConnectLeave => stt_steamclient::connect_try_leave_lobby()
                .map(|()| "已离开房间".to_owned())
                .map_err(stt_config::ConfigError::Invalid),
            ConfigIntent::ConnectSendChat { text } => stt_steamclient::connect_send_chat(text)
                .map(|()| "已发送聊天".to_owned())
                .map_err(stt_config::ConfigError::Invalid),
            _ => Err(stt_config::ConfigError::Invalid("不是联机动作".into())),
        }
    }

    fn apply_import_intent(&mut self, intent: &ConfigIntent) -> stt_config::Result<String> {
        match intent {
            ConfigIntent::ImportLua { files } => self.import_lua_files(files),
            ConfigIntent::ImportPackageChunk { .. } => self.accept_package_chunk(intent),
            _ => Err(stt_config::ConfigError::Invalid("不是导入意图".into())),
        }
    }

    fn import_lua_files(&self, files: &[(String, String)]) -> stt_config::Result<String> {
        if !self.state.tools().is_enabled(ToolId::LuaDrop) {
            return Err(stt_config::ConfigError::Invalid(
                "lua_drop tool is disabled".into(),
            ));
        }
        set_shared_note(&self.note, "正在导入本地 lua…");
        push_infobar(
            &self.infobars,
            UiInfobar::new("stt-import", UiTone::Progress, "正在导入 lua").duration(0),
        );
        let report = import_local_texts(&self.state, &self.steam_root, files)?;
        self.finish_import_report(report, "lua_drop=panel")
    }

    fn finish_import_report(
        &self,
        report: stt_config::ImportLocalReport,
        log_tag: &str,
    ) -> stt_config::Result<String> {
        append_host_log(
            &self.steam_root,
            &format!("{log_tag} {}", report.summary_line()),
        );
        if !report.lua_written.is_empty() {
            // 面板线程没有 pattern store, 先触库 present, 热重载走 watch.
            for &app_id in &report.apps {
                library_ux().on_rules_app_present(app_id);
            }
            // 立刻对齐, 不等 watch. 只补缺禁止 reconcile 误删.
            sync_download_runtime(&self.state);
            sync_configured_from_state(&self.state, &self.steam_root);
            if let Some(q) = license_queue() {
                let package_ids = package_ids_from_state(&self.state);
                q.ensure_configured(package_ids.iter().copied());
                let plan = stt_steamclient::notify_license_changed(&q);
                append_host_log(&self.steam_root, &plan.summary_line());
            }
            self.state
                .with_rules(|rules| library_ux().sync_from_rules(rules));
            let queued = library_ux().queue_additions(report.apps.iter().copied());
            append_host_log(
                &self.steam_root,
                &format!("library_additions queued={queued} reason=lua_drop"),
            );
        }
        let note = report.note_line();
        set_shared_note(&self.note, note.clone());
        push_infobar(&self.infobars, import_result_infobar(&note));
        Ok(note)
    }

    fn accept_package_chunk(&mut self, intent: &ConfigIntent) -> stt_config::Result<String> {
        let ConfigIntent::ImportPackageChunk {
            upload_id,
            name,
            index,
            total,
            total_bytes,
            data,
        } = intent
        else {
            return Err(stt_config::ConfigError::Invalid("不是清单包分块".into()));
        };
        if !self.state.tools().is_enabled(ToolId::LuaDrop) {
            self.pending_package = None;
            return Err(stt_config::ConfigError::Invalid(
                "lua_drop tool is disabled".into(),
            ));
        }
        if *total == 0
            || *total > stt_config::MAX_PACKAGE_CHUNKS
            || *index >= *total
            || *total_bytes == 0
            || *total_bytes > stt_config::MAX_PACKAGE_BYTES
        {
            self.pending_package = None;
            return Err(stt_config::ConfigError::Invalid(
                "清单包分块参数无效".into(),
            ));
        }
        if self.pending_package.as_ref().is_some_and(|pending| {
            pending.last_activity.elapsed() > std::time::Duration::from_secs(180)
        }) {
            self.pending_package = None;
        }
        let fresh = match self.pending_package.as_ref() {
            Some(pending) => {
                pending.upload_id != *upload_id
                    || pending.total != *total
                    || pending.total_bytes != *total_bytes
                    || pending.name != *name
            }
            None => true,
        };
        if fresh {
            if let Some(old) = self.pending_package.take() {
                append_host_log(
                    &self.steam_root,
                    &format!("package_import=reset old={} new={upload_id}", old.upload_id),
                );
            }
            self.pending_package = Some(PendingPackageUpload {
                upload_id: upload_id.clone(),
                name: name.clone(),
                total: *total,
                total_bytes: *total_bytes,
                chunks: vec![None; *total as usize],
                received: 0,
                last_activity: std::time::Instant::now(),
            });
        }
        let decoded = match decode_package_chunk(data) {
            Some(bytes) => bytes,
            None => {
                self.pending_package = None;
                return Err(stt_config::ConfigError::Invalid(
                    "清单包分块 base64 无效".into(),
                ));
            }
        };
        if decoded.is_empty() || decoded.len() > stt_config::MAX_PACKAGE_CHUNK_BYTES {
            self.pending_package = None;
            return Err(stt_config::ConfigError::Invalid(
                "清单包分块大小无效".into(),
            ));
        }
        {
            let Some(pending) = self.pending_package.as_mut() else {
                return Err(stt_config::ConfigError::Invalid(
                    "清单包上传状态丢失".into(),
                ));
            };
            let slot = &mut pending.chunks[*index as usize];
            if slot.is_some() {
                return Ok(format!("清单包分块 {}/{} 重复", *index + 1, total));
            }
            *slot = Some(decoded);
            pending.received += 1;
            pending.last_activity = std::time::Instant::now();
            if pending.received < pending.total as usize {
                return Ok(format!("清单包分块 {}/{}", pending.received, pending.total));
            }
        }
        let Some(pending) = self.pending_package.take() else {
            return Err(stt_config::ConfigError::Invalid(
                "清单包上传状态丢失".into(),
            ));
        };
        let mut bytes = Vec::with_capacity(pending.total_bytes as usize);
        for (chunk_index, chunk) in pending.chunks.into_iter().enumerate() {
            let Some(chunk) = chunk else {
                return Err(stt_config::ConfigError::Invalid(format!(
                    "清单包缺少分块 {}",
                    chunk_index + 1
                )));
            };
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() as u64 != pending.total_bytes {
            return Err(stt_config::ConfigError::Invalid(format!(
                "清单包大小不符: 期望 {} 收到 {}",
                pending.total_bytes,
                bytes.len()
            )));
        }
        append_host_log(
            &self.steam_root,
            &format!(
                "package_import=zip name={} bytes={}",
                pending.name,
                bytes.len()
            ),
        );
        set_shared_note(&self.note, "正在导入清单包…");
        push_infobar(
            &self.infobars,
            UiInfobar::new("stt-import", UiTone::Progress, "正在导入清单包").duration(0),
        );
        let report =
            stt_config::import_local_package(&self.state, &self.steam_root, &pending.name, &bytes)?;
        self.finish_import_report(report, "lua_drop=package")
    }
}

impl stt_steamui::PanelBridge for HostPanel {
    fn achievement_session(
        &mut self,
        app_id: u32,
    ) -> Option<Box<dyn stt_steamui::AchievementSession>> {
        Some(Box::new(achievements::Session::new(
            &self.steam_root,
            app_id,
        )))
    }

    fn enabled(&mut self) -> bool {
        self.state.tools().is_enabled(ToolId::ConfigUi)
    }

    fn snapshot(&mut self) -> Option<ConfigSnapshot> {
        let managed = self.managed_cached().to_vec();
        self.request_dlc_audits(&managed);
        // 先算视图再 move managed 进 facts, 免得借用已移动的值.
        let missing_dlc = self.missing_dlc_view(&managed);
        let mut tool_details = self.details.clone();
        tool_details.insert(ToolId::Connect.as_str(), connect_detail(&self.state));
        let facts = stt_config::HostFacts {
            tool_details,
            update_status: update_status(),
            managed,
            managed_names: self.managed_names.clone(),
            managed_original_names: self.managed_original_names.clone(),
            managed_capsules: self.managed_capsules.clone(),
            managed_missing_dlc: missing_dlc,
            connect_runtime: connect_runtime_facts(&self.state),
        };
        let note = shared_note(&self.note);
        Some(ConfigSnapshot::new(
            &self.state,
            &self.channel,
            &note,
            &facts,
        ))
    }

    fn managed_apps(&mut self) -> Vec<u32> {
        self.managed_cached().to_vec()
    }

    fn dlc_only_apps(&mut self) -> Vec<u32> {
        self.managed_cached();
        self.dlc_only.clone()
    }

    fn missing_dlc(&mut self, app_id: u32) -> Option<u32> {
        HostPanel::missing_dlc(self, app_id)
    }

    fn pending_notice(&mut self) -> Option<stt_steamui::UiNotice> {
        self.notice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn on_notice_shown(&mut self, app_id: u32) {
        let mut slot = self
            .notice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_ref().is_some_and(|notice| notice.app_id == app_id) {
            *slot = None;
        }
    }

    fn take_infobars(&mut self) -> Vec<UiInfobar> {
        let mut q = self
            .infobars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.drain(..).collect()
    }

    fn on_intents(&mut self, intents: &[ConfigIntent]) {
        for intent in intents {
            if matches!(intent, ConfigIntent::ImportPackageChunk { .. }) {
                if let Err(e) = self.apply_import_intent(intent) {
                    append_host_log(&self.steam_root, &format!("package_import=err {e}"));
                    set_shared_note(&self.note, format!("失败: {e}"));
                    push_infobar(&self.infobars, intent_error_infobar(intent, &e.to_string()));
                }
                continue;
            }
            let was_store_accel = self.state.tools().is_enabled(ToolId::StoreAccel);
            let previous_store_accel = self.state.host().store_accel;
            // app / 导入意图不写 toml, 只有宿主这儿能处理.
            let done = if intent.is_import() {
                self.apply_import_intent(intent)
            } else if intent.is_connect_action() {
                self.apply_connect_intent(intent)
            } else {
                match intent.app_target() {
                    Some(app_id) => self.apply_app_intent(intent, app_id),
                    None => apply_intent(&self.state, &self.steam_root, intent),
                }
            };
            match done {
                Ok(done) => {
                    reconcile_store_accel(
                        &self.steam_root,
                        was_store_accel,
                        Some(&previous_store_accel),
                        &self.state,
                    );
                    if intent.touches_connect() {
                        sync_connect_from_state(&self.state, &self.steam_root);
                    }
                    append_host_log(&self.steam_root, &format!("config_ui=saved {done}"));
                    // 导入/刷新/补全自己已经写过 note; 其它意图统一 "已保存".
                    if !intent.is_connect_action()
                        && !matches!(
                            intent,
                            ConfigIntent::RefreshApp(_)
                                | ConfigIntent::CompleteDlc(_)
                                | ConfigIntent::ExportPackage(_)
                                | ConfigIntent::OpenExportFolder(_)
                                | ConfigIntent::ImportLua { .. }
                        )
                    {
                        set_shared_note(&self.note, format!("已保存 {done}"));
                    }
                    if let Some(bar) = config_saved_infobar(intent) {
                        push_infobar(&self.infobars, bar);
                    }
                }
                Err(e) => {
                    append_host_log(&self.steam_root, &format!("config_ui=err {e}"));
                    set_shared_note(&self.note, format!("失败: {e}"));
                    push_infobar(&self.infobars, intent_error_infobar(intent, &e.to_string()));
                }
            }
        }
    }

    fn on_recon(&mut self, sample: &str) {
        // 每份都写 (后一份是界面渲染完之后取的, 更有用); 日志只提一次.
        let path = stt_platform::data_dir(&self.steam_root).join("ui-recon.txt");
        if std::fs::write(&path, clip_recon_sample(sample)).is_ok() && !self.recon_done {
            self.recon_done = true;
            append_host_log(
                &self.steam_root,
                &format!("config_ui=recon path={}", path.display()),
            );
        }
    }
}

/// 样本最多 4 KiB 并去控制字符, 页面内容不可信.
fn clip_recon_sample(sample: &str) -> String {
    const MAX_RECON_BYTES: usize = 4096;
    let mut clipped = String::new();
    for ch in sample.chars().filter(|ch| !ch.is_control()) {
        if clipped.len() + ch.len_utf8() > MAX_RECON_BYTES {
            break;
        }
        clipped.push(ch);
    }
    clipped
}

/// CDP 注入按钮并挂配置页. pipe 走不通才回退端口, 最多废一个会话.
fn spawn_store_cdp_bridge(
    steam_root: &Path,
    state: &ConfigState,
    use_pipe: bool,
    details: stt_config::ToolDetails,
) {
    let root = steam_root.to_path_buf();
    let state = state.clone();
    let _ = std::thread::Builder::new()
        .name("store-cdp".into())
        .spawn(move || {
            let note = global_note();
            let infobars = Arc::new(Mutex::new(VecDeque::new()));
            let (catalog_jobs, catalog_feedback) =
                spawn_catalog_worker(&root, &state, &note, &infobars);
            let dlc_audits = Arc::new(Mutex::new(DlcAuditState::default()));
            // epoch 事件兜底回退再回升, 回调只碰 audits 锁不回进 ConfigState.
            {
                let audits_for_epoch = Arc::clone(&dlc_audits);
                state.subscribe_epoch(move |epoch| {
                    let mut g = audits_for_epoch
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    g.bump_generation(epoch);
                });
            }
            let dlc_audit_tx = spawn_dlc_audit_worker(&root, &state, &dlc_audits);
            let mut panel = HostPanel {
                steam_root: root.clone(),
                state: state.clone(),
                channel: channel_label(use_pipe),
                note: Arc::clone(&note),
                recon_done: false,
                details,
                catalog_jobs: catalog_jobs.clone(),
                managed: Vec::new(),
                dlc_only: Vec::new(),
                managed_names: Arc::default(),
                managed_original_names: Arc::default(),
                managed_capsules: Arc::default(),
                managed_revision: None,
                dlc_audits,
                dlc_audit_tx,
                pending_package: None,
                notice: Arc::new(Mutex::new(None)),
                infobars: Arc::clone(&infobars),
                export_paths: Arc::new(Mutex::new(HashMap::new())),
            };
            // 短脚本: 大脚本在 CEF evaluate 上易挂起. 关掉工具就摘按钮.
            let mut make_js = || {
                let mut script = if state.tools().is_enabled(ToolId::CatalogAdd) {
                    let (managed, dlc_only) = stt_config::managed_app_lists(&state, &root);
                    let mut s = String::from(stt_steamui::ui_kit_js());
                    s.push_str(";\n");
                    s.push_str(&stt_steamui::managed_apps_js(&managed));
                    s.push_str(";\n");
                    s.push_str(&stt_steamui::dlc_only_apps_js(&dlc_only));
                    s.push_str(";\n");
                    s.push_str(&stt_steamui::cdp_store_inject_js());
                    s
                } else {
                    stt_steamui::store_teardown_js()
                };
                while let Ok(feedback) = catalog_feedback.try_recv() {
                    script.push_str(";\n");
                    script.push_str(&feedback);
                }
                script
            };
            // 点击只入有界队列; HTTP/落盘由 catalog worker 执行.
            // select_dlc/list 在回调里同步拉列表并回写 picker.
            let mut on_app = |pending: StorePendingJob| -> Option<String> {
                let app_id = pending.app_id;
                if pending.is_dlc_list() {
                    match list_dlcs_from_config(&state, &root, app_id) {
                        Ok(list) => {
                            let items: Vec<serde_json::Value> = list
                                .items
                                .iter()
                                .map(|it| serde_json::json!({"id": it.app_id, "name": it.name}))
                                .collect();
                            let items_json =
                                serde_json::to_string(&items).unwrap_or_else(|_| "[]".into());
                            append_host_log(
                                &root,
                                &format!(
                                    "catalog_dlc_list=ok app_id={app_id} count={} source={} truncated={}",
                                    list.items.len(),
                                    list.list_source,
                                    list.truncated
                                ),
                            );
                            Some(stt_steamui::store_dlc_picker_js(
                                app_id,
                                &items_json,
                                list.truncated,
                                pending.dlc_only,
                            ))
                        }
                        Err(error) => {
                            append_host_log(
                                &root,
                                &format!("catalog_dlc_list=err app_id={app_id} {error}"),
                            );
                            Some(stt_steamui::store_dlc_picker_error_js(app_id, "DLC 列表失败"))
                        }
                    }
                } else {
                    let dlc_mode = match pending.mode.as_str() {
                        "game_only" => CatalogDlcMode::GameOnly,
                        "select_dlc" => CatalogDlcMode::Selected(pending.dlc_ids.clone()),
                        _ => CatalogDlcMode::Full,
                    };
                    let job = CatalogJob {
                        app_id,
                        source: CatalogJobSource::StoreCdp,
                        dlc_mode,
                        dlc_only: pending.dlc_only,
                    };
                    match queue_catalog_job(&catalog_jobs, job) {
                        Ok(()) => Some(stt_steamui::store_button_result_js(
                            app_id,
                            false,
                            if pending.dlc_only {
                                "正在解锁"
                            } else {
                                "正在添加"
                            },
                        )),
                        Err(error) => {
                            append_host_log(
                                &root,
                                &format!(
                                    "catalog_add=queue_err source=store_cdp app_id={app_id} {error}"
                                ),
                            );
                            let action = if pending.dlc_only {
                                "解锁 DLC"
                            } else {
                                "添加入库"
                            };
                            set_shared_note(&note, format!("失败: {action} {app_id}: {error}"));
                            Some(stt_steamui::store_button_result_js(
                                app_id, false, "队列不可用",
                            ))
                        }
                    }
                }
            };
            let mut on_log = |line: String| {
                if line.starts_with("store_cdp=") {
                    append_host_log_at(&root, HostLogLevel::Warn, &line);
                } else {
                    append_host_log(&root, &line);
                }
            };

            if use_pipe {
                // webhelper 起来 + CEF 初始化完要点时间, 给够 30s.
                let ok = stt_steamui::run_store_pipe_loop(
                    Duration::from_millis(600),
                    &mut make_js,
                    &mut on_app,
                    &mut on_log,
                    Duration::from_secs(30),
                    Some(&mut panel),
                );
                if ok {
                    return; // 通道好使, 循环自己会长驻; 走到这说明 Steam 要退了
                }
                // 明确不可用: 记下来, 下次直接用端口, 免得每次都赔一个会话.
                let marker = stt_platform::cef_pipe_fallback_marker(&root);
                let _ = std::fs::write(
                    &marker,
                    "CDP over --remote-debugging-pipe did not come up; \
                     delete this file to retry pipe mode.\n",
                );
                append_host_log(
                    &root,
                    &format!(
                        "cef_debug=pipe_fallback marker={} (restart Steam to use the port channel)",
                        marker.display()
                    ),
                );
                return;
            }

            stt_steamui::run_store_cdp_loop_with_js(
                Duration::from_millis(600),
                &mut make_js,
                &mut on_app,
                &mut on_log,
                Some(&mut panel),
            );
        });
}

fn log_module_hashes(steam_root: &Path) {
    for name in ["steamui.dll", "steamclient64.dll"] {
        let path = steam_root.join(name);
        if !path.is_file() {
            append_host_log(steam_root, &format!("sha256_{name}=missing"));
            continue;
        }
        match stt_platform::sha256_file(&path) {
            Ok(h) => append_host_log(steam_root, &format!("sha256_{name}={h}")),
            Err(e) => append_host_log(steam_root, &format!("sha256_{name}=err {e}")),
        }
    }
}

fn same_root(left: &Path, right: &Path) -> bool {
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

/// 已加载模块来自 Steam 根目录还是 System32.
fn module_origin(steam_root: &Path, name: &str) -> &'static str {
    match stt_platform::module_path_by_name(name) {
        Some(path)
            if path
                .parent()
                .is_some_and(|parent| same_root(parent, steam_root)) =>
        {
            "root"
        }
        Some(_) => "system",
        None => "none",
    }
}

/// 安装环境体检: 旧宿主残留 / 外来注入模块, 混装时一眼能看出来.
fn log_install_env(steam_root: &Path) {
    let mut foreign: Vec<String> = stt_platform::enumerate_modules()
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("opensteamtool") || lower.starts_with("diversion")
        })
        .collect();
    foreign.sort();
    foreign.dedup();
    let foreign = if foreign.is_empty() {
        "none".to_owned()
    } else {
        foreign.join(",")
    };
    let old_host = steam_root
        .join(format!("{}.old", stt_platform::HOST_DLL_NAME))
        .is_file();
    let new_host = steam_root
        .join(format!("{}.new", stt_platform::HOST_DLL_NAME))
        .is_file();
    let dwm_origin = module_origin(steam_root, stt_update::DWMAPI_FILE_NAME);
    let xinput_origin = module_origin(steam_root, stt_update::XINPUT_FILE_NAME);
    let level = if foreign == "none" {
        HostLogLevel::Info
    } else {
        HostLogLevel::Warn
    };
    append_host_log_at(
        steam_root,
        level,
        &format!(
            "host_init=env legacy_dir={} stbase_old={old_host} stbase_new={new_host} dwmapi_module={dwm_origin} xinput_module={xinput_origin} foreign_modules={foreign}",
            stt_platform::legacy_data_dir_exists(steam_root),
        ),
    );
}

const PATTERN_RAW_BASE_URL: &str =
    "https://raw.githubusercontent.com/SteamToolsProject/SteamTools-Patterns/main";
const PATTERN_JSDELIVR_BASE_URL: &str =
    "https://cdn.jsdelivr.net/gh/SteamToolsProject/SteamTools-Patterns@main";
const STEAM_MONITOR_RAW_BASE_URL: &str =
    "https://raw.githubusercontent.com/OpenSteam001/steam-monitor/pattern";
const STEAM_MONITOR_JSDELIVR_BASE_URL: &str =
    "https://cdn.jsdelivr.net/gh/OpenSteam001/steam-monitor@pattern";

#[derive(Debug, Clone, PartialEq, Eq)]
struct PatternDownloadSource {
    name: String,
    base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PatternRefreshJob {
    component: &'static str,
    sha: String,
}

struct BundledPattern {
    component: &'static str,
    dll_sha256: &'static str,
    body: &'static [u8],
}

// 发布脚本准备特征目录, 构建脚本按目录内容生成清单并嵌入 DLL.
include!(concat!(env!("OUT_DIR"), "/pattern_bundle.rs"));

#[derive(Debug, thiserror::Error)]
enum PatternFetchError {
    #[error("pattern HTTP request failed: {0}")]
    Http(#[from] stt_platform::HttpError),
    #[error("pattern metadata is invalid: {0}")]
    Metadata(#[from] stt_metadata::MetadataError),
    #[error("pattern response is not UTF-8: {0}")]
    Utf8(#[from] std::str::Utf8Error),
    #[error("{resource} HTTP status {status}")]
    UnexpectedStatus { resource: &'static str, status: u16 },
    #[error("manifest channel is {actual}, expected stable")]
    UnexpectedChannel { actual: String },
    #[error("pattern response has no entries")]
    EmptyPattern,
    #[error("pattern cache write failed: {0}")]
    Cache(#[from] io::Error),
    #[error("no pattern download source is configured")]
    NoSources,
}

fn pattern_http_options() -> stt_platform::WinHttpGetOptions {
    stt_platform::WinHttpGetOptions {
        timeouts: stt_platform::WinHttpTimeouts {
            resolve_ms: 2_000,
            connect_ms: 2_000,
            send_ms: 2_000,
            receive_ms: 3_000,
        },
        max_body_bytes: 512 * 1024,
    }
}

fn pattern_download_sources(config: &PatternSection) -> Vec<PatternDownloadSource> {
    let mut sources = Vec::new();
    let mut push_unique = |name: String, base_url: String| {
        let base_url = base_url.trim().trim_end_matches('/').to_owned();
        if !base_url.is_empty()
            && !sources.iter().any(|source: &PatternDownloadSource| {
                source.base_url.eq_ignore_ascii_case(&base_url)
            })
        {
            sources.push(PatternDownloadSource { name, base_url });
        }
    };
    push_unique("patterns_main".into(), PATTERN_RAW_BASE_URL.into());
    push_unique("patterns_jsd".into(), PATTERN_JSDELIVR_BASE_URL.into());
    for (index, mirror) in config.mirrors.iter().enumerate() {
        push_unique(format!("patterns_mirror_{}", index + 1), mirror.clone());
    }
    sources
}

fn fetch_pattern_manifest(
    sources: &[PatternDownloadSource],
) -> Result<(stt_metadata::PatternManifest, String), PatternFetchError> {
    let mut last_error = None;
    for source in sources {
        let url = format!(
            "{}/manifests/stable.json",
            source.base_url.trim_end_matches('/')
        );
        match stt_platform::winhttp_get(&url, pattern_http_options()) {
            Ok(response) if (200..300).contains(&response.status) => {
                match stt_metadata::PatternManifest::parse(&response.body) {
                    Ok(manifest) if manifest.channel() == "stable" => {
                        return Ok((manifest, source.name.clone()));
                    }
                    Ok(manifest) => {
                        last_error = Some(PatternFetchError::UnexpectedChannel {
                            actual: manifest.channel().to_owned(),
                        });
                    }
                    Err(error) => last_error = Some(error.into()),
                }
            }
            Ok(response) => {
                last_error = Some(PatternFetchError::UnexpectedStatus {
                    resource: "manifest",
                    status: response.status,
                });
            }
            Err(error) => last_error = Some(error.into()),
        }
    }
    Err(last_error.unwrap_or(PatternFetchError::NoSources))
}

fn is_pattern_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// SHA 对不上时的回退源顺序.
fn pattern_sha_sources(
    component: &str,
    sha: &str,
    project_sources: &[PatternDownloadSource],
) -> Option<Vec<(String, String)>> {
    if !matches!(component, "steamui" | "steamclient") || !is_pattern_sha256(sha) {
        return None;
    }
    let sha = sha.to_ascii_lowercase();
    let rel = format!("{component}/{sha}.toml");
    let mut sources: Vec<(String, String)> = project_sources
        .iter()
        .map(|source| {
            (
                source.name.clone(),
                format!("{}/{rel}", source.base_url.trim_end_matches('/')),
            )
        })
        .collect();
    sources.extend([
        (
            "steam_monitor".into(),
            format!("{STEAM_MONITOR_RAW_BASE_URL}/{rel}"),
        ),
        (
            "steam_monitor_jsd".into(),
            format!("{STEAM_MONITOR_JSDELIVR_BASE_URL}/{rel}"),
        ),
    ]);
    Some(sources)
}

fn store_pattern_body(
    steam_root: &Path,
    component: &str,
    sha: &str,
    body: &[u8],
) -> Result<(), PatternFetchError> {
    let text = std::str::from_utf8(body)?;
    let map = stt_metadata::PatternMap::parse_str(component, text)?;
    if map.is_empty() {
        return Err(PatternFetchError::EmptyPattern);
    }
    let path = stt_platform::pattern_cache_file(steam_root, component, sha);
    write_pattern_cache(&path, body)?;
    Ok(())
}

fn fetch_pattern_at_sources(
    steam_root: &Path,
    component: &str,
    sha: &str,
    sources: &[(String, String)],
    preferred: Option<&str>,
) -> Result<Option<String>, PatternFetchError> {
    let mut ordered: Vec<&(String, String)> = sources.iter().collect();
    if let Some(preferred) = preferred {
        if let Some(index) = ordered
            .iter()
            .position(|source| source.0.as_str() == preferred)
        {
            let source = ordered.remove(index);
            ordered.insert(0, source);
        }
    }
    let mut last_error = None;
    for (source, url) in ordered {
        match stt_platform::winhttp_get(url, pattern_http_options()) {
            Ok(response) if (200..300).contains(&response.status) => {
                match store_pattern_body(steam_root, component, sha, &response.body) {
                    Ok(()) => return Ok(Some(source.clone())),
                    Err(error) => last_error = Some(error),
                }
            }
            Ok(_) => {}
            Err(error) => last_error = Some(error.into()),
        }
    }
    match last_error {
        Some(error) => Err(error),
        None => Ok(None),
    }
}

fn fetch_remote_pattern(
    steam_root: &Path,
    component: &str,
    dll: &str,
    sha: &str,
    manifest: &stt_metadata::PatternManifest,
    sources: &[PatternDownloadSource],
    preferred: Option<&str>,
) -> Result<Option<String>, PatternFetchError> {
    let Some(relative_path) = manifest.matching_pattern(component, dll, sha)? else {
        return Ok(None);
    };
    let ordered: Vec<(String, String)> = sources
        .iter()
        .map(|source| {
            (
                source.name.clone(),
                format!("{}/{relative_path}", source.base_url.trim_end_matches('/')),
            )
        })
        .collect();
    fetch_pattern_at_sources(steam_root, component, sha, &ordered, preferred)
}

/// manifest 未收录本机 SHA 时, 按文件名向 Patterns / steam-monitor 要 toml.
fn fetch_remote_pattern_by_sha(
    steam_root: &Path,
    component: &str,
    sha: &str,
    sources: &[PatternDownloadSource],
    preferred: Option<&str>,
) -> Result<Option<String>, PatternFetchError> {
    let Some(candidates) = pattern_sha_sources(component, sha, sources) else {
        return Ok(None);
    };
    fetch_pattern_at_sources(steam_root, component, sha, &candidates, preferred)
}

fn bundled_pattern(component: &str, sha: &str) -> Option<&'static [u8]> {
    BUNDLED_PATTERNS
        .iter()
        .find(|pattern| {
            pattern.component == component && pattern.dll_sha256.eq_ignore_ascii_case(sha)
        })
        .map(|pattern| pattern.body)
}

fn pattern_cache_is_valid(component: &str, path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| stt_metadata::PatternMap::parse_str(component, &text).ok())
        .is_some_and(|patterns| !patterns.is_empty())
}

fn materialize_bundled_pattern(
    steam_root: &Path,
    component: &str,
    sha: &str,
) -> Result<bool, PatternFetchError> {
    let Some(body) = bundled_pattern(component, sha) else {
        return Ok(false);
    };
    materialize_pattern_body(steam_root, component, sha, body)
}

fn materialize_pattern_body(
    steam_root: &Path,
    component: &str,
    sha: &str,
    body: &[u8],
) -> Result<bool, PatternFetchError> {
    let primary = stt_platform::pattern_cache_file(steam_root, component, sha);
    if pattern_cache_is_valid(component, &primary) {
        return Ok(false);
    }
    store_pattern_body(steam_root, component, sha, body)?;
    Ok(true)
}

const PATTERN_REFRESH_MARKER: &str = ".last_refresh";

fn pattern_refresh_due_at(
    now_unix_secs: u64,
    last_unix_secs: Option<u64>,
    interval_hours: u32,
) -> bool {
    last_unix_secs
        .is_none_or(|last| now_unix_secs.saturating_sub(last) >= u64::from(interval_hours) * 3600)
}

fn pattern_refresh_due(steam_root: &Path, interval_hours: u32) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let last = std::fs::read_to_string(
        stt_platform::data_dir(steam_root)
            .join("pattern")
            .join(PATTERN_REFRESH_MARKER),
    )
    .ok()
    .and_then(|value| value.trim().parse().ok());
    pattern_refresh_due_at(now, last, interval_hours)
}

fn mark_pattern_refresh(steam_root: &Path) {
    let path = stt_platform::data_dir(steam_root)
        .join("pattern")
        .join(PATTERN_REFRESH_MARKER);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let _ = std::fs::write(path, now.to_string());
}

fn refresh_pattern_cache(
    steam_root: &Path,
    sources: &[PatternDownloadSource],
    jobs: &[PatternRefreshJob],
) {
    if jobs.is_empty() {
        return;
    }
    mark_pattern_refresh(steam_root);
    for job in jobs {
        match fetch_remote_pattern_by_sha(steam_root, job.component, &job.sha, sources, None) {
            Ok(Some(source)) => append_host_log(
                steam_root,
                &format!(
                    "pattern_{}=update source={source} sha={} apply=next_start",
                    job.component, job.sha
                ),
            ),
            Ok(None) => append_host_log(
                steam_root,
                &format!("pattern_{}=update miss sha={}", job.component, job.sha),
            ),
            Err(error) => append_host_log(
                steam_root,
                &format!(
                    "pattern_{}=update unavailable ({error}) sha={}",
                    job.component, job.sha
                ),
            ),
        }
    }
}

fn spawn_pattern_refresh(
    steam_root: &Path,
    sources: &[PatternDownloadSource],
    jobs: &[PatternRefreshJob],
) {
    if jobs.is_empty() {
        return;
    }
    let root = steam_root.to_path_buf();
    let sources = sources.to_vec();
    let jobs = jobs.to_vec();
    let count = jobs.len();
    match std::thread::Builder::new()
        .name("pattern-update".into())
        .spawn(move || refresh_pattern_cache(&root, &sources, &jobs))
    {
        Ok(_) => append_host_log(steam_root, &format!("pattern_update=queued count={count}")),
        Err(error) => append_host_log(
            steam_root,
            &format!("pattern_update=spawn failed ({error})"),
        ),
    }
}

fn write_pattern_cache(path: &Path, body: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "pattern path has no parent"))?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "pattern path has no UTF-8 filename",
            )
        })?;
    std::fs::create_dir_all(parent)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let temporary = parent.join(format!(".{name}.{}-{nonce}.tmp", std::process::id()));
    let write_result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(body)?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }

    if !path.exists() {
        return match std::fs::rename(&temporary, path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = std::fs::remove_file(&temporary);
                Err(error)
            }
        };
    }
    // Windows rename 不覆盖已存在文件: 先把旧文件挪开, 失败再回滚.
    let old = parent.join(format!(".{name}.{}.old", std::process::id()));
    let _ = std::fs::remove_file(&old);
    if let Err(error) = std::fs::rename(path, &old) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    match std::fs::rename(&temporary, path) {
        Ok(()) => {
            let _ = std::fs::remove_file(&old);
            Ok(())
        }
        Err(error) => {
            let _ = std::fs::rename(&old, path);
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

/// pattern 缓存结构版本; 本地缓存通过解析后记录, 在线刷新由独立周期控制.
const PATTERN_CACHE_REV: &str = "2";

fn pattern_cache_rev_path(steam_root: &Path) -> std::path::PathBuf {
    stt_platform::data_dir(steam_root)
        .join("pattern")
        .join(".cache_rev")
}

fn pattern_cache_rev_is_stale(steam_root: &Path) -> bool {
    std::fs::read_to_string(pattern_cache_rev_path(steam_root))
        .map(|value| value.trim() != PATTERN_CACHE_REV)
        .unwrap_or(true)
}

fn write_pattern_cache_rev(steam_root: &Path) {
    let path = pattern_cache_rev_path(steam_root);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, PATTERN_CACHE_REV);
}

fn log_pattern_probe(steam_root: &Path, config: &PatternSection) -> stt_metadata::PatternStore {
    let mut store = stt_metadata::PatternStore::new();
    let bundled_commit = if BUNDLED_PATTERN_COMMIT.is_empty() {
        "none"
    } else {
        BUNDLED_PATTERN_COMMIT
    };
    append_host_log(
        steam_root,
        &format!(
            "pattern_bundle=commit={bundled_commit} count={}",
            BUNDLED_PATTERNS.len()
        ),
    );
    let sources = pattern_download_sources(config);
    let refresh_due =
        config.update_enabled && pattern_refresh_due(steam_root, config.update_interval_hours);
    let mut refresh_jobs = Vec::new();
    let mut remote_manifest: Option<
        Result<(stt_metadata::PatternManifest, String), PatternFetchError>,
    > = None;
    let rev_stale = pattern_cache_rev_is_stale(steam_root);
    if rev_stale {
        append_host_log(
            steam_root,
            &format!("pattern_cache_rev=stale want={PATTERN_CACHE_REV}"),
        );
    }
    let mut rev_complete = true;
    for component in ["steamui", "steamclient"] {
        let dll = if component == "steamui" {
            "steamui.dll"
        } else {
            "steamclient64.dll"
        };
        let path = steam_root.join(dll);
        let sha = match stt_platform::sha256_file(&path) {
            Ok(h) => h,
            Err(_) => {
                rev_complete = false;
                append_host_log(
                    steam_root,
                    &format!("pattern_{component}=skip (dll hash unavailable)"),
                );
                continue;
            }
        };

        let primary = stt_platform::pattern_cache_file(steam_root, component, &sha);
        let mut local_ready = pattern_cache_is_valid(component, &primary);
        if !local_ready {
            match materialize_bundled_pattern(steam_root, component, &sha) {
                Ok(true) => {
                    local_ready = true;
                    append_host_log(
                        steam_root,
                        &format!("pattern_{component}=bundled source=builtin sha={sha}"),
                    );
                }
                Ok(false) => {}
                Err(error) => append_host_log(
                    steam_root,
                    &format!("pattern_{component}=bundle failed ({error}) sha={sha}"),
                ),
            }
        }

        if local_ready && refresh_due {
            refresh_jobs.push(PatternRefreshJob {
                component,
                sha: sha.clone(),
            });
        } else if !local_ready && config.update_enabled {
            let mut fetched = false;
            let manifest_source = match remote_manifest
                .get_or_insert_with(|| fetch_pattern_manifest(&sources))
            {
                Ok((manifest, source)) => {
                    match fetch_remote_pattern(
                        steam_root,
                        component,
                        dll,
                        &sha,
                        manifest,
                        &sources,
                        Some(source),
                    ) {
                        Ok(Some(remote_source)) => {
                            fetched = true;
                            append_host_log(
                                steam_root,
                                &format!(
                                    "pattern_{component}=remote source={remote_source} build={} sha={sha}",
                                    manifest.steam_build()
                                ),
                            );
                        }
                        Ok(None) => {}
                        Err(error) => append_host_log(
                            steam_root,
                            &format!(
                                "pattern_{component}=manifest unavailable ({error}) sha={sha}"
                            ),
                        ),
                    }
                    Some(source.clone())
                }
                Err(error) => {
                    append_host_log(
                        steam_root,
                        &format!("pattern_{component}=manifest unavailable ({error}) sha={sha}"),
                    );
                    None
                }
            };
            if !fetched {
                match fetch_remote_pattern_by_sha(
                    steam_root,
                    component,
                    &sha,
                    &sources,
                    manifest_source.as_deref(),
                ) {
                    Ok(Some(source)) => {
                        fetched = true;
                        append_host_log(
                            steam_root,
                            &format!("pattern_{component}=remote source={source} sha={sha}"),
                        );
                    }
                    Ok(None) => append_host_log(
                        steam_root,
                        &format!("pattern_{component}=remote miss sha={sha}"),
                    ),
                    Err(error) => append_host_log(
                        steam_root,
                        &format!("pattern_{component}=remote unavailable ({error}) sha={sha}"),
                    ),
                }
            }
            local_ready = fetched && pattern_cache_is_valid(component, &primary);
        }

        let legacy = stt_platform::legacy_pattern_cache_file(steam_root, component, &sha);
        let loaded = store.load_with_fallback(component, &primary, Some(&legacy));
        if loaded.is_err() {
            rev_complete = false;
        }
        match loaded {
            Ok(loaded) => append_host_log(
                steam_root,
                &format!(
                    "pattern_{component}=loaded entries={} path={} legacy={}",
                    store.map(component).map(|m| m.len()).unwrap_or(0),
                    loaded.path.display(),
                    loaded.legacy
                ),
            ),
            Err(e) => append_host_log(
                steam_root,
                &format!("pattern_{component}=disabled ({e}) sha={sha}"),
            ),
        }
    }
    if rev_stale {
        if rev_complete {
            write_pattern_cache_rev(steam_root);
            append_host_log(
                steam_root,
                &format!("pattern_cache_rev=refreshed rev={PATTERN_CACHE_REV}"),
            );
        } else {
            append_host_log(
                steam_root,
                "pattern_cache_rev=deferred (local pattern unavailable)",
            );
        }
    }
    spawn_pattern_refresh(steam_root, &sources, &refresh_jobs);
    store
}

fn log_library_ux_plan(
    steam_root: &Path,
    state: &ConfigState,
    patterns: &stt_metadata::PatternStore,
) -> stt_steamui::LibraryUxInstallReport {
    let tools = state.tools();
    let ux = library_ux();
    // 受管集合与购买时间同步给状态机 (RunFrame/FillIn 只读它).
    state.with_rules(|rules| {
        ux.sync_from_rules(rules);
        for app_id in rules.owned_iter() {
            ux.on_rules_app_present(app_id);
        }
    });
    let report = stt_steamui::try_install_library_detours(&tools, patterns, ux);
    append_host_log(steam_root, &report.summary_line());
    if let Some(detail) = &report.detail {
        append_host_log(steam_root, &format!("library_ux=detail {detail}"));
    }
    report
}

fn setup_package_layer(
    steam_root: &Path,
    state: &ConfigState,
    patterns: &stt_metadata::PatternStore,
) -> stt_steamclient::PackageInstallReport {
    let queue = Arc::new(LicenseQueue::new());
    let configured = Arc::new(RwLock::new(HashSet::new()));
    // seed 主 app 与 depot id, 不只 owned 主 app.
    let package_ids = package_ids_from_state(state);
    {
        let mut g = configured
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.extend(package_ids.iter().copied());
    }
    queue.seed_injected_from_owned(package_ids.iter().copied());

    let _ = LICENSE_QUEUE.set(Arc::clone(&queue));
    let _ = CONFIGURED_APPS.set(Arc::clone(&configured));
    // OnceLock 已被测试占用时再补一次 gate.
    stt_steamclient::register_runtime(Arc::clone(&queue), Arc::clone(&configured));
    stt_steamclient::refresh_configured_gate();
    stt_steamclient::set_ui_action_handler(apply_ui_license_action);
    // 已共享 configured Arc, 只填本地锁即可.
    append_host_log(
        steam_root,
        &format!(
            "package=license_queue seeded_injected={} configured={}",
            queue.injected_len(),
            configured
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
        ),
    );

    append_host_log(steam_root, "package=try_install begin");
    let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stt_steamclient::try_install_package_hooks(&state.tools(), patterns)
    }));
    let report = match report {
        Ok(r) => r,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_owned()
            };
            append_host_log(steam_root, &format!("package=try_install PANIC {msg}"));
            stt_steamclient::plan_package_install(&state.tools(), patterns, "steamclient")
                .with_detail(format!("panic during attach: {msg}"))
        }
    };
    append_host_log(steam_root, &report.summary_line());
    if let Some(d) = report.attach_detail() {
        append_host_log(steam_root, &format!("package=detail {d}"));
    }
    if stt_steamclient::is_attached() {
        let (checks, forges) = stt_steamclient::hook_stats();
        append_host_log(
            steam_root,
            &format!(
                "package=hooks attached (CheckAppOwnership+GetPackageInfo) \
                 check_hits={checks} forge_hits={forges}"
            ),
        );
    } else {
        append_host_log(
            steam_root,
            "package=hooks not attached (logic-only or failed)",
        );
    }
    report
}

/// IPC 票据 forge 层: 读配置定模式, 注册 dump sink, 装 IPCProcessMessage detour.
///
/// 模式 off 时不装任何 hook. record 只 dump 不改写; forge 待布局确认后启用.
fn setup_ipc_layer(steam_root: &Path, state: &ConfigState, patterns: &stt_metadata::PatternStore) {
    let mode_str = state.host().ticket.ipc_forge_mode.clone();
    let mode = stt_steamclient::ipc_hooks::IpcForgeMode::parse(&mode_str);
    stt_steamclient::ipc_hooks::set_ipc_forge_mode(mode);

    if mode == stt_steamclient::ipc_hooks::IpcForgeMode::Off {
        append_host_log(steam_root, "ipc=off");
        return;
    }

    // record 摘要 / forge 事件写 host.log; 票字节已在 steamclient 侧脱敏.
    let root = steam_root.to_path_buf();
    stt_steamclient::ipc_hooks::set_log_sink(Box::new(move |line| {
        append_host_log(&root, &format!("ipc {line}"));
    }));

    // forge 模式喂 donor 票池 + 当前账号; record/off 不喂 (forge 才用).
    if mode == stt_steamclient::ipc_hooks::IpcForgeMode::Forge {
        let account = stt_config::active_account_id(steam_root);
        let pool = build_donor_pool(steam_root, account);
        append_host_log(
            steam_root,
            &format!(
                "ipc=donor pool={} account={}",
                pool.len(),
                account.unwrap_or(0)
            ),
        );
        stt_steamclient::ipc_hooks::set_donor_pool(pool, account);
    }

    // SteamStub 的 appticket 读取也走 ConfigStoreGetBinary, 与 download_kit 门禁解耦.
    #[cfg(feature = "download-key")]
    if mode == stt_steamclient::ipc_hooks::IpcForgeMode::Forge {
        match stt_steamclient::try_install_config_store_ticket_hook(patterns) {
            Ok(()) => append_host_log(steam_root, "ticket_stub=hook attached"),
            Err(error) => append_host_log(steam_root, &format!("ticket_stub=hook skipped {error}")),
        }
    }

    // onlinefix 启动 hook: 缺 pattern 时按符号跳过, 不阻挡 IPC 安装.
    if mode == stt_steamclient::ipc_hooks::IpcForgeMode::Forge {
        stt_steamclient::set_game_name_root(steam_root);
        match stt_steamclient::try_install_presence_net_hook(patterns) {
            Ok(()) => append_host_log(steam_root, "presence_net=hook attached"),
            Err(error) => {
                append_host_log(steam_root, &format!("presence_net=hook skipped {error}"))
            }
        }
        match stt_steamclient::try_install_net_hooks(patterns) {
            Ok(()) => append_host_log(steam_root, "net_consumers=hook attached"),
            Err(error) => {
                append_host_log(steam_root, &format!("net_consumers=hook skipped {error}"))
            }
        }
        let report = stt_steamclient::try_install_onlinefix_hooks(patterns);
        append_host_log(steam_root, &report.summary_line());
    }

    append_host_log(steam_root, "ipc=try_install begin");
    let report = try_install_ipc(steam_root, patterns);
    append_host_log(steam_root, &report.summary_line());
}

/// 构建 donor 票池: localconfig 真票 + HKCU 注册表枚举, 解码成字节.
///
/// 只收够长 (>128 签名区) 且票内账号等于当前账号的票. 多账号共用同一 appid
/// (如 228980) 时, 必须先按账号过滤, 否则 HashMap 会留住别的账号的票.
fn build_donor_pool(steam_root: &Path, account: Option<u32>) -> Vec<(stt_core::AppId, Vec<u8>)> {
    use std::collections::HashMap;
    let mut pool: HashMap<stt_core::AppId, Vec<u8>> = HashMap::new();

    // localconfig 真票优先 (Steam 自存, 最可信).
    for t in stt_config::local_ticket_candidates(steam_root) {
        if let Some(acc) = account {
            if t.account_id != acc {
                continue;
            }
        }
        if let Ok(bytes) = stt_platform::decode_ticket_hex(&t.hex) {
            if bytes.len() > 128 {
                pool.entry(t.app_id).or_insert(bytes);
            }
        }
    }
    // HKCU 注册表枚举兜底.
    for (app_id, bytes) in stt_platform::enumerate_app_tickets(512) {
        if bytes.len() <= 128 {
            continue;
        }
        if let Some(acc) = account {
            // 票内 SteamID 在偏移 8, 低 32 位即账号.
            if bytes.len() < 16 {
                continue;
            }
            let lo = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
            if lo != acc {
                continue;
            }
        }
        pool.entry(app_id).or_insert(bytes);
    }
    pool.into_iter().collect()
}

/// 装 IPCProcessMessage detour (init 与 watch rearm 共用).
///
/// steamclient64 晚加载时 init 会 ModuleNotLoaded, watch 周期重试补挂.
/// 不在这里写日志, 由调用方决定怎么节流.
fn try_install_ipc(steam_root: &Path, patterns: &stt_metadata::PatternStore) -> IpcInstallReport {
    // steamclient SHA 用于查方法表门禁.
    let sha = match stt_platform::sha256_file(&steam_root.join("steamclient64.dll")) {
        Ok(h) => h,
        Err(e) => {
            return IpcInstallReport {
                status: IpcInstallStatus::Failed,
                detail: Some(format!("sha err {e}")),
            };
        }
    };

    let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stt_steamclient::ipc_hooks::try_install_ipc_hooks(patterns, &sha)
    }));
    match report {
        Ok(r) => r,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_owned()
            };
            IpcInstallReport {
                status: IpcInstallStatus::Failed,
                detail: Some(format!("PANIC {msg}")),
            }
        }
    }
}

fn download_env_enabled(name: &str) -> bool {
    match std::env::var(name) {
        Ok(value) => {
            let value = value.trim().to_ascii_lowercase();
            !matches!(value.as_str(), "0" | "off" | "false" | "no")
        }
        Err(_) => true,
    }
}

fn plan_download_layer(
    steam_root: &Path,
    state: &ConfigState,
    patterns: &stt_metadata::PatternStore,
) -> stt_steamclient::DownloadKitReport {
    sync_download_runtime(state);
    let report = build_download_report(state, patterns);
    #[cfg(any(
        feature = "download-manifest",
        feature = "download-key",
        feature = "download-token",
        feature = "download-request-code"
    ))]
    let report = {
        let mut report = report;
        #[cfg(feature = "download-manifest")]
        stt_steamclient::try_install_manifest_hook(&mut report, patterns);
        #[cfg(feature = "download-key")]
        stt_steamclient::try_install_depot_key_hook(&mut report, patterns);
        #[cfg(feature = "download-token")]
        stt_steamclient::try_install_access_token_hook(&mut report, patterns);
        #[cfg(feature = "download-request-code")]
        stt_steamclient::try_install_manifest_code_hooks(&mut report, patterns);
        report
    };
    append_host_log(
        steam_root,
        &format!("download_kit {}", report.summary_line()),
    );
    report
}

fn build_download_report(
    state: &ConfigState,
    patterns: &stt_metadata::PatternStore,
) -> stt_steamclient::DownloadKitReport {
    let request_code = matches!(
        state.host().manifest.url.as_str(),
        "20770407" | "manifestdex" | "opensteamtool" | "steamrun" | "wudrm"
    );
    let data = state.with_rules(|rules| stt_steamclient::DownloadDataAvailability {
        manifest: rules.has_manifest_overrides(),
        key: rules.has_depot_keys(),
        token: has_configured_access_token(rules),
        request_code,
    });
    let switches = stt_steamclient::DownloadRuntimeSwitches {
        manifest: download_env_enabled("STEAMTOOLS_DOWNLOAD_MANIFEST"),
        key: download_env_enabled("STEAMTOOLS_DOWNLOAD_KEY"),
        token: download_env_enabled("STEAMTOOLS_DOWNLOAD_TOKEN"),
        request_code: download_env_enabled("STEAMTOOLS_DOWNLOAD_REQUEST_CODE"),
    };
    stt_steamclient::plan_download_kit(
        &state.tools(),
        patterns,
        "steamclient",
        stt_steamclient::DownloadFeatureSet::compiled(),
        switches,
        data,
    )
}

fn has_configured_access_token(rules: &AppRules) -> bool {
    rules
        .owned_iter()
        .any(|app_id| rules.access_token(app_id).is_some_and(|token| token != 0))
}

#[cfg(any(
    feature = "download-manifest",
    feature = "download-key",
    feature = "download-token",
    feature = "download-request-code"
))]
#[derive(Debug, Default)]
struct DownloadRuntimeSnapshot {
    #[cfg(feature = "download-manifest")]
    manifests: std::collections::HashMap<stt_core::DepotId, stt_core::ManifestOverride>,
    #[cfg(feature = "download-key")]
    keys: std::collections::HashMap<stt_core::DepotId, String>,
    #[cfg(feature = "download-token")]
    tokens: std::collections::HashMap<AppId, u64>,
    #[cfg(feature = "download-request-code")]
    request_code_depots: HashSet<stt_core::DepotId>,
}

#[cfg(any(
    feature = "download-manifest",
    feature = "download-key",
    feature = "download-token",
    feature = "download-request-code"
))]
fn capture_download_runtime_snapshot(
    state: &ConfigState,
    switches: stt_steamclient::DownloadRuntimeSwitches,
) -> DownloadRuntimeSnapshot {
    let tool_enabled = state.tools().is_enabled(ToolId::DownloadKit);
    #[cfg(feature = "download-manifest")]
    let manifest_enabled = tool_enabled && switches.manifest;
    #[cfg(feature = "download-key")]
    let key_enabled = tool_enabled && switches.key;
    #[cfg(feature = "download-token")]
    let token_enabled = tool_enabled && switches.token;
    #[cfg(feature = "download-request-code")]
    let request_code_enabled = tool_enabled && switches.request_code;

    state.with_rules(|rules| DownloadRuntimeSnapshot {
        #[cfg(feature = "download-manifest")]
        manifests: if manifest_enabled {
            rules
                .manifest_overrides_iter()
                .map(|(depot_id, over)| (depot_id, over.clone()))
                .collect()
        } else {
            std::collections::HashMap::new()
        },
        #[cfg(feature = "download-key")]
        keys: if key_enabled {
            rules
                .depot_keys_iter()
                .map(|(depot_id, key)| (depot_id, key.to_owned()))
                .collect()
        } else {
            std::collections::HashMap::new()
        },
        #[cfg(feature = "download-token")]
        tokens: if token_enabled {
            rules
                .owned_iter()
                .filter_map(|app_id| {
                    rules
                        .access_token(app_id)
                        .filter(|token| *token != 0)
                        .map(|token| (app_id, token))
                })
                .collect()
        } else {
            std::collections::HashMap::new()
        },
        #[cfg(feature = "download-request-code")]
        request_code_depots: if request_code_enabled {
            rules
                .owned_iter()
                .flat_map(|app_id| rules.app_depots(app_id).iter().copied())
                .collect()
        } else {
            HashSet::new()
        },
    })
}

fn sync_download_runtime(state: &ConfigState) {
    #[cfg(any(
        feature = "download-manifest",
        feature = "download-key",
        feature = "download-token",
        feature = "download-request-code"
    ))]
    let snapshot = capture_download_runtime_snapshot(
        state,
        stt_steamclient::DownloadRuntimeSwitches {
            manifest: download_env_enabled("STEAMTOOLS_DOWNLOAD_MANIFEST"),
            key: download_env_enabled("STEAMTOOLS_DOWNLOAD_KEY"),
            token: download_env_enabled("STEAMTOOLS_DOWNLOAD_TOKEN"),
            request_code: download_env_enabled("STEAMTOOLS_DOWNLOAD_REQUEST_CODE"),
        },
    );

    #[cfg(feature = "download-manifest")]
    stt_steamclient::replace_manifest_overrides(snapshot.manifests);

    #[cfg(feature = "download-key")]
    {
        let report = stt_steamclient::replace_depot_keys(snapshot.keys);
        // accepted/rejected 不进常规日志 (热路径); snapshot 长度看 download_key_stats.
        let _ = report;
    }

    #[cfg(feature = "download-token")]
    let _ = stt_steamclient::replace_access_tokens(snapshot.tokens);

    #[cfg(feature = "download-request-code")]
    let _ = stt_steamclient::replace_manifest_code_depots(snapshot.request_code_depots);

    #[cfg(not(any(
        feature = "download-manifest",
        feature = "download-key",
        feature = "download-token",
        feature = "download-request-code"
    )))]
    let _ = state;
}

#[cfg(any(
    feature = "download-manifest",
    feature = "download-key",
    feature = "download-token",
    feature = "download-request-code"
))]
fn download_hook_rearm_pending() -> bool {
    #[cfg(feature = "download-manifest")]
    if !stt_steamclient::is_manifest_hook_attached() {
        return true;
    }
    #[cfg(feature = "download-key")]
    if !stt_steamclient::is_depot_key_hook_attached() {
        return true;
    }
    #[cfg(feature = "download-token")]
    if !stt_steamclient::is_access_token_hook_attached() {
        return true;
    }
    #[cfg(feature = "download-request-code")]
    if !stt_steamclient::is_manifest_code_hook_attached() {
        return true;
    }
    false
}

struct ToolDetailsContext<'a> {
    steam_root: &'a Path,
    state: &'a ConfigState,
    library_ux: &'a stt_steamui::LibraryUxInstallReport,
    package: &'a stt_steamclient::PackageInstallReport,
    download: &'a stt_steamclient::DownloadKitReport,
    use_pipe: bool,
    caught: bool,
}

/// 工具运行状态, 开着不等于跑起来了.
fn tool_details(context: ToolDetailsContext<'_>) -> stt_config::ToolDetails {
    let ToolDetailsContext {
        steam_root,
        state,
        library_ux,
        package,
        download,
        use_pipe,
        caught,
    } = context;
    let tools = state.tools();
    let catalog = match state.host().catalog.mode {
        CatalogMode::Disabled => "数据来源已禁用",
        CatalogMode::CustomHttp => "数据来源: 自定义接口",
        CatalogMode::Lua => "数据来源: 本地脚本",
        CatalogMode::Community => "数据来源: 社区多源",
        CatalogMode::Mock => "数据来源: 开发模式",
    };
    let mut d = stt_config::ToolDetails::new();
    d.insert(
        ToolId::CatalogAdd.as_str(),
        if !tools.is_enabled(ToolId::CatalogAdd) {
            "已关闭, 商店页不挂添加入库按钮".to_owned()
        } else if caught {
            format!(
                "{catalog}; 经 {} 注入商店页; {}",
                channel_label(use_pipe),
                package.detail_for_ui()
            )
        } else {
            format!(
                "{catalog}; 调试通道没截到 steamwebhelper; {}",
                package.detail_for_ui()
            )
        },
    );
    d.insert(
        ToolId::LibraryUx.as_str(),
        match library_ux.status {
            stt_steamui::LibraryUxInstallStatus::Disabled => "已关闭".to_owned(),
            stt_steamui::LibraryUxInstallStatus::PatternMissing => {
                "缺 steamui pattern, 本层已降级".to_owned()
            }
            stt_steamui::LibraryUxInstallStatus::SymbolsMissing => {
                format!("缺符号: {}", library_ux.missing.join(","))
            }
            stt_steamui::LibraryUxInstallStatus::SignatureMismatch => {
                format!(
                    "pattern 入口签名不匹配, 未挂 detour: {}",
                    library_ux.missing.join(",")
                )
            }
            stt_steamui::LibraryUxInstallStatus::LogicOnly => {
                format!(
                    "状态机就绪 ({} 个符号), 业务 detour 未挂",
                    library_ux.resolved.len()
                )
            }
            stt_steamui::LibraryUxInstallStatus::HooksAttached => "detour 已挂上".to_owned(),
        },
    );
    d.insert(
        ToolId::ConfigUi.as_str(),
        format!("就是这个界面, 经 {}", channel_label(use_pipe)),
    );
    d.insert(ToolId::DownloadKit.as_str(), download.detail_for_ui());
    d.insert(
        ToolId::StoreAccel.as_str(),
        store_accel_detail(steam_root, state),
    );
    d.insert(
        ToolId::LuaDrop.as_str(),
        if !tools.is_enabled(ToolId::LuaDrop) {
            "已关闭, 面板拖入不会导入".to_owned()
        } else {
            "已启用: 在「脚本目录」页拖入 .lua 文件".to_owned()
        },
    );
    d
}

fn connect_id_string(id: u64) -> String {
    if id == 0 {
        String::new()
    } else {
        id.to_string()
    }
}

fn connect_runtime_facts(state: &ConfigState) -> stt_config::ConnectRuntimeFacts {
    let enabled = state.tools().is_enabled(ToolId::Connect);
    let view = stt_steamclient::connect_shared_view();
    let start_error = match stt_steamclient::connect_status() {
        stt_steamclient::ConnectStatus::Failed(reason) => {
            if reason == "未启动" {
                String::new()
            } else {
                reason
            }
        }
        stt_steamclient::ConnectStatus::NotSteam => "Steam 未运行".to_owned(),
        stt_steamclient::ConnectStatus::LibraryMissing => "缺少 steam_api64.dll".to_owned(),
        _ => String::new(),
    };
    let error = if !enabled {
        String::new()
    } else if !view.error.is_empty() {
        view.error.clone()
    } else {
        start_error
    };
    stt_config::ConnectRuntimeFacts {
        active: view.active,
        phase: view.phase.as_str().to_owned(),
        effective_mode: view.mode.clone(),
        steam_id: connect_id_string(view.steam_id),
        lobby_id: connect_id_string(view.lobby_id),
        host_id: connect_id_string(view.host_id),
        is_host: view.is_host,
        listening: view.listening,
        local_clients: view.local_clients,
        searching: view.searching,
        tun_ip: view.tun_ip.clone(),
        tun_device: view.tun_device.clone(),
        routes: view
            .routes
            .iter()
            .map(|route| stt_config::ConnectTunRouteView {
                ip: route.ip.clone(),
                steam_id: route.steam_id.to_string(),
                name: route.name.clone(),
                is_local: route.is_local,
            })
            .collect(),
        members: view
            .members
            .iter()
            .map(|m| stt_config::ConnectMemberView {
                steam_id: m.steam_id.to_string(),
                name: m.name.clone(),
                link: m.link,
            })
            .collect(),
        lobbies: view
            .lobbies
            .iter()
            .map(|l| stt_config::ConnectLobbyView {
                id: l.id.to_string(),
                name: l.name.clone(),
                host_name: l.host_name.clone(),
                host_id: l.host_id.to_string(),
                mode: l.mode.clone(),
                members: l.members,
            })
            .collect(),
        chat: view
            .chat
            .iter()
            .map(|c| stt_config::ConnectChatView {
                sender_id: c.sender_id.to_string(),
                sender_name: c.sender_name.clone(),
                text: c.text.clone(),
            })
            .collect(),
        invite_lobby: connect_id_string(view.invite_lobby),
        error,
    }
}

fn connect_detail(state: &ConfigState) -> String {
    if !state.tools().is_enabled(ToolId::Connect) {
        return "已关闭".to_owned();
    }
    let config = &state.host().connect;
    let view = stt_steamclient::connect_shared_view();
    let mode = if view.mode.is_empty() {
        config.mode.as_str()
    } else {
        view.mode.as_str()
    };
    match stt_steamclient::connect_status() {
        stt_steamclient::ConnectStatus::Active => {
            if view.lobby_id != 0 {
                let members = view.members.len();
                if mode == "tun" {
                    if view.tun_ip.is_empty() {
                        format!("已连接: tun 模式, IP 协商中, 房间成员 {members}")
                    } else {
                        format!(
                            "已连接: tun 模式, 虚拟 IP {}, 房间成员 {members}",
                            view.tun_ip
                        )
                    }
                } else {
                    format!("已连接: {mode} 模式, 房间成员 {members}")
                }
            } else if mode == "tun" {
                "已启动: tun 模式".to_owned()
            } else {
                format!(
                    "已启动: {mode} 模式, 本机 {} -> {}",
                    config.bind_port, config.local_port
                )
            }
        }
        stt_steamclient::ConnectStatus::Failed(reason) => format!("启动失败: {reason}"),
        stt_steamclient::ConnectStatus::Disabled
        | stt_steamclient::ConnectStatus::NotSteam
        | stt_steamclient::ConnectStatus::LibraryMissing => {
            if mode == "tun" {
                "待启动: tun 模式".to_owned()
            } else {
                format!(
                    "待启动: {mode} 模式, 本机 {} -> {}",
                    config.bind_port, config.local_port
                )
            }
        }
    }
}

fn spawn_connect_worker(steam_root: &Path) -> bool {
    let root = steam_root.to_path_buf();
    std::thread::Builder::new()
        .name("connect".into())
        .spawn(move || {
            run_connect_worker(root);
            CONNECT_WORKER_RUNNING.store(false, Ordering::Release);
        })
        .is_ok()
}

fn connect_error_is_transient(err: &str) -> bool {
    err.contains("ConnectToGlobalUser failed")
        || err.contains("Cannot create IPC pipe")
        || err.contains("Steam 未运行")
        || err.contains("联机辅助进程已退出")
}

fn run_connect_worker(root: PathBuf) {
    let prepare = |helper: &Path| {
        let files = connect_bundle::prepare(helper)?;
        append_host_log(
            &root,
            &format!(
                "connect_helper name={} verified={} admin={}",
                stt_steamclient::CONNECT_HELPER_FILE_NAME,
                files.len(),
                stt_platform::is_elevated(),
            ),
        );
        Ok(files)
    };
    let mut last_wait = String::new();
    loop {
        if matches!(
            stt_steamclient::connect_status(),
            stt_steamclient::ConnectStatus::Disabled
        ) {
            return;
        }
        let probe = match stt_steamclient::connect_start_with_helper(prepare) {
            Ok(probe) => probe,
            Err(err) => {
                if matches!(
                    stt_steamclient::connect_status(),
                    stt_steamclient::ConnectStatus::Disabled
                ) {
                    return;
                }
                if connect_error_is_transient(&err) {
                    // Steam 还没登录完, 清掉错误让界面显示"连接中", 稍后重试.
                    stt_steamclient::clear_connect_start_failure();
                    if err != last_wait {
                        append_host_log(&root, &format!("connect_wait {err}"));
                        last_wait = err;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
                append_host_log(&root, &format!("connect_start=err {err}"));
                return;
            }
        };
        last_wait.clear();
        append_host_log(
            &root,
            &format!(
                "connect_probe steam_running={} init={} sockets={} messages={} matchmaking={} steam_id_set={}",
                probe.steam_running,
                probe.init_ok,
                probe.networking_sockets,
                probe.networking_messages,
                probe.matchmaking,
                probe.steam_id != 0,
            ),
        );
        let mut previous = std::sync::Arc::new(stt_steamclient::ConnectView::default());
        while stt_steamclient::connect_is_ready() {
            stt_steamclient::connect_pump();
            let view = stt_steamclient::connect_shared_view();
            if !view.error.is_empty() && view.error != previous.error {
                append_host_log(
                    &root,
                    &format!("connect_room_error {}", clip_infobar_text(&view.error)),
                );
            }
            if view.lobby_id != previous.lobby_id || view.phase != previous.phase {
                append_host_log(
                    &root,
                    &format!(
                        "connect_room phase={:?} mode={} lobby_set={} members={} tun_ip_set={} tun_device={} routes={}",
                        view.phase,
                        view.mode,
                        view.lobby_id != 0,
                        view.members.len(),
                        !view.tun_ip.is_empty(),
                        view.tun_device,
                        view.routes.len()
                    ),
                );
            }
            if view.mode == "tun"
                && !view.tun_ip.is_empty()
                && (view.tun_ip != previous.tun_ip
                    || view.tun_device != previous.tun_device
                    || view.routes.len() != previous.routes.len())
            {
                append_host_log(
                    &root,
                    &format!(
                        "connect_tun ip_set=true device={} routes={}",
                        view.tun_device,
                        view.routes.len()
                    ),
                );
            }
            previous = view;
            std::thread::sleep(Duration::from_millis(10));
        }
        if matches!(
            stt_steamclient::connect_status(),
            stt_steamclient::ConnectStatus::Disabled
        ) {
            return;
        }
        // 辅助进程退出 (Steam 重启等), 稍后重试.
        append_host_log(&root, "connect_retry helper exited");
        stt_steamclient::clear_connect_start_failure();
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn store_accel_runtime_active(port: u16) -> bool {
    store_accel_runtime()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active
        .as_ref()
        .is_some_and(|instance| instance.port == port)
}

fn store_accel_detail(_steam_root: &Path, state: &ConfigState) -> String {
    if !state.tools().is_enabled(ToolId::StoreAccel) {
        return "已关闭".to_owned();
    }
    let config = state.host().store_accel;
    match config.egress {
        StoreAccelEgress::Disabled => {
            "degraded: 未配置出口, 不会修改系统 PAC".to_owned()
        }
        StoreAccelEgress::DirectDns if !store_accel_runtime_active(config.listen_port) => format!(
            "degraded: DLL 内代理线程未运行; local_direct: 直连 DNS 兼容模式, 监听 127.0.0.1:{}",
            config.listen_port
        ),
        StoreAccelEgress::DirectDns => {
            "local_direct: 直连 DNS 兼容模式, 当前网络可能不稳定".to_owned()
        }
        StoreAccelEgress::LocalCdn
            if !store_accel_runtime_active(config.listen_port)
                && !config.clash_fallback.is_empty() =>
        {
            format!(
                "degraded: DLL 内代理线程未运行; local_direct: 本地 CDN/DNS 优选; clash_fallback: 已配置; 监听 127.0.0.1:{}",
                config.listen_port
            )
        }
        StoreAccelEgress::LocalCdn if !store_accel_runtime_active(config.listen_port) => format!(
            "degraded: DLL 内代理线程未运行; local_direct: 本地 CDN/DNS 优选, 监听 127.0.0.1:{}",
            config.listen_port
        ),
        StoreAccelEgress::LocalCdn if config.clash_fallback.is_empty() => {
            format!(
                "local_direct: 本地 CDN/DNS 优选已配置, 动态请求失败后无 Clash 回退; 监听 127.0.0.1:{}",
                config.listen_port
            )
        }
        StoreAccelEgress::LocalCdn => format!(
            "local_direct: 本地 CDN/DNS 优先; clash_fallback: 动态和必要静态请求失败最多回退一次; 监听 127.0.0.1:{}",
            config.listen_port
        ),
        StoreAccelEgress::HttpConnect if !store_accel_runtime_active(config.listen_port) => {
            format!(
                "degraded: DLL 内代理线程未运行; user_connect: 自有中继已配置, 监听 127.0.0.1:{}",
                config.listen_port
            )
        }
        StoreAccelEgress::HttpConnect => format!(
            "user_connect: 自有中继已配置, DLL 内 PAC + CONNECT 正在监听 127.0.0.1:{}",
            config.listen_port
        ),
    }
}

fn reconcile_store_accel(
    steam_root: &Path,
    was_enabled: bool,
    previous: Option<&StoreAccelSection>,
    state: &ConfigState,
) {
    let host = state.host();
    let enabled = state.tools().is_enabled(ToolId::StoreAccel);
    let config_changed = previous.is_some_and(|old| old != &host.store_accel);
    if !enabled && !was_enabled {
        return;
    }
    if !enabled {
        stop_store_accel(
            steam_root,
            previous.map_or(host.store_accel.listen_port, |old| old.listen_port),
        );
        return;
    }
    if was_enabled && !config_changed {
        return;
    }
    if was_enabled {
        stop_store_accel(
            steam_root,
            previous.map_or(host.store_accel.listen_port, |old| old.listen_port),
        );
    }
    if host.store_accel.egress == StoreAccelEgress::Disabled {
        append_host_log(steam_root, "store_accel=not_configured egress=disabled");
        return;
    }
    start_store_accel(steam_root, &host.store_accel);
}

fn start_store_accel(steam_root: &Path, config: &StoreAccelSection) {
    let stop = Arc::new(AtomicBool::new(false));
    let port = config.listen_port;
    let egress = store_accel_egress_name(config.egress);
    if stt_store_accel::request_stop(port).is_ok() {
        append_host_log(
            steam_root,
            &format!("store_accel=legacy_helper_stop port={port}"),
        );
        wait_for_store_accel_port_release(port);
    }
    let generation = {
        let mut runtime = store_accel_runtime()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        runtime.generation = runtime.generation.wrapping_add(1);
        let generation = runtime.generation;
        runtime.active = Some(StoreAccelInstance {
            generation,
            port,
            stop: Arc::clone(&stop),
            thread: None,
        });
        generation
    };
    let root = steam_root.to_path_buf();
    let thread_stop = Arc::clone(&stop);
    let worker = std::thread::Builder::new()
        .name("store-accel".into())
        .spawn(move || {
            let result = stt_store_accel::run(&root, thread_stop);
            clear_store_accel_runtime(generation);
            match result {
                Ok(()) => append_host_log(
                    &root,
                    &format!("store_accel=stopped generation={generation}"),
                ),
                Err(error) => append_host_log(
                    &root,
                    &format!("store_accel=runtime_error generation={generation} error={error}"),
                ),
            }
        });
    match worker {
        Ok(thread) => {
            let mut thread = Some(thread);
            let retained = {
                let mut runtime = store_accel_runtime()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(instance) = runtime
                    .active
                    .as_mut()
                    .filter(|instance| instance.generation == generation)
                {
                    instance.thread = thread.take();
                    true
                } else {
                    false
                }
            };
            if retained {
                append_host_log(
                    steam_root,
                    &format!(
                        "store_accel=start_requested generation={generation} port={port} egress={egress} mode=in_process"
                    ),
                );
            }
        }
        Err(error) => {
            clear_store_accel_runtime(generation);
            append_host_log(
                steam_root,
                &format!("store_accel=start_error generation={generation} error={error}"),
            );
        }
    }
}

fn clear_store_accel_runtime(generation: u64) {
    let mut runtime = store_accel_runtime()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if runtime
        .active
        .as_ref()
        .is_some_and(|instance| instance.generation == generation)
    {
        runtime.active = None;
    }
}

fn stop_store_accel(steam_root: &Path, fallback_port: u16) {
    let active = {
        let mut runtime = store_accel_runtime()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        runtime.active.take()
    };
    let port = active
        .as_ref()
        .map_or(fallback_port, |instance| instance.port);
    match stt_store_accel::request_stop(port) {
        Ok(()) => append_host_log(
            steam_root,
            &format!("store_accel=stop_requested port={port} mode=in_process"),
        ),
        Err(error) => append_host_log(
            steam_root,
            &format!("store_accel=stop_signal port={port} error={error}"),
        ),
    }
    if let Some(mut instance) = active {
        instance.stop.store(true, Ordering::Release);
        if let Some(thread) = instance.thread.take() {
            let _ = thread.join();
        }
    }
    wait_for_store_accel_port_release(port);
}

fn wait_for_store_accel_port_release(port: u16) {
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    for _ in 0..10 {
        if TcpListener::bind(address).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

const fn store_accel_egress_name(egress: StoreAccelEgress) -> &'static str {
    match egress {
        StoreAccelEgress::Disabled => "disabled",
        StoreAccelEgress::DirectDns => "direct_dns",
        StoreAccelEgress::LocalCdn => "local_cdn",
        StoreAccelEgress::HttpConnect => "http_connect",
    }
}

/// inbox 单文件大小上限: 超过就当噪音跳过, 不读.
const MAX_INBOX_FILE_BYTES: u64 = 1024 * 1024;

/// bad_line 日志不回显整行内容: 去掉控制字符再截到 120 字符.
fn clip_bad_line(line: &str) -> String {
    const MAX_BAD_LINE_CHARS: usize = 120;
    line.chars()
        .filter(|ch| !matches!(ch, '\0' | '\r' | '\n'))
        .take(MAX_BAD_LINE_CHARS)
        .collect()
}

/// inbox 每行一个 app_id 入库. 只入有界队列, 满就丢不阻塞轮询.
fn process_inbox(
    steam_root: &Path,
    state: &ConfigState,
    catalog_jobs: &SyncSender<CatalogJob>,
    seen: &mut std::collections::HashSet<std::path::PathBuf>,
) {
    let dir = stt_platform::inbox_dir(steam_root);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    for ent in rd.flatten() {
        let path = ent.path();
        if !path.is_file() {
            continue;
        }
        let is_txt = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("txt"));
        if !is_txt {
            continue;
        }
        // 符号链接与超大文件都不读, 防路径劫持与内存打爆.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || meta.len() > MAX_INBOX_FILE_BYTES {
            append_host_log(
                steam_root,
                &format!(
                    "catalog_add=inbox skip path={} reason={}",
                    path.display(),
                    if meta.file_type().is_symlink() {
                        "symlink"
                    } else {
                        "large"
                    }
                ),
            );
            continue;
        }
        if !seen.insert(path.clone()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            append_host_log(
                steam_root,
                &format!("catalog_add=inbox read_err path={}", path.display()),
            );
            continue;
        };
        let mut any = false;
        for (lineno, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Ok(app_id) = line.parse::<u32>() else {
                append_host_log(
                    steam_root,
                    &format!(
                        "catalog_add=inbox bad_line path={} line={} text={}",
                        path.display(),
                        lineno + 1,
                        clip_bad_line(line)
                    ),
                );
                continue;
            };
            any = true;
            let job = CatalogJob {
                app_id,
                source: CatalogJobSource::Inbox,
                dlc_mode: default_dlc_mode(state),
                dlc_only: false,
            };
            if let Err(error) = queue_catalog_job(catalog_jobs, job) {
                // 有界队列, 满就丢这一次, 不阻塞 watch 轮询.
                append_host_log(
                    steam_root,
                    &format!("catalog_add=queue_err source=inbox app_id={app_id} {error}"),
                );
            }
        }
        if !any {
            append_host_log(
                steam_root,
                &format!("catalog_add=inbox empty path={}", path.display()),
            );
        }
        // 处理完挪到 done 才摘 seen, 不然集合越攒越大.
        let done_dir = dir.join("done");
        let _ = std::fs::create_dir_all(&done_dir);
        if let Some(name) = path.file_name() {
            let dest = done_dir.join(name);
            if std::fs::rename(&path, &dest).is_ok() {
                seen.remove(&path);
            }
        }
    }
}

/// 持续补挂 hook, 模块陆续加载且 webhelper 会被重拉, 故不设终点.
#[derive(Default)]
struct CefRearm {
    ticks: u32,
    modules: usize,
    caught: bool,
    warned: bool,
    /// 与 init 时一致, 否则补挂会把通道悄悄切回端口.
    use_pipe: bool,
}

impl CefRearm {
    /// 每 8 个 watch tick 补挂一次 (~2s).
    const EVERY: u32 = 8;

    /// pipe 模式没有端口, 别在日志里打出假端口.
    fn channel_label(&self) -> String {
        channel_label(self.use_pipe)
    }
    /// 这么久还没截到就写诊断 (~20s), 够覆盖冷启动.
    const WARN_AFTER: u32 = 80;

    fn tick(&mut self, steam_root: &Path, state: &ConfigState) {
        self.ticks += 1;
        if !self.ticks.is_multiple_of(Self::EVERY) {
            return;
        }
        let r = stt_steamui::install_cef_debug_hook(needs_cef_channel(state), self.use_pipe);
        if r.modules.len() > self.modules {
            self.modules = r.modules.len();
            append_host_log(steam_root, &format!("{} (rearm)", r.summary_line()));
        }
        if !self.caught && r.caught_webhelper() {
            self.caught = true;
            append_host_log(
                steam_root,
                &format!("cef_debug=caught webhelper via={}", self.channel_label()),
            );
            // 探路: 看能否干净塞进 fd 3/4.
            if let Some(snap) = stt_steamui::take_launch_snapshot() {
                append_host_log(steam_root, &format!("cef_debug=launch_params {snap}"));
            }
        }
        if !self.caught && !self.warned && self.ticks >= Self::WARN_AFTER {
            self.warned = true;
            let (calls, seen, rewrites) = stt_steamui::cef_debug_stats();
            let (iat_hooks, iat_examined) = stt_steamui::cef_debug_iat_stats();
            // calls=0: hook 没挂到发起调用的模块.
            // calls>0 且 seen=0: 拉起 webhelper 的不是这两个 API 或参数没认出来.
            append_host_log_at(
                steam_root,
                HostLogLevel::Warn,
                &format!(
                    "cef_debug=missed_webhelper calls={calls} webhelper={seen} rewrites={rewrites} \
                     iat_hooks={iat_hooks} iat_examined={iat_examined} channel={} \
                     (webhelper kept its own arguments; no debug channel of ours)",
                    self.channel_label()
                ),
            );
        }
    }
}

fn run_watch_loop(
    steam_root: &Path,
    state: &ConfigState,
    use_pipe: bool,
    patterns: stt_metadata::PatternStore,
) {
    let mut toml_watch = stt_config::host_toml_watcher(steam_root, WATCH_DEBOUNCE);
    let mut lua_watch = stt_config::lua_files_watcher(steam_root, WATCH_DEBOUNCE);
    let mut inbox_seen: std::collections::HashSet<std::path::PathBuf> =
        std::collections::HashSet::new();
    // inbox 只入队, 由这里独立的有界 worker 处理; 反馈通道没人读, 丢弃即可.
    let watch_note = global_note();
    let watch_infobars = Arc::new(Mutex::new(VecDeque::new()));
    let (catalog_jobs, _catalog_feedback) =
        spawn_catalog_worker(steam_root, state, &watch_note, &watch_infobars);

    // 定期重扫目录, 好把新建的 .lua 纳入监视.
    let mut rescan_ticks: u32 = 0;
    let mut cef_rearm = CefRearm {
        use_pipe,
        ..CefRearm::default()
    };
    // steamclient64 常比 host 晚加载; init 时没挂上就在 watch 里补.
    let mut package_rearm_ticks: u32 = 0;
    let mut package_attached_logged = stt_steamclient::is_attached();
    // IPC hook 同样等 steamclient64 晚加载; record/forge 模式下周期重试.
    let mut ipc_rearm_ticks: u32 = 0;
    let mut ipc_attached_logged = stt_steamclient::ipc_hooks::is_ipc_hook_attached();
    let mut onlinefix_ready_logged = stt_steamclient::is_onlinefix_hook_ready();
    let mut presence_ready_logged = stt_steamclient::is_presence_net_hook_attached();
    let mut net_ready_logged = stt_steamclient::is_net_hooks_attached();
    let mut last_package_hook_stats = ((0, 0), (0, None));
    let mut last_library_stats = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut last_addition_stats = (0u64, 0u64, 0usize);
    let mut library_seeded = false;
    let mut last_stats_log_at = Instant::now();
    let mut package_wait_log = WaitLog::new(Instant::now());
    let mut ipc_wait_log = WaitLog::new(Instant::now());
    let mut library_rearm_ticks: u32 = 0;
    let mut library_attached_logged = stt_steamui::library_detour_attached();
    #[cfg(feature = "download-manifest")]
    let mut manifest_attached_logged = stt_steamclient::is_manifest_hook_attached();
    #[cfg(feature = "download-manifest")]
    let mut last_manifest_stats = stt_steamclient::manifest_hook_stats();
    #[cfg(feature = "download-manifest")]
    let mut manifest_wait_log = WaitLog::new(Instant::now());
    #[cfg(feature = "download-key")]
    let mut key_attached_logged = stt_steamclient::is_depot_key_hook_attached();
    #[cfg(feature = "download-key")]
    let mut last_key_stats = stt_steamclient::depot_key_hook_stats();
    #[cfg(feature = "download-key")]
    let mut key_wait_log = WaitLog::new(Instant::now());
    #[cfg(feature = "download-token")]
    let mut token_attached_logged = stt_steamclient::is_access_token_hook_attached();
    #[cfg(feature = "download-token")]
    let mut last_token_stats = stt_steamclient::access_token_hook_stats();
    #[cfg(feature = "download-token")]
    let mut token_wait_log = WaitLog::new(Instant::now());
    #[cfg(feature = "download-request-code")]
    let mut request_code_attached_logged = stt_steamclient::is_manifest_code_hook_attached();
    #[cfg(feature = "download-request-code")]
    let mut last_request_code_stats = stt_steamclient::manifest_code_hook_stats();
    #[cfg(feature = "download-request-code")]
    let mut request_code_wait_log = WaitLog::new(Instant::now());

    loop {
        std::thread::sleep(WATCH_POLL);
        process_inbox(steam_root, state, &catalog_jobs, &mut inbox_seen);
        cef_rearm.tick(steam_root, state);
        let stats_due = last_stats_log_at.elapsed() >= STATS_LOG_INTERVAL;

        // ~2s 一轮: 未 attach 且 catalog_add 开着则重试 package hooks.
        package_rearm_ticks = package_rearm_ticks.wrapping_add(1);
        library_rearm_ticks = library_rearm_ticks.wrapping_add(1);
        let package_hook_stats = (
            stt_steamclient::hook_stats(),
            stt_steamclient::package_info_stats(),
        );
        if stats_due && package_hook_stats != last_package_hook_stats {
            let ((checks, forged), (package0_calls, package0_status)) = package_hook_stats;
            append_host_log(
                steam_root,
                &format!(
                    "package_stats checks={} forged={} package0_calls={} package0_status={}",
                    checks,
                    forged,
                    package0_calls,
                    package0_status
                        .map_or_else(|| "unknown".to_owned(), |status| status.to_string())
                ),
            );
            last_package_hook_stats = package_hook_stats;
            last_stats_log_at = Instant::now();
        }

        // 库 UX detour 统计: 有变化且到采样窗口才写.
        let library_stats = stt_steamui::library_detour_stats();
        let addition_stats = stt_steamui::library_addition_stats();
        if stats_due
            && (library_stats != last_library_stats || addition_stats != last_addition_stats)
            && (library_stats != (0, 0, 0, 0, 0) || addition_stats != (0, 0, 0))
        {
            append_host_log(
                steam_root,
                &format!(
                    "library_ux_stats run_frame={} drained={} fill_in={} build_complete={} mark_changes={} additions_pushed={} additions_gave_up={} additions_pending={}",
                    library_stats.0, library_stats.1, library_stats.2, library_stats.3, library_stats.4,
                    addition_stats.0, addition_stats.1, addition_stats.2
                ),
            );
            last_library_stats = library_stats;
            last_addition_stats = addition_stats;
            last_stats_log_at = Instant::now();
        }
        // steamui 常驻, 一般不会晚加载; 万一没挂上仍按周期重试一次.
        if !library_attached_logged
            && library_rearm_ticks.is_multiple_of(16)
            && state.tools().is_enabled(ToolId::LibraryUx)
        {
            let report =
                stt_steamui::try_install_library_detours(&state.tools(), &patterns, library_ux());
            if stt_steamui::library_detour_attached() {
                library_attached_logged = true;
                append_host_log(steam_root, &report.summary_line());
            }
        }
        if !package_attached_logged
            && package_rearm_ticks.is_multiple_of(8)
            && state.tools().is_enabled(ToolId::CatalogAdd)
        {
            let report = stt_steamclient::try_install_package_hooks(&state.tools(), &patterns);
            if stt_steamclient::is_attached() {
                package_attached_logged = true;
                append_host_log(steam_root, &report.summary_line());
                if let Some(d) = report.attach_detail() {
                    append_host_log(steam_root, &format!("package=rearm detail {d}"));
                }
                append_host_log(
                    steam_root,
                    "package=hooks attached on rearm (steamclient64 became available)",
                );
            } else {
                let detail = report.attach_detail().unwrap_or("not attached");
                if package_wait_log.should_log("waiting", detail, Instant::now()) {
                    append_host_log(
                        steam_root,
                        &format!("package=rearm still waiting ({detail})"),
                    );
                }
            }
        }
        // IPC hook 同样等 steamclient64 晚加载; record/forge 模式下周期重试.
        ipc_rearm_ticks = ipc_rearm_ticks.wrapping_add(1);
        if !ipc_attached_logged
            && ipc_rearm_ticks.is_multiple_of(8)
            && state.host().ticket.ipc_forge_mode != "off"
        {
            let report = try_install_ipc(steam_root, &patterns);
            if !onlinefix_ready_logged
                && matches!(
                    stt_steamclient::ipc_hooks::IpcForgeMode::parse(
                        &state.host().ticket.ipc_forge_mode
                    ),
                    stt_steamclient::ipc_hooks::IpcForgeMode::Forge
                )
            {
                let fix_report = stt_steamclient::try_install_onlinefix_hooks(&patterns);
                if fix_report.is_complete() {
                    onlinefix_ready_logged = true;
                    append_host_log(steam_root, "onlinefix=ready on rearm");
                }
                if !presence_ready_logged
                    && stt_steamclient::try_install_presence_net_hook(&patterns).is_ok()
                {
                    presence_ready_logged = true;
                    append_host_log(steam_root, "presence_net=ready on rearm");
                }
                if !net_ready_logged && stt_steamclient::try_install_net_hooks(&patterns).is_ok() {
                    net_ready_logged = true;
                    append_host_log(steam_root, "net_consumers=ready on rearm");
                }
            }
            if stt_steamclient::ipc_hooks::is_ipc_hook_attached() {
                ipc_attached_logged = true;
                append_host_log(
                    steam_root,
                    "ipc=hook attached on rearm (steamclient64 became available)",
                );
            } else {
                let status = format!("{:?}", report.status);
                let detail = report.detail.as_deref().unwrap_or("none");
                if ipc_wait_log.should_log(&status, detail, Instant::now()) {
                    append_host_log(
                        steam_root,
                        &format!("ipc=rearm waiting status={status} detail={detail}"),
                    );
                }
            }
        }
        // package0 周期 sync, 补注入并自愈 wipe.
        if package_rearm_ticks.is_multiple_of(8) && stt_steamclient::is_attached() {
            if let Some(queue) = license_queue() {
                let was_ready = queue.is_fake_license_ready();
                let plan = stt_steamclient::notify_license_changed(&queue);
                if !was_ready && queue.is_fake_license_ready() {
                    append_host_log(
                        steam_root,
                        &format!("package=startup_sync {}", plan.summary_line()),
                    );
                } else if plan.should_mark_license_changed && !plan.insert_ids.is_empty() {
                    // Steam 清了 package0 时把仍入库的 id 补回.
                    append_host_log(
                        steam_root,
                        &format!("package=heal_sync {}", plan.summary_line()),
                    );
                }
                // 启动时全部受管 app 推一次库 UI; 早于 fake license ready 的配置也能补上.
                if !library_seeded && queue.is_fake_license_ready() {
                    library_seeded = true;
                    let owned = library_ux().owned_snapshot();
                    let queued = library_ux().queue_additions(owned.iter().copied());
                    append_host_log(
                        steam_root,
                        &format!("library_seed queued={queued} owned={}", owned.len()),
                    );
                }
            }
        }

        #[cfg(feature = "download-manifest")]
        if manifest_attached_logged && !stt_steamclient::is_manifest_hook_attached() {
            manifest_attached_logged = false;
            append_host_log(steam_root, "download_manifest=hook lost, scheduling rearm");
        }

        #[cfg(feature = "download-key")]
        if key_attached_logged && !stt_steamclient::is_depot_key_hook_attached() {
            key_attached_logged = false;
            append_host_log(steam_root, "download_key=hook lost, scheduling rearm");
        }

        #[cfg(feature = "download-token")]
        if token_attached_logged && !stt_steamclient::is_access_token_hook_attached() {
            token_attached_logged = false;
            append_host_log(steam_root, "download_token=hook lost, scheduling rearm");
        }

        #[cfg(feature = "download-request-code")]
        if request_code_attached_logged && !stt_steamclient::is_manifest_code_hook_attached() {
            request_code_attached_logged = false;
            append_host_log(
                steam_root,
                "download_request_code=hook lost, scheduling rearm",
            );
        }

        #[cfg(any(
            feature = "download-manifest",
            feature = "download-key",
            feature = "download-token",
            feature = "download-request-code"
        ))]
        if package_rearm_ticks.is_multiple_of(8)
            && state.tools().is_enabled(ToolId::DownloadKit)
            && download_hook_rearm_pending()
        {
            sync_download_runtime(state);
        }

        #[cfg(feature = "download-manifest")]
        if !manifest_attached_logged
            && package_rearm_ticks.is_multiple_of(8)
            && state.tools().is_enabled(ToolId::DownloadKit)
        {
            let mut report = build_download_report(state, &patterns);
            stt_steamclient::try_install_manifest_hook(&mut report, &patterns);
            let manifest = report.capabilities.iter().find(|item| {
                item.capability == stt_steamclient::DownloadCapability::ManifestOverride
            });
            if stt_steamclient::is_manifest_hook_attached() {
                manifest_attached_logged = true;
                append_host_log(steam_root, "download_manifest=hook attached on rearm");
            } else {
                let status = manifest
                    .map(|item| format!("{:?}", item.status))
                    .unwrap_or_else(|| "MissingReport".to_owned());
                let detail = manifest
                    .and_then(|item| item.detail.as_deref())
                    .unwrap_or("not attached");
                if manifest_wait_log.should_log(&status, detail, Instant::now()) {
                    append_host_log(
                        steam_root,
                        &format!("download_manifest=rearm waiting status={status} detail={detail}"),
                    );
                }
            }
        }

        #[cfg(feature = "download-key")]
        if !key_attached_logged
            && package_rearm_ticks.is_multiple_of(8)
            && state.tools().is_enabled(ToolId::DownloadKit)
        {
            let mut report = build_download_report(state, &patterns);
            stt_steamclient::try_install_depot_key_hook(&mut report, &patterns);
            let key = report
                .capabilities
                .iter()
                .find(|item| item.capability == stt_steamclient::DownloadCapability::DepotKey);
            if stt_steamclient::is_depot_key_hook_attached() {
                key_attached_logged = true;
                append_host_log(steam_root, "download_key=hook attached on rearm");
            } else {
                let status = key
                    .map(|item| format!("{:?}", item.status))
                    .unwrap_or_else(|| "MissingReport".to_owned());
                let detail = key
                    .and_then(|item| item.detail.as_deref())
                    .unwrap_or("not attached");
                if key_wait_log.should_log(&status, detail, Instant::now()) {
                    append_host_log(
                        steam_root,
                        &format!("download_key=rearm waiting status={status} detail={detail}"),
                    );
                }
            }
        }

        #[cfg(feature = "download-token")]
        if !token_attached_logged
            && package_rearm_ticks.is_multiple_of(8)
            && state.tools().is_enabled(ToolId::DownloadKit)
        {
            let mut report = build_download_report(state, &patterns);
            stt_steamclient::try_install_access_token_hook(&mut report, &patterns);
            let token = report
                .capabilities
                .iter()
                .find(|item| item.capability == stt_steamclient::DownloadCapability::AccessToken);
            if stt_steamclient::is_access_token_hook_attached() {
                token_attached_logged = true;
                append_host_log(steam_root, "download_token=hook attached on rearm");
            } else {
                let status = token
                    .map(|item| format!("{:?}", item.status))
                    .unwrap_or_else(|| "MissingReport".to_owned());
                let detail = token
                    .and_then(|item| item.detail.as_deref())
                    .unwrap_or("not attached");
                if token_wait_log.should_log(&status, detail, Instant::now()) {
                    append_host_log(
                        steam_root,
                        &format!("download_token=rearm waiting status={status} detail={detail}"),
                    );
                }
            }
        }

        #[cfg(feature = "download-request-code")]
        if !request_code_attached_logged
            && package_rearm_ticks.is_multiple_of(8)
            && state.tools().is_enabled(ToolId::DownloadKit)
        {
            let mut report = build_download_report(state, &patterns);
            stt_steamclient::try_install_manifest_code_hooks(&mut report, &patterns);
            let request_code = report
                .capabilities
                .iter()
                .find(|item| item.capability == stt_steamclient::DownloadCapability::RequestCode);
            if stt_steamclient::is_manifest_code_hook_attached() {
                request_code_attached_logged = true;
                append_host_log(steam_root, "download_request_code=hooks attached on rearm");
            } else {
                let status = request_code
                    .map(|item| format!("{:?}", item.status))
                    .unwrap_or_else(|| "MissingReport".to_owned());
                let detail = request_code
                    .and_then(|item| item.detail.as_deref())
                    .unwrap_or("not attached");
                if request_code_wait_log.should_log(&status, detail, Instant::now()) {
                    append_host_log(
                        steam_root,
                        &format!(
                            "download_request_code=rearm waiting status={status} detail={detail}"
                        ),
                    );
                }
            }
        }

        #[cfg(feature = "download-manifest")]
        {
            let stats = stt_steamclient::manifest_hook_stats();
            if stats_due && stats != last_manifest_stats {
                append_host_log(
                    steam_root,
                    &format!(
                        "download_manifest_stats calls={} patched={}",
                        stats.0, stats.1
                    ),
                );
                last_manifest_stats = stats;
                last_stats_log_at = Instant::now();
            }
        }

        #[cfg(feature = "download-key")]
        {
            let stats = stt_steamclient::depot_key_hook_stats();
            if stats_due && stats != last_key_stats {
                append_host_log(
                    steam_root,
                    &format!(
                        "download_key_stats calls={} served={} path_hit_miss={} snapshot={} appticket_forged={} appticket_no_donor={} appticket_sid={}",
                        stats.0, stats.1, stats.2, stats.3, stats.4, stats.5, stats.6
                    ),
                );
                last_key_stats = stats;
                last_stats_log_at = Instant::now();
            }
        }

        #[cfg(feature = "download-token")]
        {
            let stats = stt_steamclient::access_token_hook_stats();
            if stats_due && stats != last_token_stats {
                append_host_log(
                    steam_root,
                    &format!(
                        "download_token_stats calls={} frames={} apps={}",
                        stats.0, stats.1, stats.2
                    ),
                );
                last_token_stats = stats;
                last_stats_log_at = Instant::now();
            }
        }

        #[cfg(feature = "download-request-code")]
        {
            let stats = stt_steamclient::manifest_code_hook_stats();
            if stats_due && stats != last_request_code_stats {
                append_host_log(
                    steam_root,
                    &format!(
                        "download_request_code_stats calls={} submitted={} dropped={} completed={} patched={}",
                        stats.0, stats.1, stats.2, stats.3, stats.4
                    ),
                );
                last_request_code_stats = stats;
                last_stats_log_at = Instant::now();
            }
        }

        let mut host_changed = false;
        if let Some(w) = toml_watch.as_mut() {
            if !w.poll().is_empty() {
                host_changed = true;
            }
        } else if HostConfig::resolve_path(steam_root).is_some() {
            toml_watch = stt_config::host_toml_watcher(steam_root, WATCH_DEBOUNCE);
            host_changed = toml_watch.is_some();
        }

        if host_changed {
            let was_store_accel = state.tools().is_enabled(ToolId::StoreAccel);
            let previous_store_accel = state.host().store_accel;
            match state.load_host_from_steam_root(steam_root) {
                Ok(()) => {
                    reconcile_store_accel(
                        steam_root,
                        was_store_accel,
                        Some(&previous_store_accel),
                        state,
                    );
                    let log_level = state.host().log.level;
                    if !set_host_log_level(&log_level) {
                        append_host_log_at(
                            steam_root,
                            HostLogLevel::Error,
                            &format!(
                                "reload=invalid_log_level value={log_level} keeping_previous_level"
                            ),
                        );
                    }
                    append_host_log(
                        steam_root,
                        &format!(
                            "reload=host_toml {} {}",
                            tools_enabled_line(state).trim(),
                            catalog_mode_line(state)
                        ),
                    );
                    lua_watch = stt_config::lua_files_watcher(steam_root, WATCH_DEBOUNCE);
                    let report = state.reload_lua_dirs(steam_root);
                    append_host_log(
                        steam_root,
                        &format!(
                            "reload=lua_after_toml ok={} err={} owned={} epoch={}",
                            report.files_ok,
                            report.files_err,
                            state.owned_count(),
                            state.rules_epoch()
                        ),
                    );
                    on_rules_reloaded(steam_root, state, &patterns);
                }
                Err(e) => append_host_log(steam_root, &format!("reload=host_toml error={e}")),
            }
        }

        rescan_ticks = rescan_ticks.wrapping_add(1);
        if rescan_ticks.is_multiple_of(20) {
            let files = stt_config::list_lua_files(&stt_config::default_lua_dir(steam_root));
            let current = lua_watch.path_list();
            if files != current {
                lua_watch.set_paths(files);
                let report = state.reload_lua_dirs(steam_root);
                append_host_log(
                    steam_root,
                    &format!(
                        "reload=lua_rescan ok={} err={} owned={} epoch={}",
                        report.files_ok,
                        report.files_err,
                        state.owned_count(),
                        state.rules_epoch()
                    ),
                );
                on_rules_reloaded(steam_root, state, &patterns);
            }
        }

        if !lua_watch.poll().is_empty() {
            let report = state.reload_lua_dirs(steam_root);
            append_host_log(
                steam_root,
                &format!(
                    "reload=lua ok={} err={} owned={} epoch={}",
                    report.files_ok,
                    report.files_err,
                    state.owned_count(),
                    state.rules_epoch()
                ),
            );
            on_rules_reloaded(steam_root, state, &patterns);
            lua_watch = stt_config::lua_files_watcher(steam_root, WATCH_DEBOUNCE);
        }
    }
}

#[cfg(windows)]
mod windows_entry {
    use std::ffi::c_void;

    use super::run_init;

    const DLL_PROCESS_ATTACH: u32 = 1;
    const DLL_PROCESS_DETACH: u32 = 0;

    unsafe extern "system" fn init_thread_proc(param: *mut c_void) -> u32 {
        if let Some(root) = stt_platform::steam_root_from_raw(param) {
            if let Err(e) = run_init(&root) {
                let fallback = root.join("SteamTools-host-error.txt");
                let _ = std::fs::write(fallback, format!("run_init failed: {e}"));
            }
        }
        0
    }

    #[no_mangle]
    pub extern "system" fn DllMain(hinst: *mut c_void, reason: u32, _reserved: *mut c_void) -> i32 {
        match reason {
            DLL_PROCESS_ATTACH => {
                unsafe {
                    stt_platform::disable_thread_library_calls_raw(hinst);
                    let _ = stt_platform::spawn_thread_raw(init_thread_proc, hinst);
                }
                1
            }
            DLL_PROCESS_DETACH => 1,
            _ => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use stt_steamui::PanelBridge;

    #[test]
    fn helper_exit_during_start_is_retryable() {
        assert!(connect_error_is_transient("联机辅助进程已退出"));
        assert!(!connect_error_is_transient("缺少联机辅助程序"));
    }

    #[cfg(all(
        feature = "download-manifest",
        feature = "download-key",
        feature = "download-token",
        feature = "download-request-code"
    ))]
    struct StoreCatalogRun {
        root: tempfile::TempDir,
        state: ConfigState,
        note: String,
        feedback: Vec<String>,
        // 断言仍要读取进程共享的队列和配置集合.
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    #[cfg(all(
        feature = "download-manifest",
        feature = "download-key",
        feature = "download-token",
        feature = "download-request-code"
    ))]
    fn run_store_catalog_job(mut host: HostConfig, body: Vec<u8>) -> StoreCatalogRun {
        use stt_test_support::{HttpServer, Reply};

        static LOCK: Mutex<()> = Mutex::new(());
        let guard = LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reply = Reply::new("200 OK", body).header("Content-Type", "application/json");
        let server = HttpServer::start([("/catalog/42".into(), reply)]);
        let root = tempfile::tempdir().unwrap();
        stt_platform::ensure_data_dir(root.path()).unwrap();
        let state = ConfigState::new();
        host.catalog.mode = CatalogMode::CustomHttp;
        host.catalog.url_template = format!("{}/catalog/{{app_id}}", server.base_url);
        // 禁用 DLC 扩展, 避免回退到外网.
        host.catalog.auto_dlc = false;
        state.apply_host(host);

        let queue = LICENSE_QUEUE.get_or_init(|| Arc::new(LicenseQueue::new()));
        let configured = CONFIGURED_APPS.get_or_init(|| Arc::new(RwLock::new(HashSet::new())));
        queue.clear_for_test();
        configured
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        stt_steamclient::register_runtime(Arc::clone(queue), Arc::clone(configured));
        stt_steamclient::set_ui_action_handler(apply_ui_license_action);

        let note = Arc::new(Mutex::new(String::new()));
        let infobars = Arc::new(Mutex::new(VecDeque::new()));
        let (jobs, replies) = spawn_catalog_worker(root.path(), &state, &note, &infobars);
        queue_catalog_job(
            &jobs,
            CatalogJob {
                app_id: 42,
                source: CatalogJobSource::StoreCdp,
                dlc_mode: CatalogDlcMode::GameOnly,
                dlc_only: false,
            },
        )
        .unwrap();
        // 关闭任务入口并收完反馈, 避免断言和后台写入并发.
        drop(jobs);
        let mut feedback = Vec::new();
        loop {
            match replies.recv_timeout(Duration::from_secs(3)) {
                Ok(message) => feedback.push(message),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => panic!("catalog worker timed out"),
            }
        }
        let note = note.lock().unwrap().clone();
        StoreCatalogRun {
            root,
            state,
            note,
            feedback,
            _guard: guard,
        }
    }

    #[test]
    fn wait_log_logs_transitions_immediately_and_throttles_same_state() {
        let start = Instant::now();
        let mut log = WaitLog::new(start);
        assert!(log.should_log("A", "1", start));
        assert!(!log.should_log("A", "1", start + Duration::from_secs(10)));
        // 状态或原因变化立即写.
        assert!(log.should_log("B", "1", start + Duration::from_secs(11)));
        assert!(log.should_log("B", "2", start + Duration::from_secs(12)));
        assert!(!log.should_log("B", "2", start + Duration::from_secs(30)));
        // 同状态到 60s 心跳再写一条.
        assert!(log.should_log("B", "2", start + Duration::from_secs(72)));
        assert!(!log.should_log("B", "2", start + Duration::from_secs(100)));
    }

    fn fake_ticket_hex(account: u32, fill: u8) -> String {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&u64::from(account).to_le_bytes());
        bytes.extend_from_slice(&[fill; 34]);
        bytes.extend_from_slice(&[0xBB; 128]);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn donor_pool_filters_by_active_account() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (acc, entries) in [
            (
                999u32,
                vec![
                    ("1001", fake_ticket_hex(999, 0x11)),
                    ("228980", fake_ticket_hex(999, 0x11)),
                ],
            ),
            (
                555u32,
                vec![
                    ("2002", fake_ticket_hex(555, 0x22)),
                    ("228980", fake_ticket_hex(555, 0x22)),
                ],
            ),
        ] {
            let dir = root.join("userdata").join(acc.to_string()).join("config");
            std::fs::create_dir_all(&dir).unwrap();
            let mut vdf = String::from("\"UserLocalConfigStore\"\n{\n\t\"apptickets\"\n\t{\n");
            for (app, hex) in entries {
                vdf.push_str(&format!("\t\t\"{app}\"\t\t\"{hex}\"\n"));
            }
            vdf.push_str("\t}\n}\n");
            std::fs::write(dir.join("localconfig.vdf"), vdf).unwrap();
        }

        let ids: std::collections::HashMap<_, _> =
            build_donor_pool(root, Some(555)).into_iter().collect();
        assert!(ids.contains_key(&2002));
        assert!(!ids.contains_key(&1001));
        let t = ids.get(&228980).expect("当前账号的 228980 donor 应保留");
        let lo = u32::from_le_bytes([t[8], t[9], t[10], t[11]]);
        assert_eq!(lo, 555, "重复 appid 必须留当前账号的票");
    }

    fn test_panel(root: &Path) -> (HostPanel, Receiver<CatalogJob>, Receiver<DlcAuditRequest>) {
        let (catalog_jobs, jobs_rx) = mpsc::sync_channel(8);
        let (dlc_audit_tx, audit_rx) = mpsc::channel();
        let panel = HostPanel {
            steam_root: root.to_path_buf(),
            state: ConfigState::new(),
            channel: "pipe".into(),
            note: Arc::new(Mutex::new(String::new())),
            recon_done: true,
            details: stt_config::ToolDetails::default(),
            catalog_jobs,
            managed: Vec::new(),
            dlc_only: Vec::new(),
            managed_names: Arc::default(),
            managed_original_names: Arc::default(),
            managed_capsules: Arc::default(),
            managed_revision: None,
            dlc_audits: Arc::new(Mutex::new(DlcAuditState::default())),
            dlc_audit_tx,
            pending_package: None,
            notice: Arc::new(Mutex::new(None)),
            infobars: Arc::new(Mutex::new(VecDeque::new())),
            export_paths: Arc::new(Mutex::new(HashMap::new())),
        };
        (panel, jobs_rx, audit_rx)
    }

    #[test]
    fn managed_cache_refreshes_on_rename_even_when_epoch_is_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let dir = ConfigState::default_lua_dir(root.path());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("101.lua"), "addappid(101)\n").unwrap();
        let (mut panel, _, _) = test_panel(root.path());
        panel.state.reload_lua_dirs(root.path());
        let epoch = panel.state.rules_epoch();
        assert_eq!(panel.managed_cached(), [101]);
        let names = panel.managed_names.clone();
        panel.managed_cached();
        assert!(Arc::ptr_eq(&panel.managed_names, &names));

        fs::rename(dir.join("101.lua"), dir.join("custom.lua")).unwrap();
        panel.state.reload_lua_dirs(root.path());
        assert_eq!(panel.state.rules_epoch(), epoch);
        assert!(panel.managed_cached().is_empty());

        fs::rename(dir.join("custom.lua"), dir.join("202.lua")).unwrap();
        fs::write(dir.join("202.lua"), "addappid(202)\n").unwrap();
        panel.state.reload_lua_dirs(root.path());
        assert_eq!(panel.state.rules_epoch(), epoch);
        assert_eq!(panel.managed_cached(), [202]);
    }

    #[test]
    fn package_chunk_base64_decodes_and_rejects_bad_padding() {
        assert_eq!(decode_package_chunk("QUJD").unwrap(), b"ABC");
        assert_eq!(decode_package_chunk("QQ==").unwrap(), b"A");
        assert_eq!(decode_package_chunk("QUI=").unwrap(), b"AB");
        assert!(decode_package_chunk("").is_none());
        assert!(decode_package_chunk("QUJ").is_none());
        assert!(decode_package_chunk("Q=JD").is_none());
        assert!(decode_package_chunk("QUJD====").is_none());
    }

    #[test]
    fn package_chunks_reassemble_and_reject_invalid_zip() {
        let root =
            std::env::temp_dir().join(format!("steamtools-host-package-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (mut panel, _jobs_rx, _audit_rx) = test_panel(&root);
        let mut host = panel.state.host();
        host.tools
            .enabled
            .insert(stt_config::ToolId::LuaDrop.as_str().to_owned(), true);
        panel.state.apply_host(host);

        let first = ConfigIntent::import_package_chunk("u1", "pack.zip", 0, 2, 9, "bm90").unwrap();
        let partial = panel.apply_import_intent(&first).unwrap();
        assert!(partial.contains("1/2"), "{partial}");
        assert!(panel.pending_package.is_some());
        let duplicate = panel.apply_import_intent(&first).unwrap();
        assert!(duplicate.contains("重复"), "{duplicate}");

        let second =
            ConfigIntent::import_package_chunk("u1", "pack.zip", 1, 2, 9, "IGEgemlw").unwrap();
        let err = panel.apply_import_intent(&second).unwrap_err();
        assert!(err.to_string().contains("不是有效 zip"), "{err}");
        assert!(panel.pending_package.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn export_folder_path_validates_record_and_file() {
        let root =
            std::env::temp_dir().join(format!("steamtools-host-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (panel, _jobs_rx, _audit_rx) = test_panel(&root);

        assert!(panel.export_folder_path(730).is_err());
        let exports = root.join("steamtools").join("exports");
        fs::create_dir_all(&exports).unwrap();
        let file = exports.join("730_test.zip");
        fs::write(&file, b"zip").unwrap();
        panel.export_paths.lock().unwrap().insert(730, file.clone());
        assert_eq!(panel.export_folder_path(730).unwrap(), file);

        let outside = root.join("outside.zip");
        fs::write(&outside, b"x").unwrap();
        panel.export_paths.lock().unwrap().insert(731, outside);
        assert!(panel.export_folder_path(731).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn complete_dlc_queues_full_mode_job() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (panel, jobs_rx, _audit_rx) = test_panel(&root);
        // 整包受管: 主游戏在规则里.
        panel.state.with_rules_mut(|rules| rules.add_app(730));

        let intent = ConfigIntent::complete_dlc(730).unwrap();
        let done = panel.apply_app_intent(&intent, 730).unwrap();

        assert!(done.contains("补全"), "{done}");
        let job = jobs_rx.try_recv().unwrap();
        assert_eq!(job.app_id, 730);
        assert_eq!(job.source.as_str(), "complete_dlc");
        // 补全不看全局 auto_dlc 开关, 强制全量 DLC.
        assert_eq!(job.dlc_mode, CatalogDlcMode::Full);
        assert!(!job.dlc_only);
        assert!(shared_note(&panel.note).contains("正在补全"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn complete_dlc_for_unmanaged_app_queues_dlc_only() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (mut panel, jobs_rx, _audit_rx) = test_panel(&root);

        let intent = ConfigIntent::complete_dlc(730).unwrap();
        let done = panel.apply_app_intent(&intent, 730).unwrap();

        assert!(done.contains("解锁"), "{done}");
        let job = jobs_rx.try_recv().unwrap();
        assert_eq!(job.source.as_str(), "complete_dlc");
        assert_eq!(job.dlc_mode, CatalogDlcMode::Full);
        assert!(job.dlc_only, "主游戏不在规则里, 只能只写 DLC");
        assert!(shared_note(&panel.note).contains("正在解锁"));
        // 点击后立刻有信息条反馈.
        let bars = panel.take_infobars();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].id, "stt-job-730");
        assert_eq!(bars[0].tone, UiTone::Progress);
        assert_eq!(bars[0].title, "正在解锁 DLC");
        assert_eq!(bars[0].duration, Some(0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refresh_dlc_only_managed_keeps_existing_selection() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (panel, jobs_rx, _audit_rx) = test_panel(&root);
        let lua_dir = stt_config::default_lua_dir(&root);
        fs::create_dir_all(&lua_dir).unwrap();
        fs::write(
            lua_dir.join("730.lua"),
            format!(
                "{}\naddappid(500, 0)\naddappid(501, 0)\n",
                stt_config::DLC_ONLY_LUA_HEADER
            ),
        )
        .unwrap();
        panel.state.reload_lua_dirs(&root);

        let intent = ConfigIntent::refresh_app(730).unwrap();
        panel.apply_app_intent(&intent, 730).unwrap();

        let job = jobs_rx.try_recv().unwrap();
        assert!(job.dlc_only, "{job:?}");
        assert_eq!(job.dlc_mode, CatalogDlcMode::Selected(vec![500, 501]));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn result_infobars_use_unlock_copy_and_tones() {
        let ok = store_result_infobar(730, true, CatalogJobResult::Success, true, " + 3 DLC", "");
        assert_eq!(ok.id, "stt-job-730");
        assert_eq!(ok.tone, UiTone::Success);
        assert_eq!(ok.title, "已解锁 DLC");
        assert_eq!(ok.message.as_deref(), Some("AppID 730 + 3 DLC"));
        assert_eq!(ok.duration, Some(4000));

        let partial = store_result_infobar(730, true, CatalogJobResult::Partial, true, "", "");
        assert_eq!(partial.tone, UiTone::Warning);
        assert_eq!(partial.title, "已解锁·未同步");

        let failed = store_result_infobar(730, true, CatalogJobResult::Failure, true, "", "boom");
        assert_eq!(failed.tone, UiTone::Danger);
        assert_eq!(failed.title, "解锁失败");
        assert_eq!(failed.duration, Some(0));
        assert!(failed.message.as_deref().unwrap().contains("boom"));

        let missing = store_result_infobar(730, false, CatalogJobResult::Success, false, "", "");
        assert_eq!(missing.tone, UiTone::Warning);
        assert_eq!(missing.title, "已添加·缺下载数据");

        let refreshed = library_result_infobar(
            CatalogJobSource::ConfigRefresh,
            730,
            false,
            CatalogJobResult::Success,
            "",
            "",
        );
        assert_eq!(refreshed.title, "已刷新清单");
        assert_eq!(refreshed.tone, UiTone::Success);

        let completed = library_result_infobar(
            CatalogJobSource::CompleteDlc,
            730,
            false,
            CatalogJobResult::Success,
            "",
            "",
        );
        assert_eq!(completed.title, "已补全 DLC");
    }

    #[test]
    fn dlc_audit_requests_are_deduplicated_until_result_lands() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let (panel, _jobs_rx, audit_rx) = test_panel(&root);

        panel.request_dlc_audits(&[730, 731]);
        panel.request_dlc_audits(&[730, 731]);

        let mut got = Vec::new();
        while let Ok(request) = audit_rx.try_recv() {
            got.push(request.app_id);
        }
        got.sort_unstable();
        assert_eq!(got, vec![730, 731]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_dlc_view_shows_only_fresh_results_and_reaudits_stale() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let (panel, _jobs_rx, audit_rx) = test_panel(&root);
        let epoch = panel.state.rules_epoch();
        {
            let mut g = panel.dlc_audits.lock().unwrap();
            // 先同步一次当前 epoch: 首次观察不递增代数, 下面条目与面板同代.
            let fingerprint = panel.state.with_rules(rules_fingerprint);
            let generation = g.sync_generation(epoch, fingerprint);
            let fresh = |missing, failed, epoch| DlcAuditEntry {
                missing,
                failed,
                epoch,
                generation,
                checked_at: Instant::now(),
            };
            g.entries.insert(730, fresh(3, false, epoch));
            g.entries.insert(731, fresh(0, false, epoch));
            g.entries.insert(732, fresh(5, false, epoch + 1));
            g.entries.insert(733, fresh(9, true, epoch));
        }

        let view = panel.missing_dlc_view(&[730, 731, 732, 733]);
        assert_eq!(view.len(), 1);
        assert_eq!(view.get(&730), Some(&3));

        // 只有过期 (epoch 对不上) 的 732 会重审; 新鲜失败条目在冷却期内不重审.
        panel.request_dlc_audits(&[730, 731, 732, 733]);
        let mut got = Vec::new();
        while let Ok(request) = audit_rx.try_recv() {
            got.push(request.app_id);
        }
        assert_eq!(got, vec![732]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_audit_is_retried_after_cooldown() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let (panel, _jobs_rx, audit_rx) = test_panel(&root);
        let epoch = panel.state.rules_epoch();
        let now = Instant::now();
        // 合成时间差测冷却, 不构造真实旧时刻.
        let cooled = DlcAuditEntry {
            missing: 0,
            failed: true,
            epoch,
            generation: 0,
            checked_at: now,
        };
        assert!(audit_retry_due(
            &cooled,
            now + DLC_AUDIT_RETRY + Duration::from_secs(1)
        ));
        assert!(!audit_retry_due(&cooled, now));
        // 成功条目永不因冷却到期而重审.
        let fresh = DlcAuditEntry {
            failed: false,
            ..cooled
        };
        assert!(!audit_retry_due(&fresh, now + DLC_AUDIT_RETRY * 2));

        // 面板路径: 新鲜失败条目在冷却期内不重审 (checked_at=now, 无下溢风险).
        {
            let mut g = panel.dlc_audits.lock().unwrap();
            let fingerprint = panel.state.with_rules(rules_fingerprint);
            let generation = g.sync_generation(epoch, fingerprint);
            g.entries.insert(
                730,
                DlcAuditEntry {
                    missing: 0,
                    failed: true,
                    epoch,
                    generation,
                    checked_at: now,
                },
            );
        }
        panel.request_dlc_audits(&[730]);
        assert!(audit_rx.try_recv().is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dlc_audit_result_treats_none_and_truncated_as_failed() {
        let mut rules = AppRules::new();
        rules.add_app(730);
        rules.add_app(731);
        let candidates = |list_source: &str, truncated: bool| DlcCandidates {
            ids: vec![731, 732, 733],
            list_source: list_source.to_owned(),
            truncated,
        };

        // 断网时 provider/store 都失败: 空/不可信列表不能算 missing=0 成功.
        assert_eq!(
            dlc_audit_result(&rules, &candidates("none", false), 730),
            (0, true)
        );
        // 截断列表只含子集, 按它计数会低估缺失, 同样记失败不计数.
        assert_eq!(
            dlc_audit_result(&rules, &candidates("metadata", true), 730),
            (0, true)
        );
        assert_eq!(
            dlc_audit_result(&rules, &candidates("store", true), 730),
            (0, true)
        );
        // 可信列表照常计数: 731 已 owned, 只剩 732/733 缺失.
        assert_eq!(
            dlc_audit_result(&rules, &candidates("metadata", false), 730),
            (2, false)
        );
        assert_eq!(
            dlc_audit_result(&rules, &candidates("store", false), 730),
            (2, false)
        );
    }

    #[test]
    fn epoch_rollback_reaudits_entries_with_colliding_epoch() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let (panel, _jobs_rx, audit_rx) = test_panel(&root);
        // 先把 rules 推到 epoch=2 并写入该代的成功条目.
        panel.state.with_rules_mut(|rules| {
            rules.add_app(730);
            rules.add_app(731);
        });
        let epoch = panel.state.rules_epoch();
        assert_eq!(epoch, 2);
        {
            let mut g = panel.dlc_audits.lock().unwrap();
            let fingerprint = panel.state.with_rules(rules_fingerprint);
            let generation = g.sync_generation(epoch, fingerprint);
            g.entries.insert(
                730,
                DlcAuditEntry {
                    missing: 4,
                    failed: false,
                    epoch,
                    generation,
                    checked_at: Instant::now(),
                },
            );
        }
        assert_eq!(panel.missing_dlc_view(&[730]).get(&730), Some(&4));

        // epoch 回退撞旧数值时靠内容指纹递增代数, 旧条目作废.
        let mut fresh_rules = AppRules::new();
        fresh_rules.add_app(730);
        fresh_rules.add_app(732);
        panel.state.replace_rules(fresh_rules);
        assert_eq!(panel.state.rules_epoch(), epoch);
        assert!(panel.missing_dlc_view(&[730]).is_empty());

        panel.request_dlc_audits(&[730]);
        assert_eq!(audit_rx.try_recv().unwrap().app_id, 730);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dlc_audit_send_failure_rolls_back_pending() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let (mut panel, _jobs_rx, audit_rx) = test_panel(&root);
        // 模拟 worker 已死, 在途登记必须回滚.
        drop(audit_rx);
        panel.request_dlc_audits(&[730]);
        {
            let g = panel.dlc_audits.lock().unwrap();
            assert!(
                g.pending.is_empty(),
                "发送失败后 pending 应回滚: {:?}",
                g.pending
            );
        }
        // 换上活通道后同一 app 应能重新排队 (回滚后可重试).
        let (tx, rx) = mpsc::channel();
        panel.dlc_audit_tx = tx;
        panel.request_dlc_audits(&[730]);
        assert_eq!(rx.try_recv().unwrap().app_id, 730);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_failed_entry_respects_cooldown() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let (panel, _jobs_rx, audit_rx) = test_panel(&root);
        let epoch = panel.state.rules_epoch();
        let now = Instant::now();
        {
            let mut g = panel.dlc_audits.lock().unwrap();
            let fingerprint = panel.state.with_rules(rules_fingerprint);
            let generation = g.sync_generation(epoch, fingerprint);
            // 冷却期内不重审, 不能因过期就绕过冷却.
            g.entries.insert(
                730,
                DlcAuditEntry {
                    missing: 0,
                    failed: true,
                    epoch: epoch + 9,
                    generation: generation + 9,
                    checked_at: now,
                },
            );
            // 成功条目过期仍立即重审 (对照组): 冷却只管失败条目.
            g.entries.insert(
                731,
                DlcAuditEntry {
                    missing: 3,
                    failed: false,
                    epoch: epoch + 9,
                    generation: generation + 9,
                    checked_at: now,
                },
            );
        }
        panel.request_dlc_audits_at(&[730, 731], now);
        let mut got = Vec::new();
        while let Ok(request) = audit_rx.try_recv() {
            got.push(request.app_id);
        }
        assert_eq!(got, vec![731], "冷却期内只有过期成功条目重审");

        // 冷却到期后失败条目照常重审.
        panel.request_dlc_audits_at(&[730], now + DLC_AUDIT_RETRY + Duration::from_secs(1));
        assert_eq!(audit_rx.try_recv().unwrap().app_id, 730);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn complete_dlc_intent_clears_audit_entry_and_pending() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (panel, jobs_rx, audit_rx) = test_panel(&root);
        let epoch = panel.state.rules_epoch();
        {
            let mut g = panel.dlc_audits.lock().unwrap();
            let fingerprint = panel.state.with_rules(rules_fingerprint);
            let generation = g.sync_generation(epoch, fingerprint);
            g.entries.insert(
                730,
                DlcAuditEntry {
                    missing: 4,
                    failed: false,
                    epoch,
                    generation,
                    checked_at: Instant::now(),
                },
            );
            // 在途登记也一并清: 补全途中旧审计的迟到结果不许回写.
            assert!(g.insert_pending(730).is_some());
        }
        assert_eq!(panel.missing_dlc_view(&[730]).get(&730), Some(&4));

        let intent = ConfigIntent::complete_dlc(730).unwrap();
        panel.apply_app_intent(&intent, 730).unwrap();
        assert_eq!(jobs_rx.try_recv().unwrap().source.as_str(), "complete_dlc");

        {
            let g = panel.dlc_audits.lock().unwrap();
            assert!(!g.entries.contains_key(&730), "补全意图后旧条目应清掉");
            assert!(!g.pending.contains_key(&730), "补全意图后在途登记应清掉");
        }
        assert!(panel.missing_dlc_view(&[730]).is_empty());
        // 下一轮快照重新排队审计, 不再被旧新鲜条目挡住.
        panel.request_dlc_audits(&[730]);
        assert_eq!(audit_rx.try_recv().unwrap().app_id, 730);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_unrecorded_script_reports_preservation() {
        let root = tempfile::tempdir().unwrap();
        let (panel, _jobs, _audits) = test_panel(root.path());
        let dir = root.path().join("config/lua");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("730.lua");
        fs::write(&path, "-- user script").unwrap();
        let intent = ConfigIntent::remove_app(730).unwrap();
        let note = panel.apply_app_intent(&intent, 730).unwrap();
        assert!(note.contains("已移除 0 个脚本，保留 1 个"));
        let bars = panel.infobars.lock().unwrap();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].tone, UiTone::Warning);
        assert_eq!(bars[0].message.as_deref(), Some(note.as_str()));
        assert_eq!(fs::read(path).unwrap(), b"-- user script");
    }

    #[test]
    fn remove_app_during_inflight_audit_does_not_resurrect() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (panel, _jobs_rx, audit_rx) = test_panel(&root);
        // 先排一次审计拿到在途 token, 模拟审计在途.
        panel.request_dlc_audits(&[730]);
        let in_flight = audit_rx.try_recv().unwrap();
        assert_eq!(in_flight.app_id, 730);

        // 审计途中移除该 app: 条目与在途登记一起清.
        let intent = ConfigIntent::remove_app(730).unwrap();
        panel.apply_app_intent(&intent, 730).unwrap();
        {
            let g = panel.dlc_audits.lock().unwrap();
            assert!(!g.entries.contains_key(&730));
            assert!(!g.pending.contains_key(&730), "移除应清在途登记");
        }

        // worker 迟到结果回来: token 对不上直接丢弃, 不复活已移除的 app.
        let epoch = panel.state.rules_epoch();
        let mut g = panel.dlc_audits.lock().unwrap();
        let landed = g.complete_audit(
            730,
            in_flight.token,
            DlcAuditEntry {
                missing: 7,
                failed: false,
                epoch,
                generation: in_flight.generation,
                checked_at: Instant::now(),
            },
        );
        assert!(!landed, "迟到结果不应写入");
        assert!(!g.entries.contains_key(&730), "已移除的 app 不应被复活");
        drop(g);
        assert!(panel.missing_dlc_view(&[730]).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_dlc_view_excludes_unmanaged_apps() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let (panel, _jobs_rx, _audit_rx) = test_panel(&root);
        let epoch = panel.state.rules_epoch();
        {
            let mut g = panel.dlc_audits.lock().unwrap();
            let fingerprint = panel.state.with_rules(rules_fingerprint);
            let generation = g.sync_generation(epoch, fingerprint);
            // 条目新鲜但已不受管时不留补全按钮.
            for id in [730, 731] {
                g.entries.insert(
                    id,
                    DlcAuditEntry {
                        missing: 2,
                        failed: false,
                        epoch,
                        generation,
                        checked_at: Instant::now(),
                    },
                );
            }
        }
        let view = panel.missing_dlc_view(&[730]);
        assert_eq!(view.len(), 1);
        assert_eq!(view.get(&730), Some(&2));
        assert!(!view.contains_key(&731));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_dlc_returns_fresh_count_and_reaudits_expired() {
        let root = std::env::temp_dir().join(format!("steamtools-host-dlc-{}", std::process::id()));
        let (mut panel, _jobs_rx, audit_rx) = test_panel(&root);
        let epoch = panel.state.rules_epoch();
        panel.managed = vec![730];
        panel.managed_revision = Some(panel.state.rules_revision());
        {
            let mut g = panel.dlc_audits.lock().unwrap();
            let fingerprint = panel.state.with_rules(rules_fingerprint);
            let generation = g.sync_generation(epoch, fingerprint);
            g.entries.insert(
                730,
                DlcAuditEntry {
                    missing: 2,
                    failed: false,
                    epoch,
                    generation,
                    checked_at: Instant::now(),
                },
            );
        }
        assert_eq!(panel.missing_dlc(730), Some(2));
        assert!(audit_rx.try_recv().is_err(), "新鲜条目不该重审");
        assert_eq!(panel.missing_dlc(731), None, "未受管返回 None");

        // 过期条目返回 None 并触发重审.
        let later = Instant::now() + DLC_AUDIT_TTL + Duration::from_secs(1);
        assert_eq!(panel.missing_dlc_at(730, later), None);
        assert_eq!(audit_rx.try_recv().unwrap().app_id, 730);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn audit_expired_uses_ttl() {
        let now = Instant::now();
        let entry = DlcAuditEntry {
            missing: 0,
            failed: false,
            epoch: 0,
            generation: 0,
            checked_at: now,
        };
        assert!(!audit_expired(&entry, now));
        assert!(!audit_expired(
            &entry,
            now + DLC_AUDIT_TTL - Duration::from_secs(1)
        ));
        assert!(audit_expired(&entry, now + DLC_AUDIT_TTL));
    }

    #[test]
    fn import_and_config_infobars_use_expected_tones() {
        let ok = import_result_infobar("已导入 2 个 lua · app 730");
        assert_eq!(ok.id, "stt-import");
        assert_eq!(ok.tone, UiTone::Success);
        assert_eq!(ok.title, "已导入");
        assert_eq!(ok.message.as_deref(), Some("2 个 lua · app 730"));
        assert_eq!(ok.duration, Some(4000));

        let partial = import_result_infobar("已导入 1 个 lua (部分失败 1)");
        assert_eq!(partial.tone, UiTone::Warning);
        assert_eq!(partial.title, "已导入·部分失败");
        assert_eq!(partial.duration, Some(6000));

        let failed = import_result_infobar("失败: 不是有效 zip");
        assert_eq!(failed.tone, UiTone::Danger);
        assert_eq!(failed.title, "导入失败");
        assert_eq!(failed.message.as_deref(), Some("不是有效 zip"));
        assert_eq!(failed.duration, Some(0));

        let import_err = intent_error_infobar(
            &ConfigIntent::import_lua(vec![("a.lua".into(), "x".into())]).unwrap(),
            "boom",
        );
        assert_eq!(import_err.id, "stt-import");
        assert_eq!(import_err.title, "导入失败");

        let export_err = intent_error_infobar(&ConfigIntent::export_package(730).unwrap(), "boom");
        assert_eq!(export_err.id, "stt-job-730");
        assert_eq!(export_err.title, "导出失败");

        let other_err = intent_error_infobar(&ConfigIntent::remove_app(730).unwrap(), "boom");
        assert_eq!(other_err.id, "stt-config-error");
        assert_eq!(other_err.title, "操作失败");

        let saved =
            config_saved_infobar(&ConfigIntent::set_cloud_root("steamtools/saves").unwrap())
                .unwrap();
        assert_eq!(saved.id, "stt-config-saved");
        assert_eq!(saved.tone, UiTone::Success);
        assert_eq!(saved.title, "已保存");
        assert!(
            config_saved_infobar(&ConfigIntent::set_tool("catalog_add", true).unwrap()).is_none()
        );
    }

    #[test]
    fn rules_missing_dlc_count_skips_owned_and_main_app() {
        let mut rules = AppRules::new();
        rules.add_app(730);
        rules.add_app(731);
        assert_eq!(
            rules_missing_dlc_count(&rules, &[730, 731, 732, 733], 730),
            2
        );
        assert_eq!(rules_missing_dlc_count(&rules, &[731], 730), 0);
    }

    #[test]
    fn pattern_sha_sources_prefer_project_then_mirrors_then_ost_monitor() {
        let sha = "C".repeat(64);
        let downloads = pattern_download_sources(&PatternSection::default());
        let sources = pattern_sha_sources("steamclient", &sha, &downloads).unwrap();
        let file = format!("/steamclient/{}.toml", sha.to_ascii_lowercase());

        assert_eq!(
            sources
                .iter()
                .map(|item| item.0.as_str())
                .collect::<Vec<_>>(),
            [
                "patterns_main",
                "patterns_jsd",
                "patterns_mirror_1",
                "patterns_mirror_2",
                "steam_monitor",
                "steam_monitor_jsd"
            ]
        );
        assert!(sources[0].1.ends_with(&file));
        assert!(sources[2].1.starts_with("https://gh-proxy.com/https://"));
        assert!(sources[3].1.starts_with("https://ghproxy.net/https://"));
        assert!(sources[4].1.contains("/steam-monitor/pattern/steamclient/"));
        assert!(pattern_sha_sources("steam", &sha, &downloads).is_none());
        assert!(pattern_sha_sources("steamclient", "zz", &downloads).is_none());
    }

    #[test]
    fn bundled_patterns_parse_when_present() {
        if BUNDLED_PATTERNS.is_empty() {
            assert!(BUNDLED_PATTERN_COMMIT.is_empty());
            return;
        }
        assert_eq!(BUNDLED_PATTERN_COMMIT.len(), 40);
        assert!(BUNDLED_PATTERN_COMMIT
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit()));
        let mut seen = HashSet::new();
        for pattern in BUNDLED_PATTERNS {
            assert!(matches!(pattern.component, "steamclient" | "steamui"));
            assert_eq!(pattern.dll_sha256.len(), 64);
            assert!(pattern
                .dll_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit()));
            assert!(seen.insert((pattern.component, pattern.dll_sha256.to_ascii_lowercase())));
            assert_eq!(
                bundled_pattern(pattern.component, &pattern.dll_sha256.to_ascii_uppercase()),
                Some(pattern.body)
            );
            let map = stt_metadata::PatternMap::parse_str(
                pattern.component,
                std::str::from_utf8(pattern.body).expect("bundled pattern UTF-8"),
            )
            .unwrap();
            assert!(!map.is_empty());
        }
    }

    #[test]
    fn pattern_body_materializes_without_network() {
        let root = tempfile::tempdir().unwrap();
        let sha = "86733271337f4da121be79dbf1112373ffe1dc96484e4f5d8882f4bdafe0a8b1";
        let body = b"[0x12345678]\nname = \"Demo\"\nrva = \"0x10\"\n";

        assert!(materialize_pattern_body(root.path(), "steamclient", sha, body).unwrap());
        let path = stt_platform::pattern_cache_file(root.path(), "steamclient", sha);
        assert!(path.is_file());
        assert!(stt_metadata::PatternMap::load_file("steamclient", &path).is_ok());
        assert!(!materialize_pattern_body(root.path(), "steamclient", sha, body).unwrap());
        assert_eq!(std::fs::read(path).unwrap(), body);
    }

    #[test]
    fn pattern_download_falls_back_to_next_source() {
        use std::io::Read;
        use std::net::TcpListener;

        let sha = "86733271337f4da121be79dbf1112373ffe1dc96484e4f5d8882f4bdafe0a8b1";
        let body: &'static [u8] = b"[0x12345678]\nname = \"Demo\"\nrva = \"0x10\"\n";
        let unavailable = TcpListener::bind("127.0.0.1:0").unwrap();
        let unavailable_addr = unavailable.local_addr().unwrap();
        drop(unavailable);

        let mirror = TcpListener::bind("127.0.0.1:0").unwrap();
        let mirror_addr = mirror.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = mirror.accept().unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]).into_owned();
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            request
        });
        let sources = vec![
            PatternDownloadSource {
                name: "unavailable".into(),
                base_url: format!("http://{unavailable_addr}"),
            },
            PatternDownloadSource {
                name: "mirror_good".into(),
                base_url: format!("http://{mirror_addr}"),
            },
        ];
        let root = tempfile::tempdir().unwrap();

        let selected =
            fetch_remote_pattern_by_sha(root.path(), "steamclient", sha, &sources, None).unwrap();
        let request = server.join().unwrap();
        assert_eq!(selected.as_deref(), Some("mirror_good"));
        assert!(request.starts_with(&format!("GET /steamclient/{sha}.toml HTTP/1.1\r\n")));
        let cached = std::fs::read(stt_platform::pattern_cache_file(
            root.path(),
            "steamclient",
            sha,
        ))
        .unwrap();
        assert_eq!(cached, body);
    }

    #[test]
    fn pattern_refresh_respects_configured_interval() {
        let now = 2_000_000;
        assert!(pattern_refresh_due_at(now, None, 24));
        assert!(!pattern_refresh_due_at(now, Some(now - 23 * 3600), 24));
        assert!(pattern_refresh_due_at(now, Some(now - 24 * 3600), 24));
        assert!(!pattern_refresh_due_at(now, Some(now + 1), 24));
    }

    #[test]
    fn pattern_cache_write_leaves_only_the_final_file() {
        let root = std::env::temp_dir().join(format!(
            "steamtools-pattern-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let path = root.join("steamtools/pattern/steamui/test.toml");

        write_pattern_cache(&path, b"[0x1]\nname = \"Demo\"\n")
            .expect("pattern cache write should succeed");

        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[0x1]\nname = \"Demo\"\n"
        );
        // 已存在缓存也要能被新内容覆盖 (版本刷新依赖此路径).
        write_pattern_cache(&path, b"[0x2]\nname = \"Demo2\"\n")
            .expect("pattern cache overwrite should succeed");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[0x2]\nname = \"Demo2\"\n"
        );
        let files: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(files, vec![std::ffi::OsString::from("test.toml")]);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bootstrap_loads_lua_without_watch_loop() {
        let dir = std::env::temp_dir().join(format!("steamtools-host-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("config").join("lua")).unwrap();
        fs::write(
            dir.join("config").join("lua").join("t.lua"),
            "addappid(42)\n",
        )
        .unwrap();
        fs::write(
            dir.join("steamtools.toml"),
            "[tools.enabled]\ncatalog_add = true\n",
        )
        .unwrap();

        let state = bootstrap_config(&dir).unwrap();
        let report = state.reload_lua_dirs(&dir);
        assert_eq!(report.files_ok, 1);
        assert!(state.with_rules(|r| r.is_owned(42)));

        stt_platform::ensure_data_dir(&dir).unwrap();
        let log = stt_platform::host_log_path(&dir);
        let body = format!(
            "status=init complete\nrules_epoch={}\nowned_count={}\n",
            state.rules_epoch(),
            state.owned_count()
        );
        fs::write(&log, body).unwrap();
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains("init complete"), "{text}");
        assert!(text.contains("owned_count=1"), "{text}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_catalog_does_not_fall_back_to_synthetic_mock() {
        let dir = Path::new("unused");
        let config = CatalogSection::default();

        // 默认走内置社区链, 不静默回退 synthetic Mock.
        let provider = build_catalog_provider(dir, &config).unwrap();
        assert_eq!(provider.id(), "chain");
        assert_ne!(provider.id(), "mock");
    }

    #[test]
    fn mock_provider_requires_explicit_mode() {
        let dir = Path::new("unused");
        let config = CatalogSection::default();
        let provider = build_catalog_provider(dir, &config).unwrap();
        assert_ne!(provider.id(), "mock");

        let config = CatalogSection {
            mode: CatalogMode::Mock,
            ..CatalogSection::default()
        };
        let provider = build_catalog_provider(dir, &config).unwrap();

        assert_eq!(provider.id(), "mock");
    }

    #[test]
    fn lua_catalog_uses_fixed_file_and_reports_final_source() {
        let root = std::env::temp_dir().join(format!(
            "steamtools-host-lua-catalog-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let lua_dir = ConfigState::default_lua_dir(&root);
        fs::create_dir_all(&lua_dir).unwrap();
        fs::write(
            lua_dir.join("catalog.lua"),
            r#"
function fetch_catalog(app_id)
  return '{"schema_version":1,"apps":[{"app_id":' .. app_id .. '}]}'
end
"#,
        )
        .unwrap();
        let config = CatalogSection {
            mode: CatalogMode::Lua,
            ..CatalogSection::default()
        };

        let provider = build_catalog_provider(&root, &config).unwrap();
        let outcome = provider.fetch_with_trace(42).unwrap();

        assert_eq!(outcome.source, "lua");
        assert_eq!(outcome.trace.len(), 1);
        assert_eq!(outcome.trace[0].outcome, CatalogTraceOutcome::Hit);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn download_kit_runs_by_default() {
        let tools = stt_config::ToolRegistry::with_defaults();
        let report = stt_steamclient::plan_download_kit(
            &tools,
            &stt_metadata::PatternStore::new(),
            "steamclient",
            stt_steamclient::DownloadFeatureSet::compiled(),
            stt_steamclient::DownloadRuntimeSwitches::default(),
            stt_steamclient::DownloadDataAvailability::default(),
        );

        assert!(!report
            .capabilities
            .iter()
            .any(|item| item.status == stt_steamclient::DownloadCapabilityStatus::ToolDisabled));
    }

    #[test]
    fn store_accel_detail_does_not_claim_pac_without_an_egress() {
        let state = ConfigState::new();
        let mut host = HostConfig::default();
        host.tools.enabled.insert("store_accel".into(), true);
        state.apply_host(host);
        assert!(store_accel_detail(Path::new("C:/steam"), &state).contains("不会修改系统 PAC"));

        let mut host = state.host();
        host.store_accel.egress = StoreAccelEgress::DirectDns;
        state.apply_host(host);
        assert!(store_accel_detail(Path::new("C:/steam"), &state).contains("兼容模式"));

        let mut host = state.host();
        host.store_accel.egress = StoreAccelEgress::LocalCdn;
        host.store_accel.clash_fallback = "127.0.0.1:7890".into();
        state.apply_host(host);
        let detail = store_accel_detail(Path::new("C:/steam"), &state);
        assert!(detail.contains("degraded"));
        assert!(detail.contains("local_direct"));
        assert!(detail.contains("clash_fallback"));

        let mut host = state.host();
        host.store_accel.egress = StoreAccelEgress::HttpConnect;
        host.store_accel.upstream = "203.0.113.9:443".into();
        state.apply_host(host);
        let detail = store_accel_detail(Path::new("C:/steam"), &state);
        assert!(detail.contains("degraded"));
        assert!(detail.contains("user_connect"));
    }

    #[test]
    fn token_without_configured_app_is_not_available() {
        let mut rules = AppRules::new();
        rules.set_access_token(42, 123);

        assert!(!has_configured_access_token(&rules));
    }

    #[test]
    fn configured_app_with_nonzero_token_is_available() {
        let mut rules = AppRules::new();
        rules.add_app(42);
        rules.set_access_token(42, 123);

        assert!(has_configured_access_token(&rules));
    }

    #[test]
    fn configured_app_with_zero_token_is_not_available() {
        let mut rules = AppRules::new();
        rules.add_app(42);
        rules.set_access_token(42, 0);

        assert!(!has_configured_access_token(&rules));
    }

    #[cfg(all(
        feature = "download-manifest",
        feature = "download-key",
        feature = "download-token",
        feature = "download-request-code"
    ))]
    #[test]
    fn store_catalog_job_reaches_atomic_lua_core_snapshots_and_license_notify() {
        let body = format!(
            r#"{{"schema_version":1,"apps":[{{"app_id":42,"access_token":"123","depots":[{{"depot_id":43,"key":"{}","manifest":{{"gid":"99","size":"100"}}}}]}}]}}"#,
            "ab".repeat(32)
        )
        .into_bytes();
        let mut host = HostConfig::default();
        host.tools.enabled.insert("download_kit".to_owned(), true);
        let StoreCatalogRun {
            root,
            state,
            note,
            feedback,
            _guard,
        } = run_store_catalog_job(host, body);
        let feedback = feedback.first().expect("missing button feedback");
        assert!(feedback.contains("已添加·未同步"), "{feedback}");
        let lua_path = stt_config::catalog_lua_path(root.path(), 42);
        let lua = fs::read_to_string(&lua_path).unwrap();
        assert!(lua.contains("addappid(43, 0,"), "{lua}");
        assert!(!lua_path.with_file_name("42.lua.tmp").exists());
        assert!(state.rules_epoch() > 0);
        assert!(state.with_rules(|rules| rules.is_owned(42)));

        let snapshot = capture_download_runtime_snapshot(
            &state,
            stt_steamclient::DownloadRuntimeSwitches::default(),
        );
        assert_eq!(snapshot.manifests.get(&43).unwrap().manifest_gid, 99);
        assert_eq!(snapshot.keys.get(&43).map(String::len), Some(64));
        assert_eq!(snapshot.tokens.get(&42), Some(&123));
        assert_eq!(snapshot.request_code_depots, HashSet::from([43]));
        // package0 注入主 app 与 depot.
        let queue = license_queue().unwrap();
        assert!(queue.injected_contains(42));
        assert!(queue.injected_contains(43));
        let configured = configured_apps().unwrap();
        let configured_ids = configured
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(configured_ids.contains(&42));
        assert!(configured_ids.contains(&43));

        assert!(note.starts_with("部分成功: 添加入库 42"), "{note}");
        let panel = ConfigSnapshot::from_state(&state, root.path(), "test", &note);
        assert_eq!(panel.note, note);
        let log = fs::read_to_string(stt_platform::host_log_path(root.path())).unwrap();
        assert!(
            log.contains("catalog_add=partial result=partial source=store_cdp app_id=42"),
            "{log}"
        );
        assert!(log.contains("provider=custom_http"), "{log}");
        // insert=2: app 42 + depot 43.
        assert!(log.contains("package=notify mode=logic insert=2"), "{log}");
        assert!(log.contains("package_ids=42,43"), "{log}");
    }

    #[cfg(all(
        feature = "download-manifest",
        feature = "download-key",
        feature = "download-token",
        feature = "download-request-code"
    ))]
    #[test]
    fn store_catalog_job_prunes_keyless_depot_and_still_imports() {
        // provider 只给 manifest 不给 key: prune 后下载面为空, 仍入库成功, 但要提示缺 key.
        let body = r#"{"schema_version":1,"apps":[{"app_id":42,"depots":[{"depot_id":43,"manifest":{"gid":"99","size":"100"}}]}]}"#
            .as_bytes()
            .to_vec();
        let run = run_store_catalog_job(HostConfig::default(), body);
        // 按钮回写 + 信息条 + 缺 key 弹窗: depot 已被 prune, 用户得知道下不了.
        let [first, bar, second] = run.feedback.as_slice() else {
            panic!("expected 3 feedback messages, got {}", run.feedback.len());
        };
        assert!(first.contains("已添加·未同步"), "{first}");
        assert!(bar.contains("stt-ui-infobar"), "{bar}");
        assert!(bar.contains("stt-job-42"), "{bar}");
        assert!(bar.contains("已添加·未同步"), "{bar}");
        assert!(second.contains("stt-missing-key"), "{second}");
        assert!(second.contains("Depot 43"), "{second}");

        let note = run.note;
        assert!(note.contains("已写入 SteamTools 管理"), "{note}");
        assert!(note.contains("缺 下载密钥 (Depot 43)"), "{note}");

        // 落盘 lua 只有 app 行, 没有无 key 的 depot.
        let lua = fs::read_to_string(run.root.path().join("config/lua/42.lua")).unwrap();
        assert!(lua.contains("addappid(42"), "{lua}");
        assert!(!lua.contains("addappid(43"), "{lua}");
        assert!(!lua.contains("setmanifestid(43"), "{lua}");
    }

    #[test]
    fn missing_log_suffix_flags_each_missing_kind() {
        let empty = MissingDownloadData::default();
        assert_eq!(missing_log_suffix(&empty), "");
        let keys = MissingDownloadData {
            depot_keys: vec![43, 7],
            access_token: false,
        };
        assert_eq!(missing_log_suffix(&keys), " missing=depot_keys=43,7");
        let token = MissingDownloadData {
            depot_keys: vec![],
            access_token: true,
        };
        assert_eq!(
            missing_log_suffix(&token),
            " missing=missing_access_token=1"
        );
    }

    #[test]
    fn catalog_feedback_uses_the_same_three_outcome_labels() {
        for (result, note_label, button_part, has_all) in [
            (CatalogJobResult::Success, "成功", "已添加入库", true),
            (
                CatalogJobResult::Success,
                "成功",
                "已添加·缺下载数据",
                false,
            ),
            (CatalogJobResult::Partial, "部分成功", "已添加·未同步", true),
            (CatalogJobResult::Failure, "失败", "添加失败", true),
        ] {
            assert!(catalog_job_note(result, 42, "", "detail", false).starts_with(note_label));
            assert!(catalog_button_label(result, 42, has_all, false).contains(button_part));
            assert!(!result.as_str().is_empty());
        }
    }

    #[test]
    fn dlc_only_feedback_uses_unlock_labels() {
        assert!(
            catalog_job_note(CatalogJobResult::Success, 42, "", "detail", true)
                .starts_with("成功: 解锁 DLC 42")
        );
        assert_eq!(
            catalog_button_label(CatalogJobResult::Success, 42, true, true),
            "已解锁 DLC"
        );
        assert_eq!(
            catalog_button_label(CatalogJobResult::Partial, 42, true, true),
            "已解锁·未同步"
        );
        assert_eq!(
            catalog_button_label(CatalogJobResult::Failure, 42, true, true),
            "解锁失败 42"
        );
    }

    #[cfg(all(
        feature = "download-manifest",
        feature = "download-key",
        feature = "download-token",
        feature = "download-request-code"
    ))]
    #[test]
    fn each_runtime_switch_clears_only_its_own_snapshot() {
        let state = ConfigState::new();
        let mut host = HostConfig::default();
        host.tools.enabled.insert("download_kit".to_owned(), true);
        state.apply_host(host);
        state.apply_lua(
            concat!(
                "addappid(42)\n",
                "addappid(43, 0, \"abababababababababababababababababababababababababababababababab\")\n",
                "addtoken(42, \"123\")\n",
                "setmanifestid(43, \"99\")\n",
                "setappdepots(42, {43})\n"
            ),
        )
        .unwrap();

        let cases = [
            stt_steamclient::DownloadRuntimeSwitches {
                manifest: false,
                ..stt_steamclient::DownloadRuntimeSwitches::default()
            },
            stt_steamclient::DownloadRuntimeSwitches {
                key: false,
                ..stt_steamclient::DownloadRuntimeSwitches::default()
            },
            stt_steamclient::DownloadRuntimeSwitches {
                token: false,
                ..stt_steamclient::DownloadRuntimeSwitches::default()
            },
            stt_steamclient::DownloadRuntimeSwitches {
                request_code: false,
                ..stt_steamclient::DownloadRuntimeSwitches::default()
            },
        ];
        for (index, switches) in cases.into_iter().enumerate() {
            let snapshot = capture_download_runtime_snapshot(&state, switches);
            assert_eq!(snapshot.manifests.is_empty(), index == 0);
            assert_eq!(snapshot.keys.is_empty(), index == 1);
            assert_eq!(snapshot.tokens.is_empty(), index == 2);
            assert_eq!(snapshot.request_code_depots.is_empty(), index == 3);
        }
    }
}
