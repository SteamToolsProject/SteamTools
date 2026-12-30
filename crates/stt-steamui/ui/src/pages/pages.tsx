import { h } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { ConfigIntent, ConfigSnapshot, emitIntent } from "../bridge";
import { Button, EmptyState, FormRow, Icon, Segmented, Toggle } from "../components/ui";

const CATALOG_LABELS: Record<string, string> = { disabled: "关闭", custom_http: "自定义接口", lua: "本地脚本", community: "社区多源", mock: "开发模式" };

const MANIFEST_LABELS: Record<string, string> = { "20770407": "20770407", manifestdex: "ManifestDeX", opensteamtool: "OpenSteamTool", steamrun: "SteamRun", wudrm: "WuDRM" };

const IPC_FORGE_LABELS: Record<string, string> = { off: "关闭", record: "仅记录", forge: "启用" };
const CLOUD_MODE_LABELS: Record<string, string> = { local: "本地仓库", steam760: "Steam 760 云" };

function channelLabel(channel: string): string {
  if (channel === "pipe") return "高速通道";
  if (channel.startsWith("127.")) return "兼容通道";
  return channel;
}

const TOOL_DESCRIPTIONS: Record<string, string> = {
  catalog_add: "商店页显示「添加入库」按钮",
  library_ux: "库中右键游戏追加「刷新清单 / 移除」",
  config_ui: "打开 SteamTools 设置面板",
  download_kit: "补齐清单、密钥与令牌; 库内可下载, 本身不加速也不代下载",
  store_accel: "优化商店页面访问",
  lua_drop: "在脚本目录页拖入 .lua 导入",
  connect: "Steam 联机组网 (TCP 端口转发 / TUN 虚拟网卡)",
};

function appNameFromSteamDom(appId: number): string {
  if (typeof document === "undefined") return `Steam 应用 ${appId}`;
  const id = String(appId);
  const selectors = [
    `[data-appid="${id}"]`,
    `[data-app-id="${id}"]`,
    `img[src*="/apps/${id}/"]`,
    `a[href*="/app/${id}/"]`,
  ];
  const clean = (value: string | null | undefined): string | null => {
    const text = (value || "").replace(/\s+/g, " ").trim();
    if (!text || text === id || /^\d+$/.test(text) || text.length > 90) return null;
    return text;
  };
  for (const selector of selectors) {
    for (const node of Array.from(document.querySelectorAll<HTMLElement>(selector))) {
      for (const labelled of [node.getAttribute("aria-label"), node.getAttribute("data-tooltip-text"), node.getAttribute("title"), node.getAttribute("alt")]) {
        const value = clean(labelled);
        if (value) return value;
      }
      let current: HTMLElement | null = node;
      for (let depth = 0; current && depth < 7; depth += 1, current = current.parentElement) {
        const value = clean(current.innerText || current.textContent);
        if (value && !value.includes("刷新") && !value.includes("移除")) return value;
      }
    }
  }
  return `Steam 应用 ${appId}`;
}

const TOOL_ICONS: Record<string, string> = {
  catalog_add: "M12 3a9 9 0 100 18 9 9 0 000-18zM12 8v8M8 12h8",
  library_ux: "M4 6h16M4 12h16M4 18h10",
  config_ui: "M4 5h16v14H4zM4 9h16M7 15h6",
  download_kit: "M12 4v11M8 11l4 4 4-4M5 20h14",
  store_accel: "M13 2L3 14h9l-1 8 10-12h-9l1-8z",
  lua_drop: "M12 16V5M8 9l4-4 4 4M5 19h14",
  connect: "M12 3a9 9 0 100 18 9 9 0 000-18zM3 12h18M12 3c2.8 3.6 2.8 14.4 0 18M12 3c-2.8 3.6-2.8 14.4 0 18",
};

type FeatureSwitch = { id: string; name: string; detail: string; icon: string; value: (snapshot: ConfigSnapshot) => boolean; intent: (on: boolean) => ConfigIntent };

const FEATURE_SWITCHES: FeatureSwitch[] = [
  { id: "auto_dlc", name: "自动添加 DLC", detail: "刷新清单与导入时自动补 DLC; 关闭只加本体", icon: "M12 3l8 5-8 5-8-5 8-5zM4 13l8 5 8-5", value: (s) => s.catalog_auto_dlc, intent: (on) => ({ kind: "set_catalog_auto_dlc", on }) },
  { id: "manifest_failover", name: "清单失败换源", detail: "首选源失败后自动尝试其余源", icon: "M4 7h13m0 0l-3-3m3 3l-3 3M20 17H7m0 0l3-3m-3 3l3 3", value: (s) => s.manifest_failover, intent: (on) => ({ kind: "set_manifest_failover", on }) },
  { id: "stats_api", name: "成就统计 API", detail: "从外部 stats API 解析成就 SteamID", icon: "M5 19h14M7 15V9m5 6V5m5 10v-4", value: (s) => s.stats_enable_api, intent: (on) => ({ kind: "set_stats_enable_api", on }) },
  { id: "cloud_save", name: "云存档", detail: "接管入库游戏 Cloud.* 请求; 关闭走 Steam 原生云端", icon: "M7 18h10a4 4 0 000-8 6 6 0 00-11.5 2A3 3 0 007 18z", value: (s) => s.cloud_enabled, intent: (on) => ({ kind: "set_cloud_enabled", on }) },
  { id: "game_inject", name: "游戏进程注入", detail: "仅对识别的游戏进程按架构注入一次; 先到配置页填库路径", icon: "M9 3v5m6-5v5M7 8h10v4a5 5 0 01-10 0V8zM12 17v4", value: (s) => s.inject_enabled, intent: (on) => ({ kind: "set_inject_enabled", on }) },
];

const TUN_PERMISSION = "「SteamTools 联机组网」需要管理员权限来配置 TUN 虚拟网卡.";

