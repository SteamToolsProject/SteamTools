import { h } from "preact";
import { useEffect, useMemo, useState } from "preact/hooks";
import { ConfigSnapshot, emitIntent } from "../bridge";
import { Button, EmptyState, FormRow, Lead, Notice, Segmented, Toggle } from "../components/ui";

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
  catalog_add: "在商店页面显示「添加入库」按钮",
  library_ux: "在库中右键已添加的游戏时追加「刷新清单 / 移除」",
  config_ui: "打开 SteamTools 设置面板",
  download_kit: "为 Steam 下载补齐清单、密钥与令牌；数据齐全后可在库中下载，它本身不加速也不代下载",
  store_accel: "优化商店页面访问",
  lua_drop: "在「脚本目录」页拖入 .lua 文件即可导入",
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

function toolDetail(tool: ConfigSnapshot["tools"][number]): string {
  if (tool.placeholder) return "开发中";
  if (!tool.enabled) return "当前关闭";
  return TOOL_DESCRIPTIONS[tool.id] || "功能已启用";
}

export function ToolsPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const [pending, setPending] = useState<Record<string, boolean>>({});
  const enabled = snapshot.tools.filter((tool) => tool.enabled).length;
  useEffect(() => {
    setPending((old) => {
      const next = { ...old };
      let changed = false;
      for (const tool of snapshot.tools) {
        if (next[tool.id] === tool.enabled) {
          delete next[tool.id];
          changed = true;
        }
      }
      if (snapshot.note.startsWith("失败")) return Object.keys(next).length ? {} : old;
      return changed ? next : old;
    });
  }, [snapshot.tools, snapshot.note]);
  return <><Lead title="工具" description={`${enabled} / ${snapshot.tools.length} 项启用`} />{snapshot.tools.map((tool) => { const desired = pending[tool.id]; const isPending = desired !== undefined; return <FormRow key={tool.id} title={tool.name} detail={isPending ? "正在保存..." : toolDetail(tool)} control={<Toggle checked={isPending ? desired : tool.enabled} disabled={tool.placeholder || isPending} label={`${tool.placeholder ? "查看" : "切换"} ${tool.name}`} onChange={() => { const on = !tool.enabled; setPending((old) => ({ ...old, [tool.id]: on })); emitIntent({ kind: "set_tool", id: tool.id, on }); }} />} />; })}</>;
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
  return <div className="stt-row"><div className="stt-row-main"><div className="stt-row-title">{title}</div><div className="stt-row-detail">{detail}</div></div><div className="stt-actions"><input className="stt-input" placeholder={placeholder} value={current} onInput={(event) => setDraft((event.currentTarget as HTMLInputElement).value)} onKeyDown={(event) => { if (event.key === "Enter") save(); }} /><Button onClick={save}>保存</Button></div></div>;
}

