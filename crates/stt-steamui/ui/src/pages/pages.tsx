import { h } from "preact";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { ConfigIntent, ConfigSnapshot, emitIntent } from "../bridge";
import type { Page } from "../components/nav";
import { Button, EmptyState, FolderArt, FormRow, Icon, Segmented, Toggle } from "../components/ui";
import { ConnectPage, TUN_PERMISSION } from "./connect";
import { statusInfo } from "./status";

const CATALOG_LABELS: Record<string, string> = { disabled: "关闭", custom_http: "自定义接口", lua: "本地脚本", community: "社区多源", mock: "开发模式" };

const MANIFEST_LABELS: Record<string, string> = { "20770407": "20770407", manifestdex: "ManifestDeX", opensteamtool: "OpenSteamTool", steamrun: "SteamRun", wudrm: "WuDRM" };

const IPC_FORGE_LABELS: Record<string, string> = { off: "关闭", record: "仅记录", forge: "启用" };
const CLOUD_MODE_LABELS: Record<string, string> = { local: "本地仓库", steam760: "Steam 760 云" };

const TOOL_DESCRIPTIONS: Record<string, string> = {
  catalog_add: "商店页显示「添加入库」按钮",
  library_ux: "库中右键游戏追加「刷新清单 / 移除」",
  config_ui: "打开 SteamTools 设置面板",
  download_kit: "补齐清单、密钥与令牌; 库内可下载, 本身不加速也不代下载",
  store_accel: "优化商店页面访问",
  lua_drop: "在脚本目录页拖入 .lua 导入",
  connect: "Steam 联机组网 (TCP 端口转发 / TUN 虚拟网卡)",
};

function appLabel(node: HTMLElement): string | null {
  const clean = (value: string | null | undefined): string | null => {
    const text = (value || "").replace(/\s+/g, " ").trim();
    if (!text || /^\d+$/.test(text) || text.length > 90) return null;
    return text;
  };
  for (const attr of ["aria-label", "data-tooltip-text", "title", "alt"]) {
    const label = clean(node.getAttribute(attr));
    if (label) return label;
  }
  let current: HTMLElement | null = node;
  for (let depth = 0; current && depth < 7; depth += 1, current = current.parentElement) {
    const value = clean(current.textContent);
    if (value && !value.includes("刷新") && !value.includes("移除")) return value;
  }
  return null;
}