export function ToolsPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const [pending, setPending] = useState<Record<string, boolean>>({});
  const rows = [
    ...snapshot.tools.map((tool) => ({
      id: tool.id,
      name: tool.name,
      detail: tool.id === "connect" && snapshot.connect.mode === "tun"
        ? TUN_PERMISSION
        : TOOL_DESCRIPTIONS[tool.id] || "内置工具",
      icon: TOOL_ICONS[tool.id] || "M12 8v8M8 12h8",
      on: tool.enabled,
      placeholder: tool.placeholder,
      toggle: (next: boolean) => emitIntent({ kind: "set_tool" as const, id: tool.id, on: next }),
    })),
    ...FEATURE_SWITCHES.map((feature) => ({
      id: feature.id,
      name: feature.name,
      detail: feature.detail,
      icon: feature.icon,
      on: feature.value(snapshot),
      placeholder: false,
      toggle: (next: boolean) => emitIntent(feature.intent(next)),
    })),
  ];
  const enabled = rows.filter((row) => row.on).length;
  const total = rows.length;
  const percent = total ? Math.round((enabled / total) * 100) : 0;
  useEffect(() => {
    setPending((old) => {
      const next = { ...old };
      let changed = false;
      for (const row of rows) {
        if (next[row.id] === row.on) {
          delete next[row.id];
          changed = true;
        }
      }
      if (snapshot.note.startsWith("失败")) return Object.keys(next).length ? {} : old;
      return changed ? next : old;
    });
  }, [snapshot]);
  return (
    <div className="stt-tools">
      <div className="stt-tools-head">
        <span>已启用 <b>{enabled}</b> / {total}</span>
        <span className="stt-tools-meter"><i style={{ width: `${percent}%` }} /></span>
      </div>
      <div className="stt-tools-list">
        {rows.map((row) => {
          const desired = pending[row.id];
          const isPending = desired !== undefined;
          const on = isPending ? desired : row.on;
          const state = isPending ? "保存中" : row.placeholder ? "开发中" : on ? "已启用" : "已关闭";
          return (
            <div key={row.id} className={`stt-tool-row${on ? " stt-tool-on" : ""}`}>
              <span className="stt-icon-tile"><Icon path={row.icon} /></span>
              <div className="stt-tool-main">
                <div className="stt-tool-name">{row.name}</div>
                <div className="stt-tool-detail">{row.detail}</div>
              </div>
              <span className={`stt-tool-state${isPending || on ? " stt-tool-state-on" : ""}`}>{state}</span>
              <Toggle checked={on} disabled={row.placeholder || isPending} label={`${row.placeholder ? "查看" : "切换"} ${row.name}`} onChange={() => { const next = !row.on; setPending((old) => ({ ...old, [row.id]: next })); row.toggle(next); }} />
            </div>
          );
        })}
      </div>
    </div>
  );
}

function PathField({ title, detail, value, placeholder, onSave }: { title: string; detail: string; value: string; placeholder: string; onSave: (value: string) => void }) {
  const [draft, setDraft] = useState<string | null>(null);
  const current = draft ?? value;
  useEffect(() => {
    setDraft(null);
  }, [value]);
  const save = () => {
    const trimmed = current.trim();
    if (!trimmed) return;
    onSave(trimmed);
  };
  return (
    <div className="stt-field">
      <div className="stt-row-title">{title}</div>
      <div className="stt-row-detail">{detail}</div>
      <div className="stt-field-line">
        <input className="stt-input" placeholder={placeholder} value={current} onInput={(event) => setDraft((event.currentTarget as HTMLInputElement).value)} onKeyDown={(event) => { if (event.key === "Enter") save(); }} />
        <Button onClick={save}>保存</Button>
      </div>
    </div>
  );
}

const CONFIG_SECTIONS: Array<[string, string]> = [["catalog", "入库来源"], ["manifest", "清单请求码"], ["ticket", "票据"], ["cloud", "云存档"], ["inject", "游戏注入"], ["log", "日志"]];

export function ConfigPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const [section, setSection] = useState("catalog");
  const bodyRef = useRef<HTMLDivElement>(null);
  const pinRef = useRef(0);
  const timerRef = useRef(0);
  const [catalogDraft, setCatalogDraft] = useState<string | null>(null);
  const catalogDraftValue = catalogDraft ?? snapshot.catalog_url_template;
  const [catalogError, setCatalogError] = useState("");
  const [catalogBusy, setCatalogBusy] = useState(false);
  const [catalogPending, setCatalogPending] = useState<string | null>(null);
  useEffect(() => {
    if (!catalogPending) return;
    if (snapshot.note.startsWith("失败")) {
      setCatalogBusy(false);
      setCatalogPending(null);
    } else if (snapshot.catalog_url_template === catalogPending) {
      setCatalogBusy(false);
      setCatalogPending(null);
      setCatalogDraft(null);
    }
  }, [catalogPending, snapshot.catalog_url_template, snapshot.note]);
  const saveCatalog = () => {
    const value = catalogDraftValue.trim();
    if (!/^https?:\/\//.test(value) || value.split("{app_id}").length !== 2) {
      setCatalogError("请填 http(s) 地址并保留 {app_id}");
      return;
    }
    setCatalogError("");
    setCatalogBusy(true);
    setCatalogPending(value);
    emitIntent({ kind: "set_catalog_url_template", value });
  };
  const jump = (index: number) => {
    const root = bodyRef.current;
    const el = root && (root.children[index] as HTMLElement | undefined);
    if (!root || !el) return;
    setSection(CONFIG_SECTIONS[index][0]);
    const top = Math.min(el.offsetTop, root.scrollHeight - root.clientHeight);
    if (Math.abs(root.scrollTop - top) < 1) return;
    pinRef.current = 1;
    clearTimeout(timerRef.current);
    timerRef.current = setTimeout(() => { pinRef.current = 0; }, 1500);
    root.scrollTo({ top, behavior: "smooth" });
  };
  const track = (event: Event) => {
    if (pinRef.current) return;
    const root = event.currentTarget as HTMLDivElement;
    const kids = root.children;
    let index = 0;
    for (let i = 0; i < kids.length; i += 1) {
      if ((kids[i] as HTMLElement).offsetTop <= root.scrollTop + 24) index = i;
    }
    if (root.scrollTop + root.clientHeight >= root.scrollHeight - 2) index = kids.length - 1;
    setSection(CONFIG_SECTIONS[index][0]);
  };
  return (
    <div className="stt-config">
      <nav className="stt-config-nav" aria-label="配置">
        {CONFIG_SECTIONS.map(([id, label], index) => (
          <button key={id} type="button" className={`stt-config-tab${section === id ? " stt-config-tab-on" : ""}`} aria-current={section === id ? "true" : undefined} onClick={() => jump(index)}>{label}</button>
        ))}
      </nav>
      <div className="stt-config-body" ref={bodyRef} onScroll={track} onWheel={() => { pinRef.current = 0; }}>
        {CONFIG_SECTIONS.map(([id, label]) => (
          <section key={id} className="stt-config-section">
            <h2 className="stt-config-heading">{label}</h2>
              {id === "catalog" ? (
                <>
                  <FormRow
                    title="来源方式"
                    detail={snapshot.catalog_status}
                    control={<Segmented label="来源方式" values={snapshot.catalog_modes} current={snapshot.catalog_mode} labels={CATALOG_LABELS} onChange={(value) => emitIntent({ kind: "set_catalog_mode", value })} />}
                  />
                  {snapshot.catalog_mode === "custom_http" ? (
                    <div className="stt-subrow">
                      <div className="stt-row-title">自定义接口地址</div>
                      <div className="stt-row-detail">带 {"{app_id}"} 的 http(s) 地址</div>
                      {catalogError ? <div className="stt-field-error" id="catalog-url-error">{catalogError}</div> : null}
                      <div className="stt-field-line">
                        <input
                          className={`stt-input${catalogError ? " stt-input-error" : ""}`}
                          aria-invalid={catalogError ? "true" : undefined}
                          aria-describedby={catalogError ? "catalog-url-error" : undefined}
                          placeholder="https://catalog.example/v1/{app_id}"
                          value={catalogDraftValue}
                          onInput={(event) => { setCatalogBusy(false); setCatalogPending(null); setCatalogError(""); setCatalogDraft((event.currentTarget as HTMLInputElement).value); }}
                          onKeyDown={(event) => { if (event.key === "Enter") saveCatalog(); }}
                        />
                        <Button disabled={catalogBusy} onClick={saveCatalog}>{catalogBusy ? "保存中" : "保存 URL"}</Button>
                      </div>
                    </div>
                  ) : null}
                </>
              ) : null}
              {id === "manifest" ? (
                <FormRow
                  title="请求码来源"
                  detail="下载时向该服务请求清单码"
                  control={<Segmented label="请求码来源" values={snapshot.manifest_sources} current={snapshot.manifest_url} labels={MANIFEST_LABELS} onChange={(value) => emitIntent({ kind: "set_manifest_url", value })} />}
                />
              ) : null}
              {id === "ticket" ? (
                <FormRow
                  title="IPC 票据 forge"
                  detail="改写所有权票让假入库启动通过; 仅记录只打日志; 重启 Steam 生效"
                  control={<Segmented label="IPC 票据 forge 模式" values={snapshot.ipc_forge_modes} current={snapshot.ipc_forge_mode} labels={IPC_FORGE_LABELS} onChange={(value) => emitIntent({ kind: "set_ipc_forge_mode", value })} />}
                />
              ) : null}
              {id === "cloud" ? (
                <>
                  <FormRow
                    title="存储后端"
                    detail="本地目录加回环 HTTP; Steam 760 写入账号云存储, 与截图共用配额"
                    control={<Segmented label="存储后端" values={snapshot.cloud_modes} current={snapshot.cloud_mode} labels={CLOUD_MODE_LABELS} onChange={(value) => emitIntent({ kind: "set_cloud_mode", value })} />}
                  />
                  {snapshot.cloud_mode === "local" ? (
                    <PathField title="仓库目录" detail="相对 Steam, 留空用 steamtools/cloud" value={snapshot.cloud_root} placeholder="steamtools/cloud" onSave={(value) => emitIntent({ kind: "set_cloud_root", value })} />
                  ) : null}
                </>
              ) : null}
              {id === "inject" ? (
                <>
                  <PathField title="注入库 x64" detail="64 位游戏 DLL 路径" value={snapshot.inject_library_x64} placeholder="mods/x64.dll" onSave={(value) => emitIntent({ kind: "set_inject_library_x64", value })} />
                  <PathField title="注入库 x86" detail="32 位游戏 DLL 路径" value={snapshot.inject_library_x86} placeholder="mods/x86.dll" onSave={(value) => emitIntent({ kind: "set_inject_library_x86", value })} />
                </>
              ) : null}
              {id === "log" ? (
                <FormRow
                  title="日志级别"
                  detail="越靠前越详细"
                  control={<Segmented label="日志级别" values={snapshot.log_levels} current={snapshot.log_level} onChange={(value) => emitIntent({ kind: "set_log_level", value })} />}
                />
              ) : null}
          </section>
        ))}
      </div>
    </div>
  );
}