export function SourcesPage({ snapshot }: { snapshot: ConfigSnapshot }) {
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
      setCatalogError("请输入 http(s) 地址, 并保留 {app_id} 占位符");
      return;
    }
    setCatalogError("");
    setCatalogBusy(true);
    setCatalogPending(value);
    emitIntent({ kind: "set_catalog_url_template", value });
  };
  return <><Lead title="数据源" description="选择目录、清单和日志使用的来源" /><div className="stt-group-label">数据源</div><FormRow title="入库数据来源" detail={snapshot.catalog_status} control={<Segmented label="入库数据来源" values={snapshot.catalog_modes} current={snapshot.catalog_mode} labels={CATALOG_LABELS} onChange={(value) => emitIntent({ kind: "set_catalog_mode", value })} />} /><FormRow title="自动添加 DLC" detail="影响刷新清单与收件箱导入: 开=全量 DLC, 关=仅游戏. 商店按钮默认全添加, 可用 ▾ 选仅游戏或勾选 DLC" control={<Toggle checked={snapshot.catalog_auto_dlc} label="切换自动添加 DLC" onChange={() => emitIntent({ kind: "set_catalog_auto_dlc", on: !snapshot.catalog_auto_dlc })} />} />{snapshot.catalog_mode === "custom_http" ? <div className="stt-row"><div className="stt-row-main"><div className="stt-row-title">自定义接口地址</div><div className="stt-row-detail">填一个带 {"{app_id}"} 的 http(s) 地址, 保存时校验</div>{catalogError ? <div className="stt-field-error" id="catalog-url-error">{catalogError}</div> : null}</div><div className="stt-actions"><input className={`stt-input${catalogError ? " stt-input-error" : ""}`} aria-invalid={catalogError ? "true" : undefined} aria-describedby={catalogError ? "catalog-url-error" : undefined} placeholder="https://catalog.example/v1/{app_id}" value={catalogDraftValue} onInput={(event) => { setCatalogBusy(false); setCatalogPending(null); setCatalogError(""); setCatalogDraft((event.currentTarget as HTMLInputElement).value); }} onKeyDown={(event) => { if (event.key === "Enter") saveCatalog(); }} /><Button disabled={catalogBusy} onClick={saveCatalog}>{catalogBusy ? "保存中" : "保存 URL"}</Button></div></div> : null}<div className="stt-group-label">清单请求码</div><FormRow title="清单请求码来源" detail="下载时向所选服务请求清单码" control={<Segmented label="清单请求码来源" values={snapshot.manifest_sources} current={snapshot.manifest_url} labels={MANIFEST_LABELS} onChange={(value) => emitIntent({ kind: "set_manifest_url", value })} />} /><FormRow title="失败自动换源" detail="首选源失败后按顺位尝试其余源, 刚失败的上游 60 秒内跳过; 关闭则只请求首选源" control={<Toggle checked={snapshot.manifest_failover} label="切换清单源失败自动换源" onChange={() => emitIntent({ kind: "set_manifest_failover", on: !snapshot.manifest_failover })} />} /><div className="stt-group-label">票据</div><FormRow title="IPC 票据 forge" detail="启用=改写所有权票让假入库启动通过; 仅记录=只打摘要日志不改写; 关闭=不装 IPC hook. 修改后重启 Steam 生效" control={<Segmented label="IPC 票据 forge 模式" values={snapshot.ipc_forge_modes} current={snapshot.ipc_forge_mode} labels={IPC_FORGE_LABELS} onChange={(value) => emitIntent({ kind: "set_ipc_forge_mode", value })} />} /><div className="stt-group-label">生态</div><FormRow title="成就统计 API" detail="允许从外部 stats API 解析成就 SteamID; 关闭后只用 setStat 或预设回退" control={<Toggle checked={snapshot.stats_enable_api} label="切换成就统计 API" onChange={() => emitIntent({ kind: "set_stats_enable_api", on: !snapshot.stats_enable_api })} />} /><FormRow title="云存档" detail="接管指定入库游戏的 Cloud.* 请求; 关闭时走 Steam 原生云端" control={<Toggle checked={snapshot.cloud_enabled} label="切换云存档" onChange={() => emitIntent({ kind: "set_cloud_enabled", on: !snapshot.cloud_enabled })} />} /><FormRow title="云存档后端" detail="本地仓库=本地目录加回环 HTTP; Steam 760=写入当前账号 AppID 760 云存储, 与截图共用配额" control={<Segmented label="云存档后端" values={snapshot.cloud_modes} current={snapshot.cloud_mode} labels={CLOUD_MODE_LABELS} onChange={(value) => emitIntent({ kind: "set_cloud_mode", value })} />} />{snapshot.cloud_mode === "local" ? <PathField title="云存档仓库目录" detail="本地仓库模式的存档根目录; 绝对路径或相对 Steam 根目录, 留空用 steamtools/cloud" value={snapshot.cloud_root} placeholder="steamtools/cloud" onSave={(value) => emitIntent({ kind: "set_cloud_root", value })} /> : null}<FormRow title="游戏进程注入" detail="仅对已识别的游戏进程按架构注入一次; 默认关闭" control={<Toggle checked={snapshot.inject_enabled} label="切换游戏进程注入" onChange={() => emitIntent({ kind: "set_inject_enabled", on: !snapshot.inject_enabled })} />} /><PathField title="注入库 x64" detail="64 位游戏使用的 DLL 路径" value={snapshot.inject_library_x64} placeholder="mods/x64.dll" onSave={(value) => emitIntent({ kind: "set_inject_library_x64", value })} /><PathField title="注入库 x86" detail="32 位游戏使用的 DLL 路径" value={snapshot.inject_library_x86} placeholder="mods/x86.dll" onSave={(value) => emitIntent({ kind: "set_inject_library_x86", value })} /><div className="stt-group-label">日志</div><FormRow title="日志级别" detail="控制日志记录的详细程度" control={<Segmented label="日志级别" values={snapshot.log_levels} current={snapshot.log_level} onChange={(value) => emitIntent({ kind: "set_log_level", value })} />} /></>;
}

function capsuleUrl(appId: number): string {
  // 本地没有缓存时的回退: Steam 商店页已经在用的官方素材地址.
  return `https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/${appId}/capsule_616x353.jpg`;
}

