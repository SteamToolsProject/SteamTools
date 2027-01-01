//! steamclient 的 package 与 ownership 逻辑.

mod cloud;
mod connect;
mod connect_proxy;
mod denuvo;
mod download;
mod hooks;
mod inject;
mod install;
mod ipc;
#[cfg(feature = "download-key")]
mod key;
mod layout;
mod legacy_key;
mod license;
#[cfg(feature = "download-manifest")]
mod manifest;
mod manifest_code;
mod net_consumers;
mod net_queue;
mod net_recv;
mod net_send;
mod onlinefix;
mod onlinefix_hooks;
mod ownership;
mod pending_tickets;
mod persona;
mod pipe;
mod presence;
mod protection;
mod protection_process;
mod proto;
#[cfg(feature = "download-request-code")]
mod request_code;
mod stats;
mod stats_schema;
#[cfg(feature = "download-token")]
mod token;
mod verified;
mod wire;

pub use cloud::{configure_cloud, is_cloud_active, set_cloud_account_id, sync_cloud_apps};
pub use connect::achievements::{run_achievement_helper, AchievementRequest, AchievementSnapshot};
pub use connect::{
    clear_connect_start_failure, configure_connect, connect_create_lobby,
    connect_helper_configured, connect_is_ready, connect_join_lobby, connect_last_error,
    connect_leave_lobby, connect_lobby_data, connect_lobby_id, connect_lobby_owner,
    connect_member_count, connect_phase, connect_probe_minimal, connect_pump,
    connect_refresh_lobbies, connect_send_chat, connect_shared_view, connect_shutdown,
    connect_start, connect_status, connect_steam_id, connect_try_leave_lobby, connect_view,
    set_connect_helper_path, set_connect_library_path, set_connect_tun_library_path,
    ConnectChatEntry, ConnectConfig, ConnectLobbyInfo, ConnectMemberInfo, ConnectProbe,
    ConnectStatus, ConnectTunRoute, ConnectView, CONNECT_HELPER_FILE_NAME,
};
pub use connect_proxy::{connect_start_with_helper, run_connect_helper};
pub use denuvo::{DenuvoAuthStage, DenuvoAuthState, END_DENUVO_VERIFICATION_HANDSHAKE};
pub use download::{
    plan_download_kit, DownloadCapability, DownloadCapabilityReport, DownloadCapabilityStatus,
    DownloadDataAvailability, DownloadFeatureSet, DownloadKitReport, DownloadRuntimeSwitches,
};
pub use hooks::{
    add_configured_app, apply_ui_actions, has_valid_license, hook_stats, is_attached,
    notify_license_changed, package_info_stats, refresh_configured_gate, register_runtime,
    remove_configured_app, runtime_queue, set_configured_apps, set_forced_denuvo_apps,
    set_ui_action_handler, try_install_package_hooks,
};
pub use inject::configure_inject;
pub use install::{
    plan_package_install, PackageInstallReport, PackageInstallStatus, PACKAGE_HOOK_SYMBOLS,
    PACKAGE_OPTIONAL_SYMBOLS, PACKAGE_P0_SYMBOLS,
};
pub use ipc::{hooks as ipc_hooks, ipc_buffer, ipc_message, ipc_table, ticket_forge};
#[cfg(feature = "download-key")]
pub use key::{
    depot_key_hook_stats, is_depot_key_hook_attached, real_depot_key, replace_depot_keys,
    try_install_config_store_ticket_hook, try_install_depot_key_hook, DepotKeySnapshotReport,
};
pub use layout::{
    app_ownership, package_info, utl_vector, APP_OWNERSHIP_SIZE, APP_RELEASE_STATE_RELEASED,
    INJECTED_PACKAGE_ACCESS_TOKEN, INJECTED_PACKAGE_ID, PACKAGE_STATUS_AVAILABLE,
    PACKAGE_STATUS_INVALID,
};
pub use legacy_key::replace_legacy_cd_keys;
pub use license::{plan_init_fake_license, LicenseNotifyPlan, LicenseQueue, UiLicenseAction};
#[cfg(feature = "download-manifest")]
pub use manifest::{
    is_manifest_hook_attached, manifest_hook_stats, replace_manifest_overrides,
    try_install_manifest_hook,
};
pub use manifest_code::{
    ManifestCodeFailureKind, ManifestCodeProvider, ManifestCodeProviderResult, ManifestCodeRequest,
    ManifestCodeResolution, ManifestCodeResolverChain, ManifestCodeStage, ManifestCodeTraceEntry,
    ManifestCodeTraceOutcome, ManifestCodeUnresolved,
};
pub use net_consumers::{is_net_hooks_attached, try_install_net_hooks};
pub use onlinefix_hooks::{
    is_onlinefix_hook_ready, try_install_onlinefix_hooks, OnlineFixInstallReport,
};
pub use ownership::{
    app_is_configured, configured_in_rules, decide_ownership_rewrite, ForgedOwnershipFields,
    OwnershipRewrite,
};
pub use presence::{
    is_presence_net_hook_attached, replace_family_share_apps, set_game_name_root,
    set_presence_broadcast, try_install_presence_net_hook, PresenceRewrite,
};
pub use protection::{
    scan_protection_bytes, scan_protection_file, DetectionMethod, ProtectionScan, OEP_PATTERN,
};
pub use protection_process::{
    scan_process_protection, select_candidates, ModuleCandidate, ProtectionScanReport,
};
#[cfg(feature = "download-request-code")]
pub use request_code::{
    cancel_manifest_code_work, complete_manifest_code_work, inspect_manifest_code_request_frame,
    is_manifest_code_hook_attached, manifest_code_hook_stats, register_manifest_code_worker,
    replace_manifest_code_depots, rewrite_manifest_code_response_frame,
    rewrite_manifest_code_runtime_response, try_install_manifest_code_hooks,
    ManifestCodeCompletion, ManifestCodeDepotSnapshotReport, ManifestCodeJob, ManifestCodeJobTable,
    ManifestCodeJobTicket, ManifestCodeRegister, ManifestCodeResolveWork,
    ManifestCodeResponseRewrite,
};
pub use stats::{configure_stats, replace_stats_steam_ids, stats_steam_id_for};
#[cfg(feature = "download-token")]
pub use token::{
    access_token_hook_stats, is_access_token_hook_attached, replace_access_tokens,
    rewrite_access_token_frame, try_install_access_token_hook, AccessTokenRewrite,
    AccessTokenSnapshotReport,
};