function capsuleUrl(appId: number): string {
  // 本地没有缓存时的回退: Steam 商店页已经在用的官方素材地址.
  return `https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/${appId}/capsule_616x353.jpg`;
}

const REFRESH_ICON = "M21 12a9 9 0 1 1-2.64-6.36M21 3v6h-6";
const TRASH_ICON = "M3 6h18M8 6V4h8v2m1 0-1 14H8L7 6m4 4v6m4-6v6";
const GAMEPAD_ICON = "M6.5 8.5h11a3.5 3.5 0 013.4 4.3l-.7 3.4a2 2 0 01-3.5.9l-1.3-1.6H8.6l-1.3 1.6a2 2 0 01-3.5-.9l-.7-3.4a3.5 3.5 0 013.4-4.3z";

export function AppsPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const [busy, setBusy] = useState<Record<string, string>>({});
  const [confirming, setConfirming] = useState<number | null>(null);
  const [artStage, setArtStage] = useState<Record<string, number>>({});
  const [query, setQuery] = useState("");
  const managedKey = snapshot.managed.join(",");
  const nameKey = snapshot.managed.map((id) => `${id}:${snapshot.managed_names[String(id)] || ""}`).join(",");
  const names = useMemo(() => new Map(snapshot.managed.map((id) => [id, snapshot.managed_names[String(id)] || appNameFromSteamDom(id)])), [managedKey, nameKey, snapshot.note]);
  useEffect(() => {
    if (snapshot.note.startsWith("正在")) return;
    setBusy({});
    setConfirming(null);
  }, [managedKey, snapshot.note]);
  const missingCount = snapshot.managed.reduce((n, id) => n + ((snapshot.managed_missing_dlc[String(id)] || 0) > 0 ? 1 : 0), 0);
  const keyword = query.trim().toLowerCase();
  const filtered = useMemo(() => {
    if (!keyword) return snapshot.managed;
    return snapshot.managed.filter((id) => {
      const name = (names.get(id) || `Steam 应用 ${id}`).toLowerCase();
      return name.includes(keyword) || String(id).includes(keyword);
    });
  }, [managedKey, nameKey, keyword]);
  if (!snapshot.managed.length) {
    return <EmptyState title="还没有添加游戏" detail="在 Steam 商店详情页点「添加入库」, 游戏会出现在这里" />;
  }
  return (
    <>
      <div className="stt-apps-bar">
        <div className="stt-apps-summary">
          <span>共 {snapshot.managed.length} 个游戏</span>
          {missingCount > 0 ? <span className="stt-apps-warn">{missingCount} 个缺 DLC</span> : null}
        </div>
        <div className="stt-search-wrap">
          <span className="stt-search-icon" aria-hidden="true">
            <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><circle cx="7" cy="7" r="4.5" /><path d="M10.5 10.5L14 14" /></svg>
          </span>
          <input className="stt-search" type="text" placeholder="搜索名称或 AppID…" value={query} onInput={(event) => setQuery((event.currentTarget as HTMLInputElement).value)} />
        </div>
      </div>
      {filtered.length === 0 ? (
        <EmptyState title="没有匹配的游戏" detail="换个关键词试试" />
      ) : (
        <div className="stt-card-grid">
          {filtered.map((id) => {
            const missingDlc = snapshot.managed_missing_dlc[String(id)] || 0;
            const name = names.get(id) || `Steam 应用 ${id}`;
            const localArt = snapshot.managed_capsules[String(id)] || "";
            const stage = artStage[String(id)] || 0;
            const artSrc = localArt || (stage === 0 ? capsuleUrl(id) : "");
            const failArt = () => setArtStage((old) => ({ ...old, [String(id)]: 1 }));
            return (
              <div key={id} className={`stt-card${confirming === id ? " stt-card-confirm" : ""}`}>
                <div className="stt-card-art-wrap">
                  {artSrc ? (
                    <img className="stt-card-art" src={artSrc} alt="" onError={failArt} />
                  ) : (
                    <div className="stt-card-art stt-card-art-empty" aria-hidden="true">
                      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d={GAMEPAD_ICON} /><path d="M7.5 11v3M6 12.5h3M15.5 11.5h.01M17.5 13.5h.01" /></svg>
                    </div>
                  )}
                </div>
                <div className="stt-card-body">
                  <div className="stt-card-title" title={name}>{name}</div>
                  <div className="stt-card-meta">
                    <span>AppID {id}</span>
                    {missingDlc > 0 ? <span className="stt-card-badge">{missingDlc} 个 DLC 待补</span> : null}
                  </div>
                  <div className="stt-card-actions">
                    {confirming === id ? (
                      <>
                        <Button onClick={() => setConfirming(null)}>取消</Button>
                        <Button danger disabled={busy[id] === "remove"} onClick={() => { setBusy((old) => ({ ...old, [id]: "remove" })); emitIntent({ kind: "remove_app", app_id: id }); }}>{busy[id] === "remove" ? "移除中" : "确认移除"}</Button>
                      </>
                    ) : (
                      <>
                        {missingDlc > 0 ? <Button primary disabled={busy[id] === "dlc"} onClick={() => { setBusy((old) => ({ ...old, [id]: "dlc" })); emitIntent({ kind: "complete_dlc", app_id: id }); }}>{busy[id] === "dlc" ? "补全中…" : `补全 DLC (${missingDlc})`}</Button> : null}
                        <span className="stt-card-spacer" />
                        <button type="button" className={`stt-icon-button${busy[id] === "refresh" ? " stt-icon-busy" : ""}`} title="刷新清单" aria-label={`刷新 ${name} 的清单`} disabled={busy[id] === "refresh"} onClick={() => { setBusy((old) => ({ ...old, [id]: "refresh" })); emitIntent({ kind: "refresh_app", app_id: id }); }}>
                          <svg className="stt-icon-button-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d={REFRESH_ICON} /></svg>
                          {busy[id] === "refresh" ? <span>刷新中</span> : null}
                        </button>
                        <button type="button" className="stt-icon-button stt-icon-button-danger" title="移除" aria-label={`移除 ${name}`} onClick={() => setConfirming(id)}>
                          <svg className="stt-icon-button-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d={TRASH_ICON} /></svg>
                        </button>
                      </>
                    )}
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </>
  );
}

async function readLuaFiles(fileList: FileList | File[]): Promise<Array<{ name: string; body: string }>> {
  const files = Array.from(fileList as ArrayLike<File>);
  const out: Array<{ name: string; body: string }> = [];
  for (const file of files) {
    const name = String(file.name || "");
    if (!/\.lua$/i.test(name)) continue;
    if (file.size > 2 * 1024 * 1024) continue;
    // CEF 上 File.text() 偶发不可用, 回退 FileReader.
    let body = "";
    try {
      if (typeof file.text === "function") body = await file.text();
      else {
        body = await new Promise<string>((resolve, reject) => {
          const reader = new FileReader();
          reader.onload = () => resolve(String(reader.result || ""));
          reader.onerror = () => reject(reader.error || new Error("read failed"));
          reader.readAsText(file);
        });
      }
    } catch {
      continue;
    }
    if (!body.trim()) continue;
    out.push({ name, body });
    if (out.length >= 16) break;
  }
  return out;
}

const PACKAGE_CHUNK_BYTES = 512 * 1024;
const PACKAGE_MAX_BYTES = 256 * 1024 * 1024;
const PACKAGE_CHUNK_INTERVAL_MS = 700;

async function readFileArrayBuffer(file: File): Promise<ArrayBuffer> {
  if (typeof file.arrayBuffer === "function") return file.arrayBuffer();
  return new Promise<ArrayBuffer>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as ArrayBuffer);
    reader.onerror = () => reject(reader.error || new Error("read failed"));
    reader.readAsArrayBuffer(file);
  });
}

function base64FromBytes(bytes: Uint8Array): string {
  let binary = "";
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    const part = bytes.subarray(i, Math.min(bytes.length, i + step));
    binary += String.fromCharCode.apply(null, Array.from(part));
  }
  return btoa(binary);
}

/** CEF / 某些拖源只给 items 不给 files; 文件夹则走 webkit entry. */
async function filesFromDataTransfer(dt: DataTransfer | null | undefined): Promise<File[]> {
  if (!dt) return [];
  const out: File[] = [];
  const pushFile = (file: File | null | undefined) => {
    if (!file) return;
    if (out.some((f) => f.name === file.name && f.size === file.size)) return;
    out.push(file);
  };

  if (dt.items && dt.items.length) {
    const entries: Array<any> = [];
    for (let i = 0; i < dt.items.length; i += 1) {
      const item = dt.items[i];
      if (!item) continue;
      const entry = typeof item.webkitGetAsEntry === "function" ? item.webkitGetAsEntry() : null;
      if (entry) entries.push(entry);
      else if (item.kind === "file") pushFile(item.getAsFile());
    }
    if (entries.length) {
      const stack = entries.slice();
      while (stack.length && out.length < 64) {
        const entry = stack.pop();
        if (!entry) continue;
        if (entry.isFile) {
          const file: File | null = await new Promise((resolve) => {
            try {
              entry.file((f: File) => resolve(f), () => resolve(null));
            } catch {
              resolve(null);
            }
          });
          pushFile(file);
        } else if (entry.isDirectory && typeof entry.createReader === "function") {
          const reader = entry.createReader();
          const kids: any[] = await new Promise((resolve) => {
            const acc: any[] = [];
            const pump = () => {
              try {
                reader.readEntries(
                  (batch: any[]) => {
                    if (!batch || !batch.length) resolve(acc);
                    else {
                      acc.push(...batch);
                      pump();
                    }
                  },
                  () => resolve(acc),
                );
              } catch {
                resolve(acc);
              }
            };
            pump();
          });
          for (const kid of kids) stack.push(kid);
        }
      }
    }
  }

  if (!out.length && dt.files && dt.files.length) {
    for (let i = 0; i < dt.files.length; i += 1) pushFile(dt.files.item(i));
  }
  return out;
}

function allowDrop(event: any, enabled: boolean): void {
  // 必须 preventDefault + dropEffect=copy, 否则 CEF/Chromium 显示禁止光标且不触发 drop.
  try { event.preventDefault(); } catch { /* ignore */ }
  try { event.stopPropagation(); } catch { /* ignore */ }
  try {
    const dt = event.dataTransfer;
    if (dt) {
      dt.dropEffect = enabled ? "copy" : "none";
    }
  } catch {
    // ignore
  }
}

export function LuaPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const [importBusy, setImportBusy] = useState(false);
  const [dragOver, setDragOver] = useState(false);
  const [localNote, setLocalNote] = useState("");
  const dropEnabled = snapshot.tools.some((tool) => tool.id === "lua_drop" && tool.enabled);
  // CEF 上 OS 文件拖入常被 document 默认行为拦掉; 面板打开时在捕获阶段放行.
  useEffect(() => {
    if (!dropEnabled || typeof document === "undefined") return;
    const onDragOver = (event: Event) => {
      const e = event as any;
      try {
        const t = e.target as Element | null;
        if (!t || typeof t.closest !== "function" || !t.closest("#stt-panel")) return;
        e.preventDefault();
        if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
      } catch {
        // ignore
      }
    };
    const onDrop = (event: Event) => {
      const e = event as any;
      try {
        const t = e.target as Element | null;
        if (!t || typeof t.closest !== "function" || !t.closest(".stt-dropzone")) return;
        e.preventDefault();
      } catch {
        // ignore
      }
    };
    document.addEventListener("dragover", onDragOver, true);
    document.addEventListener("drop", onDrop, true);
    return () => {
      document.removeEventListener("dragover", onDragOver, true);
      document.removeEventListener("drop", onDrop, true);
    };
  }, [dropEnabled]);
  useEffect(() => {
    if (importBusy && (snapshot.note.startsWith("已导入") || snapshot.note.startsWith("失败") || snapshot.note.startsWith("正在导入"))) {
      if (!snapshot.note.startsWith("正在导入")) setImportBusy(false);
      setLocalNote("");
    }
  }, [importBusy, snapshot.note]);
  const uploadPackage = async (file: File) => {
    if (file.size <= 0) {
      setImportBusy(false);
      setLocalNote("清单包为空");
      return;
    }
    if (file.size > PACKAGE_MAX_BYTES) {
      setImportBusy(false);
      setLocalNote("清单包过大 (最多 256 MB)");
      return;
    }
    let bytes: Uint8Array;
    try {
      bytes = new Uint8Array(await readFileArrayBuffer(file));
    } catch {
      setImportBusy(false);
      setLocalNote("读取清单包失败, 请重试");
      return;
    }
    const total = Math.max(1, Math.ceil(bytes.length / PACKAGE_CHUNK_BYTES));
    const uploadId = `pkg_${Date.now()}_${Math.floor(Math.random() * 1e9)}`;
    for (let index = 0; index < total; index += 1) {
      const chunk = bytes.subarray(
        index * PACKAGE_CHUNK_BYTES,
        Math.min(bytes.length, (index + 1) * PACKAGE_CHUNK_BYTES),
      );
      const data = base64FromBytes(chunk);
      emitIntent({
        kind: "import_package_chunk",
        upload_id: uploadId,
        name: file.name,
        index,
        total,
        total_bytes: bytes.length,
        data,
      });
      setLocalNote(`正在上传清单包 ${index + 1}/${total}…`);
      if (index + 1 < total) {
        await new Promise((resolve) => setTimeout(resolve, PACKAGE_CHUNK_INTERVAL_MS));
      }
    }
    setLocalNote(`正在导入清单包 ${file.name}…`);
  };
  const importFiles = async (list: FileList | File[] | null, source: "drop" | "picker") => {
    if (!dropEnabled) {
      setLocalNote("拖放导入已关闭, 请到「工具」页打开");
      return;
    }
    if (importBusy) return;
    setImportBusy(true);
    setLocalNote(source === "drop" ? "正在读取拖入的文件…" : "正在读取所选文件…");
    try {
      const all = Array.from(list || []);
      const zips = all.filter((file) => /\.zip$/i.test(String(file.name || "")));
      if (zips.length > 1) {
        setImportBusy(false);
        setLocalNote("一次只能导入一个清单包");
        return;
      }
      if (zips.length === 1) {
        await uploadPackage(zips[0]);
        return;
      }
      const files = await readLuaFiles(all);
      if (!files.length) {
        setImportBusy(false);
        setLocalNote(
          source === "drop"
            ? "没有识别到 .lua 或清单包 .zip（CEF 若仍禁止拖入请点「选择文件」）"
            : "没有识别到 .lua 或 .zip 文件",
        );
        return;
      }
      setLocalNote(`正在导入 ${files.length} 个 lua…`);
      emitIntent({ kind: "import_lua", files });
    } catch {
      setImportBusy(false);
      setLocalNote("读取文件失败, 请重试或改用「选择文件」");
    }
  };
  return (
    <div className="stt-lua-page">
      <div
        className={`stt-dropzone${dragOver ? " stt-dropzone-active" : ""}${!dropEnabled ? " stt-dropzone-off" : ""}${importBusy ? " stt-dropzone-busy" : ""}`}
        onDragEnter={(event) => { allowDrop(event, dropEnabled); if (dropEnabled) setDragOver(true); }}
        onDragOver={(event) => { allowDrop(event, dropEnabled); if (dropEnabled) setDragOver(true); }}
        onDragLeave={(event) => {
          // 只在真正离开容器时取消高亮, 避免子节点抖动.
          const next = (event as any).relatedTarget as Node | null;
          if (next && (event.currentTarget as HTMLElement).contains(next)) return;
          setDragOver(false);
        }}
        onDrop={(event) => {
          allowDrop(event, dropEnabled);
          setDragOver(false);
          if (!dropEnabled) {
            setLocalNote("拖放导入已关闭, 请到「工具」页打开");
            return;
          }
          // DataTransfer 在 drop 回调返回后会失效; 必须同步摘 File,
          // 目录 entry 的异步读取尽量在同一 tick 启动.
          const dt = event.dataTransfer;
          const syncFiles: File[] = [];
          if (dt?.files) {
            for (let i = 0; i < dt.files.length; i += 1) {
              const f = dt.files.item(i);
              if (f) syncFiles.push(f);
            }
          }
          void (async () => {
            let files = syncFiles;
            if (!files.length) {
              try {
                files = await filesFromDataTransfer(dt);
              } catch {
                files = [];
              }
            }
            await importFiles(files, "drop");
          })();
        }}
      >
        <div className="stt-dropzone-icon" aria-hidden="true">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
            <path d="M12 4v11m0 0-4-4m4 4 4-4" />
            <path d="M4.5 17.5V19a2 2 0 0 0 2 2h11a2 2 0 0 0 2-2v-1.5" />
          </svg>
        </div>
        <div className="stt-dropzone-title">{importBusy ? "正在导入…" : dragOver ? "松开即可导入" : dropEnabled ? "拖入 .lua / .zip 清单包" : "拖放导入已关闭"}</div>
        <div className="stt-dropzone-detail">{dropEnabled ? "支持多个文件与文件夹" : "在「工具」页打开「拖放导入」后可用"}</div>
        {localNote ? <div className="stt-dropzone-local">{localNote}</div> : null}
        {dropEnabled ? (
          <label
            className="stt-dropzone-pick"
            tabIndex={0}
            onKeyDown={(event) => {
              if (event.key !== "Enter" && event.key !== " ") return;
              event.preventDefault();
              const input = event.currentTarget.querySelector("input") as HTMLInputElement | null;
              if (input) input.click();
            }}
          >
            <input type="file" accept=".lua,.zip,text/plain,text/*" multiple disabled={importBusy} onChange={(event) => { void importFiles(event.currentTarget.files, "picker"); event.currentTarget.value = ""; }} />
            {importBusy ? "导入中" : "选择文件"}
          </label>
        ) : null}
      </div>
    </div>
  );
}