const REFRESH_ICON = "M21 12a9 9 0 1 1-2.64-6.36M21 3v6h-6";
const TRASH_ICON = "M3 6h18M8 6V4h8v2m1 0-1 14H8L7 6m4 4v6m4-6v6";

export function AppsPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const [busy, setBusy] = useState<Record<string, string>>({});
  const [confirming, setConfirming] = useState<number | null>(null);
  const [artStage, setArtStage] = useState<Record<string, number>>({});
  const managedKey = snapshot.managed.join(",");
  const nameKey = snapshot.managed.map((id) => `${id}:${snapshot.managed_names[String(id)] || ""}`).join(",");
  const names = useMemo(() => new Map(snapshot.managed.map((id) => [id, snapshot.managed_names[String(id)] || appNameFromSteamDom(id)])), [managedKey, nameKey, snapshot.note]);
  useEffect(() => {
    if (snapshot.note.startsWith("正在")) return;
    setBusy({});
    setConfirming(null);
  }, [managedKey, snapshot.note]);
  if (!snapshot.managed.length) return <><Lead title="管理列表" description="从商店详情页「添加入库」的游戏会出现在这里" /><EmptyState title="还没有添加入库的游戏" detail="打开 Steam 商店详情页, 使用「添加入库」按钮添加游戏" /></>;
  return <><Lead title="管理列表" description="" /><div className="stt-card-grid">{snapshot.managed.map((id) => { const missingDlc = snapshot.managed_missing_dlc[String(id)] || 0; const name = names.get(id) || `Steam 应用 ${id}`; const localArt = snapshot.managed_capsules[String(id)] || ""; const stage = artStage[String(id)] || 0; const artSrc = localArt || (stage === 0 ? capsuleUrl(id) : ""); const failArt = () => setArtStage((old) => ({ ...old, [String(id)]: 1 })); return <div key={id} className="stt-card">{artSrc ? <img className="stt-card-art" src={artSrc} alt="" onError={failArt} /> : <div className="stt-card-art stt-card-art-empty" aria-hidden="true" />}<div className="stt-card-body"><div className="stt-card-title" title={name}>{name}</div><div className="stt-card-meta">AppID {id}{missingDlc > 0 ? ` · 缺 ${missingDlc} 个 DLC` : ""}</div><div className="stt-card-actions">{confirming === id ? <><Button onClick={() => setConfirming(null)}>取消</Button><Button danger disabled={busy[id] === "remove"} onClick={() => { setBusy((old) => ({ ...old, [id]: "remove" })); emitIntent({ kind: "remove_app", app_id: id }); }}>{busy[id] === "remove" ? "移除中" : "确认移除"}</Button></> : <>{missingDlc > 0 ? <Button disabled={busy[id] === "dlc"} onClick={() => { setBusy((old) => ({ ...old, [id]: "dlc" })); emitIntent({ kind: "complete_dlc", app_id: id }); }}>{busy[id] === "dlc" ? "补全中" : `补全 DLC(${missingDlc})`}</Button> : null}<button type="button" className={`stt-icon-button${busy[id] === "refresh" ? " stt-icon-busy" : ""}`} title="刷新清单" aria-label={`刷新 ${name} 的清单`} disabled={busy[id] === "refresh"} onClick={() => { setBusy((old) => ({ ...old, [id]: "refresh" })); emitIntent({ kind: "refresh_app", app_id: id }); }}><svg className="stt-icon-button-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d={REFRESH_ICON} /></svg>{busy[id] === "refresh" ? <span>刷新中</span> : null}</button><button type="button" className="stt-icon-button stt-icon-button-danger" title="移除" aria-label={`移除 ${name}`} onClick={() => setConfirming(id)}><svg className="stt-icon-button-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d={TRASH_ICON} /></svg></button></>}</div></div></div>; })}</div></>;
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
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [pendingPath, setPendingPath] = useState<string | null>(null);
  const [confirming, setConfirming] = useState<string | null>(null);
  const [pendingRemove, setPendingRemove] = useState<string | null>(null);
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
    if (snapshot.note.startsWith("失败")) {
      if (pendingPath) setDraft(pendingPath);
      setBusy(false);
      setPendingPath(null);
      setPendingRemove(null);
      setConfirming(null);
      setImportBusy(false);
      return;
    }
    if (pendingPath && snapshot.lua_paths.includes(pendingPath)) {
      setBusy(false);
      setPendingPath(null);
    }
    if (pendingRemove && !snapshot.lua_paths.includes(pendingRemove)) {
      setPendingRemove(null);
      setConfirming(null);
    }
    if (importBusy && (snapshot.note.startsWith("已导入") || snapshot.note.startsWith("失败") || snapshot.note.startsWith("正在导入"))) {
      if (!snapshot.note.startsWith("正在导入")) setImportBusy(false);
      setLocalNote("");
    }
  }, [pendingPath, pendingRemove, importBusy, snapshot.lua_paths, snapshot.note]);
  const submit = () => {
    const value = draft.trim();
    if (!value) return;
    setBusy(true);
    setPendingPath(value);
    setDraft("");
    emitIntent({ kind: "add_lua_path", value });
  };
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
  return <>
    <Lead title="脚本目录" description="按顺序加载配置目录中的脚本" />
    <div
      className={`stt-dropzone${dragOver ? " stt-dropzone-active" : ""}${!dropEnabled ? " stt-dropzone-off" : ""}`}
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
      <div className="stt-dropzone-title">{importBusy ? "正在导入…" : dropEnabled ? "拖入 .lua 文件 / 清单包 .zip / 文件夹" : "拖放导入已关闭"}</div>
      <div className="stt-dropzone-detail">{dropEnabled ? "可一次多个 lua; zip 清单包内含 lua 与 manifest; 写入 config/lua 与 depotcache 并热重载。若拖入被系统禁止, 请点「选择文件」" : "在「工具」页打开「拖放导入」后可用"}</div>
      {localNote ? <div className="stt-dropzone-local">{localNote}</div> : null}
      {dropEnabled ? <label className="stt-dropzone-pick"><input type="file" accept=".lua,.zip,text/plain,text/*" multiple disabled={importBusy} onChange={(event) => { void importFiles(event.currentTarget.files, "picker"); event.currentTarget.value = ""; }} />{importBusy ? "导入中" : "选择文件"}</label> : null}
    </div>
    <FormRow title={snapshot.lua_dir} detail="总是加载, 不可移除" mono control={<span className="stt-spacer-value">内置</span>} />
    {snapshot.lua_paths.map((path) => {
      const isPending = pendingRemove === path;
      const isConfirming = confirming === path;
      return <FormRow key={path} title={path} mono control={isConfirming ? <div className="stt-actions"><Button onClick={() => setConfirming(null)}>取消</Button><Button danger disabled={isPending} onClick={() => { setPendingRemove(path); emitIntent({ kind: "remove_lua_path", value: path }); }}>{isPending ? "移除中" : "确认移除"}</Button></div> : <Button danger disabled={Boolean(pendingRemove)} onClick={() => setConfirming(path)}>移除</Button>} />;
    })}
    <div className="stt-row"><div className="stt-row-main"><div className="stt-row-title">添加脚本目录</div><div className="stt-row-detail">需要是存在的绝对路径</div></div><div className="stt-actions"><input className="stt-input" placeholder="输入脚本目录的绝对路径" value={draft} onInput={(event) => { setBusy(false); setPendingPath(null); setDraft((event.currentTarget as HTMLInputElement).value); }} onKeyDown={(event) => { if (event.key === "Enter") submit(); }} /><Button disabled={busy} onClick={submit}>{busy ? "添加中" : "添加"}</Button></div></div>
  </>;
}

