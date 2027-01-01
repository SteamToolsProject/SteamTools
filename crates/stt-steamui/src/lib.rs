//! steamui 侧状态报告, 缺 pattern 时只降级本层.

mod achievements;
mod cdp_bridge;
mod cdp_pipe;
mod cef_debug;
mod config_panel;
mod install;
mod library_detour;
mod library_ux;
mod store_debug;
mod store_inject;
mod ui_kit;
mod ui_notice;

pub use achievements::{achievement_text, AchievementSession};
pub use library_detour::{
    is_attached as library_detour_attached, library_addition_stats, library_detour_stats,
    register_license_validator, register_ux, try_install_library_detours,
    C_APP_OVERVIEW_CHANGE_REMOVED_APPID, C_STEAM_APP_APP_STATE_FLAGS, C_STEAM_APP_OWNERSHIP_FLAGS,
    C_STEAM_APP_PURCHASED_TIME, E_APP_STATE_UNINSTALLED,
};

pub use cdp_bridge::{
    cdp_store_inject_js, parse_pending_jobs, poll_store_cdp, poll_store_cdp_default,
    run_store_cdp_loop, run_store_cdp_loop_with_js, store_button_result_js,
    store_dlc_picker_error_js, store_dlc_picker_js, store_missing_key_warn_js, store_teardown_js,
    StoreCdpPoll, StorePendingJob, CDP_STORE_INJECT_JS, STORE_TEARDOWN_JS,
};
pub use cdp_pipe::{poll_store_pipe, run_store_pipe_loop, CdpPipeSession, PipeTarget};
pub use cef_debug::{
    cef_debug_iat_stats, cef_debug_rewrites, cef_debug_stats, install_cef_debug_hook, pipe_armed,
    take_devtools_pipe, take_launch_snapshot, wait_cef_debug_hook, CefDebugReport, CefDebugStatus,
};
pub use config_panel::{
    dlc_only_apps_js, managed_apps_js, nav_tick_js, panel_update_js, parse_panel_tick,
    snapshot_json, PanelBridge, PanelState, PanelTick, ViewRole, LIBRARY_MENU_JS,
    LIBRARY_MENU_TEARDOWN_JS, NAV_TICK_JS, PANEL_JS,
};
pub use install::{
    plan_library_ux_install, LibraryUxInstallReport, LibraryUxInstallStatus,
    LIBRARY_UX_HOOK_SYMBOLS, LIBRARY_UX_SYMBOLS,
};
pub use library_ux::{LibraryUx, RemovalDrainAction};
pub use store_debug::{
    alloc_cef_debug_port, cdp_host_port, cef_debug_port, is_webhelper_launch,
    rewrite_webhelper_cmdline, session_port_live, DebugChannel, LEGACY_CDP_PORT,
};
pub use store_inject::{app_id_from_store_path, STORE_INJECT_JS};
pub use ui_kit::{
    ui_close_infobar_js, ui_infobar_js, ui_kit_js, ui_modal_js, UiAction, UiInfobar, UiIntent,
    UiModal, UiTone, UI_KIT_VERSION,
};
pub use ui_notice::{export_done_notice_js, UiNotice};