export function StatusPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const enabled = snapshot.tools.filter((tool) => tool.enabled).length;
  const connected = Boolean(snapshot.channel);
  return (
    <div className="stt-status-page">
      <div className="stt-in">
        <div className="stt-in-r">
          <span className="stt-in-t">连接状态</span>
          <span className="stt-in-x">
            <span className={`stt-in-dot${connected ? " stt-in-on" : ""}`} />
            {connected ? "已连接" : "等待连接"}
            <span className="stt-in-sub"> · {connected ? channelLabel(snapshot.channel) : "SteamTools 与客户端界面之间的连接"}</span>
          </span>
          <span className="stt-in-v">v{snapshot.version || "?"}</span>
        </div>
        <div className="stt-in-r"><span className="stt-in-t">已管理应用</span><span className="stt-in-x"><b>{snapshot.owned_count}</b></span></div>
        <div className="stt-in-r"><span className="stt-in-t">已启用工具</span><span className="stt-in-x"><b>{enabled}</b> / {snapshot.tools.length}</span></div>
        <div className="stt-in-r"><span className="stt-in-t">自动更新</span><span className="stt-in-x">{snapshot.update_status || "检查中"}</span></div>
      </div>
      <div className="stt-in stt-ab">
        {snapshot.about.map(([label, text]) => (
          <div key={label} className="stt-in-r">
            <span className="stt-in-t">{label}</span>
            <span className="stt-in-x">{text}</span>
          </div>
        ))}
      </div>
    </div>
  );
}