export function StatusPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const enabled = snapshot.tools.filter((tool) => tool.enabled).length;
  const rows: Array<[string, string, string]> = [["连接方式", snapshot.channel ? channelLabel(snapshot.channel) : "等待连接", "SteamTools 与客户端界面之间的连接"], ["已管理应用", String(snapshot.owned_count), "已添加入库的游戏数量"], ["已启用工具", `${enabled} / ${snapshot.tools.length}`, "当前打开的功能数量"], ["版本", `v${snapshot.version || "?"}`, ""], ["自动更新", snapshot.update_status || "检查中", "新版本就绪后重启 Steam 生效"]];
  return <><Lead title="运行状态" description="当前会话的运行信息" />{rows.map(([title, value, detail]) => <FormRow key={title} title={title} detail={detail} control={<span className="stt-value-mono stt-spacer-value">{value}</span>} />)}</>;
}

export function PageBody({ page, snapshot }: { page: string; snapshot: ConfigSnapshot }) {
  if (page === "source") return <SourcesPage snapshot={snapshot} />;
  if (page === "apps") return <AppsPage snapshot={snapshot} />;
  if (page === "lua") return <LuaPage snapshot={snapshot} />;
  if (page === "status") return <StatusPage snapshot={snapshot} />;
  return <ToolsPage snapshot={snapshot} />;
}

export function PageNotice({ snapshot }: { snapshot: ConfigSnapshot }) {
  // 空 note 不占底部空间; 有内容时贴在 pane 底部.
  return snapshot.note ? <Notice message={snapshot.note} /> : null;
}