// 按来源优先级批量补名称. 已有名称时不查页面, 不读面板内的封面.
function appNames(snapshot: ConfigSnapshot) {
  const names = new Map<number, string>();
  const missing = new Set<number>();
  for (const id of snapshot.managed) {
    const name = snapshot.managed_names[id];
    if (name) names.set(id, name);
    else missing.add(id);
  }
  if (typeof document === "undefined") return names;
  const sources: [string, (el: HTMLElement) => string | null | undefined][] = [
    ["[data-appid]", el => el.getAttribute("data-appid")],
    ["[data-app-id]", el => el.getAttribute("data-app-id")],
    ['img[src*="/apps/"]', el => el.getAttribute("src")?.match(/\/apps\/(\d+)\//)?.[1]],
    ['a[href*="/app/"]', el => el.getAttribute("href")?.match(/\/app\/(\d+)\//)?.[1]]
  ];
  for (const [selector, read] of sources) {
    if (!missing.size) break;
    for (const node of Array.from(document.querySelectorAll<HTMLElement>(selector))) {
      const id = Number(read(node));
      if (!missing.has(id) || node.closest("#stt-panel")) continue;
      const name = appLabel(node);
      if (name) {
        names.set(id, name);
        missing.delete(id);
      }
    }
  }
  return names;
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

function toolCounts(snapshot: ConfigSnapshot) {
  const flags = [...snapshot.tools.map(tool => tool.enabled), ...FEATURE_SWITCHES.map(feature => feature.value(snapshot))];
  return { enabled: flags.filter(Boolean).length, total: flags.length };
}

export function ToolsSummary({ snapshot }: { snapshot: ConfigSnapshot }) {
  const { enabled, total } = toolCounts(snapshot);
  return (
    <div className="stt-tools-head">
      <span>已启用 <b>{enabled}</b> / {total}</span>
      <span className="stt-tools-meter" aria-hidden="true">
        {Array.from({ length: total }, (_, i) => <i key={i} className={i < enabled ? "stt-lit" : ""} />)}
      </span>
    </div>
  );
}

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
      {rows.map((row) => {
        const desired = pending[row.id];
        const isPending = desired !== undefined;
        const on = isPending ? desired : row.on;
        const state = isPending ? "保存中" : row.placeholder ? "开发中" : "";
        return (
          <div key={row.id} className={`stt-tool-row${on ? " stt-tool-on" : ""}`}>
            <span className="stt-icon-tile" data-tool={row.id}><Icon path={row.icon} /></span>
            <div className="stt-tool-main">
              <div className="stt-tool-name">{row.name}{state && <span role="status">{state}</span>}</div>
              <div className="stt-tool-detail">{row.detail}</div>
            </div>
            <Toggle checked={on} disabled={row.placeholder || isPending} label={`${row.placeholder ? "查看" : "切换"} ${row.name}`} onChange={() => {
              const next = !row.on;
              setPending((old) => ({ ...old, [row.id]: next }));
              row.toggle(next);
            }} />
          </div>
        );
      })}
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
    root.scrollTo({ top, behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });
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

// 卡片等高, 用上下留白保持滚动条长度. 额外保留几行供滚轮和键盘导航.
function useCardWindow(count: number, keyword: string) {
  const grid = useRef<HTMLDivElement>(null);
  const [range, setRange] = useState({ first: 0, columns: 2, rows: 12, stride: 106 });
  useLayoutEffect(() => {
    const el = grid.current;
    const body = el?.closest<HTMLElement>(".stt-body");
    if (!el || !body || count <= 32) return;
    let columns = 2, stride = 106, header = 0, rows = 12;
    let frame: number | null = null;
    const update = () => {
      frame = null;
      const first = Math.max(0, Math.floor((body.scrollTop - header) / stride) - 3);
      setRange(old => old.first === first && old.columns === columns && old.rows === rows && old.stride === stride
        ? old : { first, columns, rows, stride });
    };
    const scroll = () => { if (frame === null) frame = requestAnimationFrame(update); };
    const measure = () => {
      const card = el.firstElementChild;
      if (!(card instanceof HTMLElement) || !card.offsetHeight) return;
      if (frame !== null) cancelAnimationFrame(frame);
      const style = getComputedStyle(el);
      columns = style.gridTemplateColumns.split(" ").length;
      stride = card.offsetHeight + (parseFloat(style.rowGap) || 0);
      header = (el.previousElementSibling as HTMLElement | null)?.offsetHeight || 0;
      rows = Math.ceil(body.clientHeight / stride) + 8;
      update();
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(body);
    if (el.previousElementSibling) observer.observe(el.previousElementSibling);
    body.addEventListener("scroll", scroll, { passive: true });
    return () => {
      observer.disconnect();
      body.removeEventListener("scroll", scroll);
      if (frame !== null) cancelAnimationFrame(frame);
    };
  }, [count, keyword]);
  const { columns, rows, stride } = range;
  const total = Math.ceil(count / columns);
  const first = count <= 32 ? 0 : Math.min(range.first, Math.max(0, total - rows));
  const end = count <= 32 ? total : Math.min(total, first + rows);
  return {
    grid, from: first * columns, to: end * columns,
    style: { paddingTop: 14 + first * stride, paddingBottom: 10 + (total - end) * stride }
  };
}

function CardArt({ id, local }: { id: number; local: string }) {
  const [failed, setFailed] = useState("");
  const src = local || capsuleUrl(id);
  return src !== failed ? (
    <img className="stt-card-art" src={src} alt="" loading="lazy" decoding="async" onError={() => setFailed(src)} />
  ) : (
    <div className="stt-card-art stt-card-art-empty" aria-hidden="true">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d={GAMEPAD_ICON} /><path d="M7.5 11v3M6 12.5h3M15.5 11.5h.01M17.5 13.5h.01" /></svg>
    </div>
  );
}

export function AppsPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const [busy, setBusy] = useState<Record<string, string>>({});
  const [confirming, setConfirming] = useState<number | null>(null);
  const [query, setQuery] = useState("");
  const managedKey = useMemo(() => snapshot.managed.join(","), [snapshot.managed]);
  const nameKey = useMemo(() => JSON.stringify(snapshot.managed_names), [snapshot.managed_names]);
  const names = useMemo(() => appNames(snapshot), [managedKey, nameKey, snapshot.note]);
  useEffect(() => {
    if (snapshot.note.startsWith("正在")) return;
    setBusy({});
    setConfirming(null);
  }, [managedKey, snapshot.note]);
  const missingCount = useMemo(() => snapshot.managed.reduce((n, id) => n + ((snapshot.managed_missing_dlc[id] || 0) > 0 ? 1 : 0), 0), [snapshot]);
  const keyword = query.trim().toLowerCase();
  const filtered = useMemo(() => {
    if (!keyword) return snapshot.managed;
    return snapshot.managed.filter((id) => {
      const name = (names.get(id) || `Steam 应用 ${id}`).toLowerCase();
      return name.includes(keyword) || String(id).includes(keyword);
    });
  }, [names, keyword]);
  const cards = useCardWindow(filtered.length, keyword);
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
          <input className="stt-search" type="text" aria-label="搜索名称或 AppID" placeholder="搜索名称或 AppID…" value={query} onInput={(event) => setQuery((event.currentTarget as HTMLInputElement).value)} />
        </div>
      </div>
      {filtered.length === 0 ? (
        <EmptyState title="没有匹配的游戏" detail="换个关键词试试" />
      ) : (
        <div className="stt-card-grid" ref={cards.grid} style={cards.style}>
          {filtered.slice(cards.from, cards.to).map((id) => {
            const missingDlc = snapshot.managed_missing_dlc[String(id)] || 0;
            const name = names.get(id) || `Steam 应用 ${id}`;
            return (
              <div key={id} className={`stt-card${confirming === id ? " stt-card-confirm" : ""}`}>
                <div className="stt-card-art-wrap">
                  <CardArt id={id} local={snapshot.managed_capsules[id]} />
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
        <FolderArt />
        <div className="stt-dropzone-title">{importBusy ? "正在导入…" : dragOver ? "松开即可导入" : dropEnabled ? "拖入 .lua / .zip 清单包" : "拖放导入已关闭"}</div>
        <div className="stt-dropzone-detail">{dropEnabled ? "支持多个文件与文件夹" : "在「工具」页打开「拖放导入」后可用"}</div>
        {localNote ? <div className="stt-dropzone-local">{localNote}</div> : null}
        {dropEnabled ? (
          <label
            className="stt-dropzone-pick"
            role="button"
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

function StatusMonitor({ connected }: { connected: boolean }) {
  return (
    <svg className="stt-monitor" viewBox="0 0 40 36" shape-rendering="crispEdges" aria-hidden="true">
      <path fill="#121c2b" d="M4 8h32v18H4zM7 32h26v2H7z" />
      <path fill="#58789b" d="M15 26h10v4h5v2H10v-2h5zM4 4h32v2h2v19h-2v2H4v-2H2V6h2z" />
      <path fill="#9cbcd7" d="M4 3h30v2h2v18h-2v2H4v-2H2V5h2zM10 29h18v2H10z" />
      <path fill="#daeafa" d="M4 3h30v1H4zM2 5h1v18H2z" />
      <path fill="#101e31" d="M5 6h28v15H5z" />
      <path fill="#203d56" d="M6 7h18v2h-4v2h-4v2h-4v2H6z" />
      <path fill={connected ? "var(--stt-live)" : "#ffcf83"} d={connected
        ? "M8 14h6v-3h2V9h2v4h2v3h2v-3h8v2h-6v3h-6v-3h-2v1H8zM30 22h3v2h-3z"
        : "M9 13h4v2H9zm8 0h4v2h-4zm8 0h4v2h-4zM30 22h3v2h-3z"} />
    </svg>
  );
}

const ABOUT_ICONS: Record<string, string> = {
  开源组件: "M7 7l-5 5 5 5M17 7l5 5-5 5M14 4l-4 16",
  参考项目: "M12 6Q8 3 2 5v14q6-2 10 1 4-3 10-1V5q-6-2-10 1v14",
  免责声明: "M12 3 4 6v6q0 6 8 10 8-4 8-10V6zM12 8v5m0 3v.1"
};

type PageProps = { snapshot: ConfigSnapshot; onSelect: (page: Page) => void };

export function StatusPage({ snapshot, onSelect }: PageProps) {
  const { enabled, total } = toolCounts(snapshot);
  const { games, channel, message, tone } = statusInfo(snapshot);
  return (
    <div className="stt-status-page">
      <section className="stt-overview" aria-label="运行概览">
        <div className="stt-device">
          <StatusMonitor connected={Boolean(snapshot.channel)} />
          <div>
            <strong>SteamTools</strong> <span>v{snapshot.version || "?"}</span>
            <div>{channel}</div>
          </div>
        </div>
        <button type="button" className="stt-metric" onClick={() => onSelect("apps")}>
          <span>已添加游戏<Icon path="M9 6l6 6-6 6" /></span>
          <b>{games}</b>
        </button>
        <button type="button" className="stt-metric" onClick={() => onSelect("tools")}>
          <span>已启用工具<Icon path="M9 6l6 6-6 6" /></span>
          <b>{enabled} <small>/ {total}</small></b>
        </button>
        <div className="stt-update">
          <Icon path={REFRESH_ICON} />
          <span>自动更新</span>
          <span role="status" data-tone={tone}>
            {tone === "ok" && <Icon path="M4 12l5 5L20 6" />}
            {tone === "error" && <Icon path="M12 3a9 9 0 100 18 9 9 0 000-18M12 7v6m0 3v.1" />}
            {message}
          </span>
        </div>
      </section>
      {snapshot.about.map(([label, text]) => {
        const notice = label === "免责声明";
        const parts = text.split(" · ");
        const license = parts.length > 1 && /^许可证[:：]/.test(parts[parts.length - 1]) ? parts.pop() : undefined;
        return (
          <section key={label} className={notice ? "stt-credit stt-disclaimer" : "stt-credit"}>
            <Icon path={ABOUT_ICONS[label] || "M12 3a9 9 0 100 18 9 9 0 000-18M12 7v.1M12 11v6"} />
            <h2>{label}</h2>
            {parts.length > 1 ? (
              <ul>{parts.map((part, i) => (
                <li key={i}>{i > 0 && <span aria-hidden="true"> · </span>}{part}</li>
              ))}</ul>
            ) : <p>{parts[0]}</p>}
            {license && <p className="stt-license">{license}</p>}
          </section>
        );
      })}
    </div>
  );
}

export function PageBody({ page, snapshot, onSelect }: PageProps & { page: Page }) {
  if (page === "source") return <ConfigPage snapshot={snapshot} />;
  if (page === "apps") return <AppsPage snapshot={snapshot} />;
  if (page === "lua") return <LuaPage snapshot={snapshot} />;
  if (page === "connect") return <ConnectPage snapshot={snapshot} />;
  if (page === "status") return <StatusPage snapshot={snapshot} onSelect={onSelect} />;
  return <ToolsPage snapshot={snapshot} />;
}