const CONNECT_PHASE_LABELS: Record<string, string> = { idle: "空闲", creating: "创建中", joining: "加入中", joined: "已进入", leaving: "离开中", failed: "失败" };

const CONNECT_MODE_LABELS: Record<string, string> = { tcp: "TCP 转发", tun: "TUN 组网" };

const initialOf = (name: string) => (name.trim().slice(0, 1) || "?").toUpperCase();

const connectModeSummary = (mode: string, bind: number, local: number) => mode === "tun"
  ? TUN_PERMISSION
  : `游戏里连 127.0.0.1:${bind}, 转发到房主电脑的 ${local} 端口; 只支持 TCP, 不用装虚拟网卡.`;

export function ConnectPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const c = snapshot.connect;
  const [roomDraft, setRoomDraft] = useState(c.room_name);
  const [bindDraft, setBindDraft] = useState(String(c.bind_port));
  const [localDraft, setLocalDraft] = useState(String(c.local_port));
  const [chatDraft, setChatDraft] = useState("");
  const [joinDraft, setJoinDraft] = useState("");
  const [tipsOpen, setTipsOpen] = useState(false);
  const chatListRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => { setRoomDraft(c.room_name); }, [c.room_name]);
  useEffect(() => { setBindDraft(String(c.bind_port)); }, [c.bind_port]);
  useEffect(() => { setLocalDraft(String(c.local_port)); }, [c.local_port]);
  useEffect(() => {
    const list = chatListRef.current;
    if (list) list.scrollTop = list.scrollHeight;
  }, [c.chat.length]);
  useEffect(() => {
    if (!tipsOpen) return;
    const onKey = (event: KeyboardEvent) => { if (event.key === "Escape") setTipsOpen(false); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [tipsOpen]);
  const saveRoom = () => {
    const value = roomDraft.trim();
    if (value && value !== c.room_name) emitIntent({ kind: "set_connect_room_name", value });
  };
  const savePorts = () => {
    const bind = Number(bindDraft);
    const local = Number(localDraft);
    if (![bind, local].every((port) => Number.isInteger(port) && port > 0 && port < 65536)) {
      window.__STTUI?.infobar({ id: "stt-connect-port", tone: "warning", title: "端口无效", message: "请输入 1 到 65535 之间的整数." });
      return false;
    }
    if (bind !== c.bind_port) emitIntent({ kind: "set_connect_bind_port", port: bind });
    if (local !== c.local_port) emitIntent({ kind: "set_connect_local_port", port: local });
    return true;
  };
  const createRoom = () => {
    if (busy || (!tunMode && !savePorts())) return;
    saveRoom();
    emitIntent({ kind: "connect_create" });
  };
  const sendChat = () => {
    const value = chatDraft.trim();
    if (!value) return;
    emitIntent({ kind: "connect_send_chat", value });
    setChatDraft("");
  };
  const join = (id: string) => {
    const value = id.trim();
    if (busy) return;
    if (!/^\d+$/.test(value) || !Number(value)) {
      window.__STTUI?.infobar({ id: "stt-connect-join", tone: "warning", title: "请输入有效的房间号" });
      return;
    }
    emitIntent({ kind: "connect_join", value });
    setJoinDraft("");
  };
  const copyAddress = async (address: string) => {
    const id = "stt-connect-copy";
    try {
      await navigator.clipboard.writeText(address);
      window.__STTUI?.infobar({ id, tone: "success", title: "已复制联机地址", duration: 2000 });
    } catch {
      window.__STTUI?.infobar({ id, tone: "warning", title: "无法写入剪贴板", message: `请手动复制 ${address}` });
    }
  };
  const inRoom = Boolean(c.lobby_id);
  const activeMode = inRoom && c.effective_mode ? c.effective_mode : c.mode;
  const tunMode = activeMode === "tun";
  const modeName = CONNECT_MODE_LABELS[activeMode] ?? activeMode;
  const tunPeers = c.routes.filter((route) => !route.is_local).length;
  const modes = c.modes.length ? c.modes : ["tcp", "tun"];
  const routeBySteam = new Map(c.routes.map((route) => [route.steam_id, route]));
  const memberIds = new Set(c.members.map((member) => member.steam_id));
  const extraRoutes = tunMode ? c.routes.filter((route) => !route.is_local && !memberIds.has(route.steam_id)) : [];
  const hostMember = c.members.find((member) => member.steam_id === c.host_id);
  const hostName = hostMember?.name || c.host_id || "未知";
  const guideSteps = tunMode
    ? [
        "双方正常启动 Steam, 选择 TUN 组网并启用联机. Windows 可能会请求授权.",
        "房主创建房间, 朋友输入房间号加入, 等面板分配虚拟 IP.",
        "进游戏后直接连对方的虚拟 IP, 支持 TCP / UDP 和局域网广播.",
      ]
    : [
        `房主先开好游戏服务端 (默认端口 ${c.local_port}).`,
        "房主点「创建房间」, 朋友输入房间号或从公开列表加入.",
        `双方游戏里连 127.0.0.1:${c.bind_port} (房主也连这个地址).`,
      ];
  const steps = (
    <ol className="stt-ct-steps">
      {guideSteps.map((step, index) => (
        <li key={index}><span className="stt-ct-step-no">{index + 1}</span><span>{step}</span></li>
      ))}
    </ol>
  );
  const waiting = c.phase === "reconnecting";
  const stateText = !c.enabled ? "未启用" : waiting ? "等待联网" : c.error ? "联机异常" : c.active ? "已就绪" : "连接中";
  const stateClass = !c.enabled ? "" : c.error ? " stt-ct-dot-bad" : c.active && !waiting ? " stt-ct-dot-live" : " stt-ct-dot-warn";
  const connectAddress = tunMode ? (c.tun_ip || "协商中...") : `127.0.0.1:${c.bind_port}`;
  const busy = !c.active || waiting || c.phase === "creating" || c.phase === "joining";

  return (
    <div className="stt-connect">
      {tipsOpen ? <button type="button" className="stt-ct-tips-mask" tabIndex={-1} aria-label="关闭说明" onClick={() => setTipsOpen(false)} /> : null}
      <section className="stt-config-section stt-ct-section">
        <div className="stt-config-heading stt-ct-heading">
          <span className="stt-ct-heading-left">
            <span>联机组网</span>
            <span className="stt-ct-tips">
              <button type="button" className={`stt-ct-info-btn${tipsOpen ? " stt-ct-info-on" : ""}`} aria-label="用法与模式说明" aria-expanded={tipsOpen} onClick={() => setTipsOpen(!tipsOpen)}>
                <Icon path="M12 3a9 9 0 100 18 9 9 0 000-18zM12 11v5m0-8v.01" />
              </button>
              {tipsOpen ? (
                <div className="stt-ct-tips-pop" role="dialog" aria-label="模式说明与用法">
                  <div className="stt-ct-tips-head">
                    <span>怎么用 {modeName}</span>
                    <button type="button" className="stt-ct-tips-close" aria-label="关闭说明" onClick={() => setTipsOpen(false)}><Icon path="M6 6l12 12M18 6L6 18" /></button>
                  </div>
                  {steps}
                  <p className="stt-ct-tips-note">{connectModeSummary(activeMode, c.bind_port, c.local_port)}</p>
                  <p className="stt-ct-tips-warn">公开房间使用 Steam 测试 AppID 480, 有封号风险, 建议用小号.</p>
                </div>
              ) : null}
            </span>
          </span>
          <span className="stt-ct-heading-right">
            <span className="stt-ct-state"><i className={`stt-ct-dot${stateClass}`} />{stateText}{!inRoom && c.enabled && c.active ? ` · ${modeName}` : ""}</span>
            {c.enabled ? <Toggle checked={c.enabled} label="关闭联机工具" onChange={() => emitIntent({ kind: "set_tool", id: "connect", on: false })} /> : null}
          </span>
        </div>
        <FormRow
          title="组网方式"
          detail={connectModeSummary(activeMode, c.bind_port, c.local_port)}
          control={inRoom ? <span className="stt-ct-mode-lock">{modeName}</span> : <Segmented values={modes} current={c.mode} labels={CONNECT_MODE_LABELS} label="组网方式" onChange={(value) => emitIntent({ kind: "set_connect_mode", value })} />}
        />
      </section>

      {!c.enabled ? (
        <section className="stt-config-section stt-ct-section stt-ct-off-card">
          <h3 className="stt-config-heading">怎么联机 <span className="stt-ct-heading-meta">流量走 Steam 点对点通道, 不需要公网 IP</span></h3>
          <div className="stt-ct-guide">
            <ol className="stt-ct-steps stt-ct-guide-steps">
              {(tunMode
                ? [
                    "双方正常启动 Steam 并启用联机. 若 Windows 请求授权, 请核对程序名称和路径.",
                    "房主创建房间后把房间号发给朋友, 也可以在公开列表中显示房间.",
                    "朋友进房后, 双方游戏里直接填对方右侧的虚拟 IP, 支持 UDP 和局域网搜索.",
                  ]
                : [
                    "房主先把游戏服务端开起来 (默认游戏端口 25565).",
                    "房主开启联机工具并点「创建房间」, 把房间号发给朋友.",
                    `朋友输入房间号加入, 双方在游戏里都连 127.0.0.1:${c.bind_port} (房主也连这个地址).`,
                  ]).map((step, index) => (
                <li key={index}><span className="stt-ct-step-no">{index + 1}</span><span>{step}</span></li>
              ))}
            </ol>
            <div className="stt-ct-route-diagram" aria-label="连接路径">
              {tunMode ? (
                <>
                  <div className="stt-ct-route-node"><span>你的游戏</span><b>10.x.x.x</b></div>
                  <div className="stt-ct-route-link">Steam P2P</div>
                  <div className="stt-ct-route-node"><span>朋友的游戏</span><b>10.x.x.x</b></div>
                </>
              ) : (
                <>
                  <div className="stt-ct-route-node"><span>游戏里连</span><b>127.0.0.1:{c.bind_port}</b></div>
                  <div className="stt-ct-route-link">Steam P2P 转发</div>
                  <div className="stt-ct-route-node"><span>房主电脑端口</span><b>{c.local_port}</b></div>
                </>
              )}
            </div>
          </div>
          <div className="stt-ct-col-foot stt-ct-off-foot">
            <span>公开房间使用测试 AppID 480, 有封号风险, 建议用小号.{tunMode ? " 仅联机助手申请管理员权限." : " TUN 组网支持 UDP, 需授权配置虚拟网卡."}</span>
            <Button primary onClick={() => emitIntent({ kind: "set_tool", id: "connect", on: true })}>启用联机工具</Button>
          </div>
        </section>
      ) : inRoom ? (
        <>
          <section className="stt-config-section stt-ct-section stt-ct-address-sec">
            <div className="stt-ct-address-row">
              <div className="stt-ct-address-main">
                <div className="stt-row-title">{tunMode ? "本机虚拟 IP (朋友连这个地址)" : "游戏里连这个地址"}</div>
                <div className="stt-ct-address-value">{connectAddress}</div>
                <div className="stt-row-detail">
                  {tunMode
                    ? `${c.tun_device ? `网卡 ${c.tun_device}` : "等待虚拟网卡"} · 已互通 ${tunPeers} 人`
                    : `转发到房主电脑的 ${c.local_port} 端口 · ${c.listening ? "房间端口已开启" : "等待房间端口开启"}`}
                  {` · 房间 ${c.lobby_id}`}
                </div>
              </div>
              <div className="stt-ct-address-actions">
                <Button disabled={!c.tun_ip && tunMode} onClick={() => copyAddress(connectAddress)}>复制地址</Button>
                <Button danger onClick={() => emitIntent({ kind: "connect_leave" })}>离开房间</Button>
              </div>
            </div>
          </section>
          <div className="stt-ct-room-body">
            <section className="stt-config-section stt-ct-section stt-ct-col">
              <h3 className="stt-config-heading">房间成员 <span className="stt-ct-heading-meta">{c.members.length} 人 · {c.is_host ? "我是房主" : `房主 ${hostName}`}</span></h3>
              <div className="stt-ct-member-list">
                {c.members.map((member) => {
                  const route = routeBySteam.get(member.steam_id);
                  const ip = tunMode ? (member.steam_id === c.steam_id ? c.tun_ip || route?.ip || "" : route?.ip || "") : "";
                  return (
                    <div key={member.steam_id} className="stt-ct-member">
                      <span className={`stt-ct-avatar${member.steam_id === c.host_id ? " stt-ct-avatar-host" : ""}`}>{initialOf(member.name)}</span>
                      <div className="stt-ct-member-main">
                        <div className="stt-ct-member-name">
                          {member.name}
                          {member.steam_id === c.steam_id ? <span className="stt-ct-me">我</span> : null}
                        </div>
                        <div className="stt-ct-member-sub">{member.steam_id === c.host_id ? "房主" : "成员"}</div>
                      </div>
                      {tunMode ? <span className={`stt-ct-ip${ip ? "" : " stt-ct-ip-pending"}`}>{ip || "协商中"}</span> : null}
                    </div>
                  );
                })}
                {extraRoutes.map((route) => (
                  <div key={route.ip} className="stt-ct-member">
                    <span className="stt-ct-avatar">{initialOf(route.name)}</span>
                    <div className="stt-ct-member-main">
                      <div className="stt-ct-member-name">{route.name || "好友"}</div>
                      <div className="stt-ct-member-sub">已连通</div>
                    </div>
                    <span className="stt-ct-ip">{route.ip}</span>
                  </div>
                ))}
              </div>
              <div className="stt-ct-col-foot">
                {tunMode
                  ? "朋友进房后等他的虚拟 IP 出现, 游戏里直接填对方的 IP."
                  : `双方在游戏里都连 127.0.0.1:${c.bind_port} (当前活动连接 ${c.local_clients}).`}
              </div>
            </section>
            <section className="stt-config-section stt-ct-section stt-ct-col">
              <h3 className="stt-config-heading">房间聊天 <span className="stt-ct-heading-meta">{c.chat.length ? `${c.chat.length} 条` : CONNECT_PHASE_LABELS[c.phase] || c.phase}</span></h3>
              <div className="stt-ct-chat-list" ref={chatListRef}>
                {c.chat.length ? c.chat.map((entry, index) => (
                  <div key={`${index}-${entry.sender_id}`} className={`stt-ct-msg${entry.sender_id === c.steam_id ? " stt-ct-msg-self" : ""}`}>
                    {entry.sender_id === c.steam_id ? null : <span className="stt-ct-msg-who">{entry.sender_name}</span>}
                    <span className="stt-ct-msg-text">{entry.text}</span>
                  </div>
                )) : <div className="stt-ct-chat-empty">还没有消息, 打个招呼吧</div>}
              </div>
              <div className="stt-ct-chat-form">
                <input className="stt-input" placeholder="输入消息, 回车发送" value={chatDraft} onInput={(event) => setChatDraft((event.currentTarget as HTMLInputElement).value)} onKeyDown={(event) => { if (event.key === "Enter") sendChat(); }} />
                <Button primary onClick={sendChat}>发送</Button>
              </div>
            </section>
          </div>
        </>
      ) : (
        <div className="stt-ct-split">
          <section className="stt-config-section stt-ct-section stt-ct-col">
            <h3 className="stt-config-heading">创建房间</h3>
            <div className="stt-field">
              <div className="stt-row-title">房间名</div>
              <div className="stt-field-line">
                <input className="stt-input" placeholder="我的联机房间" value={roomDraft} onInput={(event) => setRoomDraft((event.currentTarget as HTMLInputElement).value)} onBlur={saveRoom} onKeyDown={(event) => { if (event.key === "Enter") (event.currentTarget as HTMLInputElement).blur(); }} />
              </div>
            </div>
            {tunMode ? (
              <div className="stt-row">
                <div className="stt-row-main">
                  <div className="stt-row-title">端口分配</div>
                  <div className="stt-row-detail">进房后自动分配虚拟 IP, 无需手动填端口</div>
                </div>
              </div>
            ) : (
              <div className="stt-field">
                <div className="stt-row-title">端口映射</div>
                <div className="stt-row-detail">房间端口 → 房主游戏端口 (朋友和你游戏里连房间端口)</div>
                <div className="stt-field-line stt-ct-port-line">
                  <input className="stt-input" aria-label="房间端口" placeholder="8888" value={bindDraft} onInput={(event) => setBindDraft((event.currentTarget as HTMLInputElement).value)} onBlur={savePorts} onKeyDown={(event) => { if (event.key === "Enter") (event.currentTarget as HTMLInputElement).blur(); }} />
                  <span className="stt-ct-arrow" aria-hidden="true">→</span>
                  <input className="stt-input" aria-label="转发端口" placeholder="25565" value={localDraft} onInput={(event) => setLocalDraft((event.currentTarget as HTMLInputElement).value)} onBlur={savePorts} onKeyDown={(event) => { if (event.key === "Enter") (event.currentTarget as HTMLInputElement).blur(); }} />
                </div>
              </div>
            )}
            <div className="stt-row stt-ct-publish-row">
              <div className="stt-row-main">
                <div className="stt-row-title">显示在公开列表</div>
                <div className="stt-row-detail">{c.publish ? "其他人可搜索到房间, 测试 AppID 480 有封号风险" : "仅从工具列表隐藏, 非好友仍可用房间号加入"}</div>
              </div>
              <div className="stt-row-control"><Toggle checked={c.publish} label="显示在公开列表" onChange={() => emitIntent({ kind: "set_connect_publish", on: !c.publish })} /></div>
            </div>
            <div className="stt-ct-col-foot stt-ct-create-foot">
              <span className="stt-ct-foot-hint">{c.active ? (tunMode ? "创建后把房间号发给朋友, 进房自动分配虚拟 IP" : `创建后把房间号发给朋友, 游戏里连 127.0.0.1:${c.bind_port}`) : "正在等待 Steam 网络就绪..."}</span>
              {waiting
                ? <Button onClick={() => emitIntent({ kind: "connect_leave" })}>取消建房</Button>
                : <Button primary disabled={busy} onClick={createRoom}>{c.phase === "creating" ? "创建中..." : "创建房间"}</Button>}
            </div>
          </section>

          <section className="stt-config-section stt-ct-section stt-ct-col">
            <h3 className="stt-config-heading">加入房间</h3>
            <div className="stt-ct-join-row">
              <input className="stt-input" placeholder="输入好友发来的房间号" value={joinDraft} onInput={(event) => setJoinDraft((event.currentTarget as HTMLInputElement).value)} onKeyDown={(event) => { if (event.key === "Enter") join(joinDraft); }} />
              <Button primary disabled={busy || !/^\d+$/.test(joinDraft.trim())} onClick={() => join(joinDraft)}>{c.phase === "joining" ? "加入中..." : "加入"}</Button>
            </div>
            <div className="stt-ct-listhead">
              <span>公开房间{c.lobbies.length ? <span className="stt-ct-heading-meta"> ({c.lobbies.length})</span> : null}</span>
              <Button className="stt-ct-refresh" onClick={() => emitIntent({ kind: "connect_refresh" })} disabled={!c.active || c.searching}>{c.searching ? "搜索中..." : "刷新列表"}</Button>
            </div>
            <div className="stt-ct-lobby-list">
              {c.lobbies.length ? c.lobbies.map((lobby) => (
                <div key={lobby.id} className="stt-ct-lobby">
                  <div className="stt-ct-lobby-main">
                    <div className="stt-ct-lobby-name">{lobby.name || `房间 ${lobby.id}`}</div>
                    <div className="stt-ct-lobby-sub">房主 {lobby.host_name || lobby.host_id} · {CONNECT_MODE_LABELS[lobby.mode] || lobby.mode} · {lobby.members} 人</div>
                  </div>
                  <Button disabled={busy} onClick={() => join(lobby.id)}>加入</Button>
                </div>
              )) : (
                <div className="stt-ct-lobby-empty">
                  <div className="stt-ct-lobby-empty-title">{c.searching ? "正在搜索公开房间..." : "还没有公开房间"}</div>
                  <div className="stt-ct-lobby-empty-sub">{c.searching ? "请稍等" : "可以让房主开启「显示在公开列表」, 或直接输入房间号加入"}</div>
                </div>
              )}
            </div>
          </section>
        </div>
      )}
    </div>
  );
}

export function PageBody({ page, snapshot }: { page: string; snapshot: ConfigSnapshot }) {
  if (page === "source") return <ConfigPage snapshot={snapshot} />;
  if (page === "apps") return <AppsPage snapshot={snapshot} />;
  if (page === "lua") return <LuaPage snapshot={snapshot} />;
  if (page === "connect") return <ConnectPage snapshot={snapshot} />;
  if (page === "status") return <StatusPage snapshot={snapshot} />;
  return <ToolsPage snapshot={snapshot} />;
}
