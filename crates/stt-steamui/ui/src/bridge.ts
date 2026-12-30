export interface ToolView {
  id: string;
  name: string;
  enabled: boolean;
  placeholder: boolean;
  detail: string;
}

export interface ConnectMemberView {
  steam_id: string;
  name: string;
}

export interface ConnectLobbyView {
  id: string;
  name: string;
  host_name: string;
  host_id: string;
  mode: string;
  members: number;
}

export interface ConnectChatView {
  sender_id: string;
  sender_name: string;
  text: string;
}

export interface ConnectTunRoute {
  ip: string;
  steam_id: string;
  name: string;
  is_local: boolean;
}

export interface ConnectSnapshot {
  enabled: boolean;
  mode: string;
  modes: string[];
  bind_port: number;
  local_port: number;
  room_name: string;
  publish: boolean;
  status: string;
  active: boolean;
  phase: string;
  effective_mode: string;
  steam_id: string;
  lobby_id: string;
  host_id: string;
  is_host: boolean;
  listening: boolean;
  local_clients: number;
  searching: boolean;
  tun_ip: string;
  tun_device: string;
  routes: ConnectTunRoute[];
  members: ConnectMemberView[];
  lobbies: ConnectLobbyView[];
  chat: ConnectChatView[];
  invite_lobby: string;
  error: string;
}

export interface ConfigSnapshot {
  version: string;
  tools: ToolView[];
  log_level: string;
  log_levels: string[];
  catalog_mode: string;
  catalog_modes: string[];
  catalog_url_template: string;
  catalog_status: string;
  catalog_auto_dlc: boolean;
  manifest_url: string;
  manifest_failover: boolean;
  manifest_sources: string[];
  ipc_forge_mode: string;
  ipc_forge_modes: string[];
  stats_enable_api: boolean;
  cloud_enabled: boolean;
  cloud_mode: string;
  cloud_modes: string[];
  cloud_root: string;
  inject_enabled: boolean;
  inject_library_x64: string;
  inject_library_x86: string;
  owned_count: number;
  epoch: number;
  channel: string;
  note: string;
  update_status: string;
  about: [string, string][];
  managed: number[];
  managed_names: Record<string, string>;
  managed_capsules: Record<string, string>;
  managed_missing_dlc: Record<string, number>;
  connect: ConnectSnapshot;
}

export type ConfigIntent =
  | { kind: "set_tool"; id: string; on: boolean }
  | { kind: "set_log_level"; value: string }
  | { kind: "set_catalog_mode"; value: string }
  | { kind: "set_catalog_url_template"; value: string }
  | { kind: "set_catalog_auto_dlc"; on: boolean }
  | { kind: "set_manifest_url"; value: string }
  | { kind: "set_manifest_failover"; on: boolean }
  | { kind: "set_ipc_forge_mode"; value: string }
  | { kind: "set_stats_enable_api"; on: boolean }
  | { kind: "set_cloud_enabled"; on: boolean }
  | { kind: "set_cloud_mode"; value: string }
  | { kind: "set_cloud_root"; value: string }
  | { kind: "set_inject_enabled"; on: boolean }
  | { kind: "set_inject_library_x64"; value: string }
  | { kind: "set_inject_library_x86"; value: string }
  | { kind: "set_connect_mode"; value: string }
  | { kind: "set_connect_bind_port"; port: number }
  | { kind: "set_connect_local_port"; port: number }
  | { kind: "set_connect_room_name"; value: string }
  | { kind: "set_connect_publish"; on: boolean }
  | { kind: "connect_create" }
  | { kind: "connect_refresh" }
  | { kind: "connect_join"; value: string }
  | { kind: "connect_leave" }
  | { kind: "connect_send_chat"; value: string }
  | { kind: "refresh_app"; app_id: number }
  | { kind: "complete_dlc"; app_id: number }
  | { kind: "remove_app"; app_id: number }
  | { kind: "export_package"; app_id: number }
  | { kind: "open_export_folder"; app_id: number }
  | { kind: "import_lua"; files: Array<{ name: string; body: string }> }
  | { kind: "import_package_chunk"; upload_id: string; name: string; index: number; total: number; total_bytes: number; data: string };

declare global {
  interface Window {
    __STTUI?: {
      infobar(options: {
        id: string;
        tone: "danger" | "info" | "progress" | "success" | "warning";
        title: string;
        message?: string;
        duration?: number;
        actions?: { label: string; kind: "primary" | "secondary"; onClick: () => void }[];
      }): { close(): void };
    };
    __SteamToolsIntents?: ConfigIntent[];
    __SteamToolsPanel?: { update: (snapshot: ConfigSnapshot) => void; go?: (page: string) => void };
    __SteamToolsStartPage?: string;
    __SteamToolsClose?: (() => void) | null;
    __SteamToolsClosed?: boolean;
    __SteamToolsWant?: boolean;
    __SteamToolsNavRow?: Element | null;
  }
}

export function emitIntent(intent: ConfigIntent): void {
  const queue = window.__SteamToolsIntents ?? (window.__SteamToolsIntents = []);
  queue.push(intent);
}

export const EMPTY_SNAPSHOT: ConfigSnapshot = {
  version: "?",
  tools: [],
  log_level: "info",
  log_levels: [],
  catalog_mode: "community",
  catalog_modes: [],
  catalog_url_template: "",
  catalog_status: "Community 多源聚合",
  catalog_auto_dlc: true,
  manifest_url: "opensteamtool",
  manifest_failover: true,
  manifest_sources: [],
  ipc_forge_mode: "forge",
  ipc_forge_modes: [],
  stats_enable_api: true,
  cloud_enabled: true,
  cloud_mode: "steam760",
  cloud_modes: [],
  cloud_root: "",
  inject_enabled: false,
  inject_library_x64: "",
  inject_library_x86: "",
  owned_count: 0,
  epoch: 0,
  channel: "",
  note: "",
  update_status: "",
  about: [],
  managed: [],
  managed_names: {},
  managed_capsules: {},
  managed_missing_dlc: {},
  connect: {
    enabled: false,
    mode: "tcp",
    modes: ["tcp", "tun"],
    bind_port: 8888,
    local_port: 25565,
    room_name: "",
    publish: true,
    status: "已关闭",
    active: false,
    phase: "idle",
    effective_mode: "",
    steam_id: "",
    lobby_id: "",
    host_id: "",
    is_host: false,
    listening: false,
    local_clients: 0,
    searching: false,
    tun_ip: "",
    tun_device: "",
    routes: [],
    members: [],
    lobbies: [],
    chat: [],
    invite_lobby: "",
    error: ""
  }
};
