import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { ComponentChildren, JSX } from "preact";
import { ConfigSnapshot, ConnectSnapshot, emitIntent, saveRoomSetting, settingValue, type ConnectLinkView, type PendingSetting, type RoomSetting } from "../bridge";
import { Button, Icon, Segmented, Toggle } from "../components/ui";
import { chatError, portError, roomNameError, validRoomId } from "./connect-form";
import { linkLabels } from "./connect-link";

export const TUN_PERMISSION = "「SteamTools 联机组网」需要管理员权限来配置 TUN 虚拟网卡。";
const MODES: Record<string, string> = { tcp: "TCP 转发", tun: "TUN 组网" };
const PUBLIC_WARNING = "公开房间使用测试 AppID 480，有封号风险。";
const COPY = "M9 9h11v12H9zM5 15H3V3h11v2";
const REFRESH = "M21 12a9 9 0 1 1-2.64-6.36M21 3v6h-6";
const PEOPLE = "M3 20v-2a5 5 0 015-5h2a5 5 0 015 5v2M9 10a3.5 3.5 0 100-7 3.5 3.5 0 000 7M16 4a3 3 0 010 6m1 4a5 5 0 014 5v1";
const leave = () => emitIntent({ kind: "connect_leave" });
const setEnabled = (on: boolean) => emitIntent({ kind: "set_tool", id: "connect", on });
const modeOf = (c: ConnectSnapshot) => (c.lobby_id && c.effective_mode) || c.mode;
const tcpAddress = (port: number) => `127.0.0.1:${port}`;
const roomPending = (c: ConnectSnapshot) => ["reconnecting", "creating", "joining", "leaving"].includes(c.phase);

function ConnectHelp({ c }: { c: ConnectSnapshot }) {
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const close = () => {
    setOpen(false);
    trigger.current?.focus();
  };
  useLayoutEffect(() => {
    if (!open) return;
    const outside = (e: Event) => {
      if (!anchor.current?.contains(e.target as Node)) setOpen(false);
    };
    // 主面板在 document 捕获 Esc, 先让说明浮窗处理.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      close();
    };
    window.addEventListener("keydown", onKey, true);
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("focusin", outside);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("focusin", outside);
    };
  }, [open]);

  const tun = modeOf(c) === "tun";
  return (
    <div className="stt-ct-help" ref={anchor} title="" onPointerDown={e => e.stopPropagation()} onDblClick={e => e.stopPropagation()}>
      <button ref={trigger} type="button" className="stt-ct-link" title="用法与模式说明" aria-label="用法与模式说明" aria-expanded={open} onClick={() => setOpen(!open)}>
        <Icon path="M12 2a10 10 0 100 20 10 10 0 000-20zM9 9a3 3 0 116 0c0 2-3 2.5-3 5m0 3v.1" />
        <span>使用说明</span>
      </button>
      <div className="stt-ct-tips-pop" role="dialog" aria-label="模式说明与用法" inert={!open}>
        <div className="stt-ct-line">
          <strong>{MODES[modeOf(c)]}</strong>
          <button type="button" className="stt-close" aria-label="关闭说明" onClick={close}>×</button>
        </div>
        <p>{tun ? TUN_PERMISSION : "只支持 TCP 连接，无需虚拟网卡。需要 UDP 或局域网搜索时，请选 TUN 组网。"}</p>
        <p><b>房主</b>{tun ? "创建房间，把房间号发给朋友。" : `先启动游戏服务器，确认游戏端口为 ${c.local_port}，再创建房间并分享房间号。`}</p>
        <p><b>朋友</b>输入房间号加入，或在公开列表里找到房间。</p>
        <p><b>进游戏后</b>{tun ? "在局域网里搜索游戏，或从成员列表复制开服者的虚拟 IP 直连。" : `所有人都连接 ${tcpAddress(c.bind_port)}，包括房主。`}</p>
        <div className="stt-ct-warning">{PUBLIC_WARNING}建议使用小号。</div>
      </div>
    </div>
  );
}

export function ConnectHeader({ snapshot }: { snapshot: ConfigSnapshot }) {
  const c = snapshot.connect;
  const waiting = c.phase === "reconnecting";
  const ready = snapshot.channel && c.enabled && c.active && !waiting && !c.error;
  const status = !snapshot.channel ? "面板未连接" : !c.enabled ? "未启用" : waiting ? "等待联网"
    : c.error ? "联机异常" : !c.active ? "连接中" : c.phase === "creating" ? "创建中"
    : c.phase === "joining" ? "加入中" : c.lobby_id ? "已进房" : "已就绪";
  return (
    <>
      <ConnectHelp c={c} />
      <span className="stt-ct-state" role="status" title={status}>
        <i className={ready ? "stt-ct-live" : c.enabled ? "stt-ct-warn" : ""} />{status}
      </span>
      {c.enabled && <Toggle checked label="关闭联机工具" onChange={() => setEnabled(false)} />}
    </>
  );
}

// 像素图共用同一台电脑, 两台之间的网线只在首次启用页显示.
function LanArt({ pair = false }: { pair?: boolean }) {
  const pc = (x: number, y: number, second = false) => (
    <g transform={`translate(${x} ${y})`}>
      <path fill="#11171d" d="M2 45h44v3H2zM6 4h36v33H6z" />
      <path fill="#475867" d="M6 4h4V2h31v2h2v29h-3v5H6z" />
      <path fill="#8494a0" d="M5 2h31v2h2v26h-2v2H5v-2H3V4h2zM3 33h35v6H3z" />
      <path fill="#b2bfca" d="M5 2h31v2H5zM3 4h2v25H3zM3 33h35v1H3z" />
      <path fill="#243340" d="M7 6h27v20H7zM21 35h12v2H21zM38 33h5v6h-5z" />
      <path fill="#526270" d="M39 9h3v1h-3zm0 3h3v1h-3zm0 3h3v1h-3zM7 27h13v1H7zM3 38h35v1H3z" />
      <path fill={second ? "#2b77ac" : "#195c94"} d="M10 8h21v1h1v14h-1v1H10v-1H9V9h1z" />
      <path fill="#6cc3ef" d="M9 17h3v-2h3v-2h3v2h2v2h3v2h9v4H9zM30 28h3v2h-3z" />
      <path fill="#19405e" d="M9 20h4v1h3v-2h3v-2h4v-2h3v2h2v2h4v4h-1v1H10v-1H9z" />
      <path fill="#d5f4ff" d={second ? "M13 11h6v2h-6zM15 10h2v1h-2z" : "M25 10h3v3h-3zM11 10h3v1h-3z"} />
      <path fill="#556775" d="M4 41h29v1h2v2h2v3H0v-3h2v-2h2zM40 42h4v1h1v3h-6v-3h1z" />
      <path fill="#a4b1bb" d="M4 41h29v1h2v2h2v1H0v-1h2v-2h2zM40 42h4v2h-4z" />
      <path fill="#4a5b68" d="M5 42h27v1H5zM3 44h6v1H3zM26 44h7v1h-7z" />
    </g>
  );
  return (
    <svg className="stt-ct-art" aria-hidden="true" viewBox={pair ? "0 0 126 76" : "0 0 56 54"} shape-rendering="crispEdges">
      {pair ? (
        <>
          <path className="stt-ct-wire" pathLength={1} fill="none" stroke="#4488b5" stroke-width="2" d="M39 39h14v6h4v15h4v4h9v-4h4V40h6"/>
          <path fill="#86d3ff" d="M56 48h2v5h-2zM73 55h2v3h-2zM60 20h6v2h-6zM54 13h2v2h2v2h-2v-2h-2zM68 15h2v-2h2v2h-2v2h-2z"/>
          {pc(4, 8)}{pc(77, 8, true)}
        </>
      ) : pc(5, 2)}
    </svg>
  );
}

function ModePicker({ c }: { c: ConnectSnapshot }) {
  return <Segmented values={c.modes.length ? c.modes : ["tcp", "tun"]} current={c.mode} disabled={roomPending(c)} labels={MODES} label="组网方式"
    onChange={value => { if (value !== c.mode) emitIntent({ kind: "set_connect_mode", value }); }} />;
}

// 两种模式叠在同一格内, 按较高的内容占位. 切换时立即停用旧控件.
function ModeContent({ mode, tcp, tun }: { mode: string; tcp: ComponentChildren; tun: ComponentChildren }) {
  return (
    <div className="stt-ct-variants">
      <div inert={mode === "tun"}>{tcp}</div>
      <div inert={mode !== "tun"}>{tun}</div>
    </div>
  );
}

function Setup({ c }: { c: ConnectSnapshot }) {
  return (
    <div className="stt-ct-setup">
      <LanArt pair />
      <div className="stt-ct-intro">
        <h2>通过 Steam 联机</h2>
        <p>双方启用联机后，用房间号连接，无需公网 IP。</p>
        <ModePicker c={c} />
        <ModeContent mode={c.mode}
          tcp={<p>适合能指定服务器端口的 TCP 游戏，无需虚拟网卡。<br />需要局域网搜索或 UDP 时，请选 TUN 组网。</p>}
          tun={<p>支持 TCP、UDP 和局域网搜索。<br />{TUN_PERMISSION}</p>} />
        <Button primary onClick={() => setEnabled(true)}>启用联机工具</Button>
      </div>
      <div className="stt-ct-warning">{PUBLIC_WARNING}建议使用小号。</div>
    </div>
  );
}

const onEnter = (action: () => void) => (e: JSX.TargetedKeyboardEvent<HTMLInputElement>) => {
  if (e.key === "Enter" && !e.isComposing && !e.repeat) action();
};
const blurOnEnter = (e: JSX.TargetedKeyboardEvent<HTMLInputElement>) => {
  if (e.key === "Enter" && !e.isComposing) e.currentTarget.blur();
};

type LobbyProps = { c: ConnectSnapshot; busy: boolean };

function useInputWarning(id: string, invalid: boolean) {
  const bar = useRef<{ close(): void }>();
  useLayoutEffect(() => {
    if (invalid) return () => {
      bar.current?.close();
      bar.current = undefined;
    };
  }, [invalid]);
  return (title: string, message?: string) => {
    bar.current = window.__STTUI?.infobar({ id, tone: "warning", title, message });
  };
}

function useRoomField(saved: string, setting: (value: string) => RoomSetting) {
  const [draft, edit] = useState<string>();
  const pending = useRef<PendingSetting>();
  // 宿主回写可能晚于下一次输入, 只清除已经确认的草稿.
  useLayoutEffect(() => {
    if (pending.current && settingValue(pending.current.intent) === saved) pending.current = undefined;
    edit(value => value === saved ? undefined : value);
  }, [saved]);
  const save = (value: string) => {
    pending.current = saveRoomSetting(setting(value), saved, pending.current);
    edit(pending.current ? value : undefined);
  };
  return { value: draft ?? saved, edit, save };
}

function CreateRoom({ c, busy }: LobbyProps) {
  const room = useRoomField(c.room_name, value => ({ kind: "set_connect_room_name", value }));
  const bind = useRoomField(String(c.bind_port), v => ({ kind: "set_connect_bind_port", port: Number(v) }));
  const local = useRoomField(String(c.local_port), v => ({ kind: "set_connect_local_port", port: Number(v) }));

  const locked = roomPending(c);
  const name = room.value.trim();
  const nameError = roomNameError(name, c.max_room_name_bytes);
  const warnName = useInputWarning("stt-connect-name", !!nameError);
  const saveRoom = () => {
    if (nameError) {
      warnName("房间名无效", nameError);
      return false;
    }
    room.save(name);
    return true;
  };
  const portsError = c.mode === "tcp" ? portError(bind.value, local.value) : "";
  const warnPorts = useInputWarning("stt-connect-port", !!portsError);
  const savePorts = () => {
    if (c.mode !== "tcp") return true;
    if (portsError) {
      warnPorts("端口无效", portsError);
      return false;
    }
    bind.save(String(Number(bind.value)));
    local.save(String(Number(local.value)));
    return true;
  };
  const create = () => {
    if (busy || !saveRoom() || !savePorts()) return;
    emitIntent({ kind: "connect_create" });
  };
  return (
    <section className="stt-ct-col stt-ct-side">
      <h2>创建房间</h2>
      <input className="stt-input" aria-label="房间名" placeholder="房间名称" value={room.value} disabled={locked} aria-invalid={!!nameError}
        onInput={e => room.edit(e.currentTarget.value)} onBlur={saveRoom} onKeyDown={blurOnEnter} />
      <div className="stt-ct-options">
        <ModeContent mode={c.mode} tcp={<>
          <div className="stt-ct-ports">
            <label>房间端口<input className="stt-input" inputMode="numeric" placeholder="8888" value={bind.value} disabled={locked}
              onInput={e => bind.edit(e.currentTarget.value)} onBlur={savePorts} onKeyDown={blurOnEnter} /></label>
            <Icon path="M3 12h18m-6-6 6 6-6 6" />
            <label>房主游戏端口<input className="stt-input" aria-label="转发端口" inputMode="numeric" placeholder="25565" value={local.value} disabled={locked}
              onInput={e => local.edit(e.currentTarget.value)} onBlur={savePorts} onKeyDown={blurOnEnter} /></label>
          </div>
          <p>{portsError || <>游戏内连接 <span className="stt-ct-num">{tcpAddress(Number(bind.value))}</span></>}</p>
        </>} tun={<>
          <div className="stt-ct-line">虚拟 IP <span>自动分配</span></div>
          <p>进房后可在成员列表复制对方的 IP。</p>
        </>} />
      </div>
      <div className="stt-ct-options">
        <div className="stt-ct-line">显示在公开列表
          <Toggle checked={c.publish} disabled={locked} label="显示在公开列表" onChange={() => emitIntent({ kind: "set_connect_publish", on: !c.publish })} />
        </div>
        <p>{c.publish ? PUBLIC_WARNING : "房间不在列表显示，非好友也能凭房间号加入。"}</p>
      </div>
      <div className="stt-ct-submit">
        {c.phase === "reconnecting"
          ? <Button onClick={leave}>取消建房</Button>
          : <Button primary disabled={busy} onClick={create}>{c.phase === "creating" ? "正在创建…" : "创建房间"}</Button>}
      </div>
    </section>
  );
}

function JoinRoom({ c, busy }: LobbyProps) {
  const [roomId, setRoomId] = useState("");
  const valid = validRoomId(roomId.trim());
  const warn = useInputWarning("stt-connect-join", !valid);
  const join = (id: string) => {
    if (busy) return;
    const value = id.trim();
    if (!validRoomId(value)) {
      warn("请输入有效的房间号");
      return;
    }
    emitIntent({ kind: "connect_join", value });
  };
  const refresh = () => emitIntent({ kind: "connect_refresh" });
  return (
    <section className="stt-ct-col">
      <h2>加入房间</h2>
      <div className="stt-ct-line">
        <input className="stt-input" aria-label="房间号" placeholder="输入房主发来的房间号" inputMode="numeric" value={roomId}
          onInput={e => setRoomId(e.currentTarget.value)} onKeyDown={onEnter(() => join(roomId))} />
        <Button primary={valid} disabled={busy || !valid} onClick={() => join(roomId)}>{c.phase === "joining" ? "加入中…" : "加入"}</Button>
      </div>
      <div className="stt-ct-line stt-ct-listhead">
        <span>公开房间{c.lobbies.length > 0 && <small>{c.lobbies.length}</small>}</span>
        <button type="button" className="stt-ct-link" disabled={!c.active || c.searching} aria-busy={c.searching} onClick={refresh} aria-label="刷新列表">
          <Icon path={REFRESH} />{c.searching ? "搜索中…" : "刷新"}
        </button>
      </div>
      <div className="stt-ct-lobby-list" aria-busy={c.searching}>
        {c.lobbies.length ? c.lobbies.map(lobby => (
          <div key={lobby.id} className="stt-ct-lobby">
            <div className="stt-ct-person">
              <span title={lobby.name}>{lobby.name || `房间 ${lobby.id}`}</span>
              <small title={lobby.host_name || lobby.host_id}>房主　{lobby.host_name || lobby.host_id}</small>
            </div>
            <span>{MODES[lobby.mode] || lobby.mode}</span>
            <span className="stt-ct-count" aria-label={`${lobby.members} 人`}><Icon path={PEOPLE} />{lobby.members}</span>
            <Button disabled={busy} onClick={() => join(lobby.id)}>加入</Button>
          </div>
        )) : (
          <div className="stt-ct-empty" role="status">
            <LanArt />
            {!c.active ? "等待联机服务就绪" : c.searching ? "正在查找公开房间…" : "暂无公开房间"}
            {c.active && !c.searching && <small>刷新列表查找房间，或直接输入房间号。</small>}
          </div>
        )}
      </div>
    </section>
  );
}

async function copy(value: string, label: string) {
  const id = "stt-connect-copy";
  try {
    await navigator.clipboard.writeText(value);
    window.__STTUI?.infobar({ id, tone: "success", title: `已复制${label}`, duration: 2000 });
  } catch {
    window.__STTUI?.infobar({ id, tone: "warning", title: "无法写入剪贴板", message: `请手动复制 ${value}` });
  }
}

function CopyValue({ title, value, label, fallback = "正在分配…" }: { title: string; value: string; label: string; fallback?: string }) {
  return (
    <div className="stt-ct-value">
      <small>{title}</small>
      <div>
        <span className="stt-ct-num">{value || fallback}</span>
        <button type="button" disabled={!value} className="stt-ct-link" aria-label={`复制${label}`} title={`复制${label}`} onClick={() => copy(value, label)}>
          <Icon path={COPY} />
        </button>
      </div>
    </div>
  );
}

function MemberLink({ link }: { link?: ConnectLinkView }) {
  const labels = linkLabels(link);
  return (
    <details className="stt-ct-session">
      <summary title="查看 Steam 连接质量与本机拒发次数">
        <span className={link?.relayed == null ? "" : "stt-ct-route"}>{labels.route}</span>
        <span>往返 {labels.ping}</span>
        <span>排队 {labels.queue}</span>
        {!!link?.limit_exceeded && <span className="stt-ct-refused">拒发 {labels.refused}</span>}
      </summary>
      <div className="stt-ct-metrics">
        <div className="stt-ct-line">本机接收质量<span>{labels.local}</span></div>
        <div className="stt-ct-line">对端接收质量<span>{labels.remote}</span></div>
        <div className="stt-ct-line">本机限额拒发<span>{labels.refused}</span></div>
        <p>往返由 Steam 测量，排队是本机预计发送等待时间。质量表示按序送达的比例，丢包和乱序都会影响它。拒发次数从本次进房开始累计。</p>
      </div>
    </details>
  );
}

function Members({ c }: { c: ConnectSnapshot }) {
  const tun = modeOf(c) === "tun";
  const routes = new Map(c.routes.map(route => [route.steam_id, route.ip]));
  const ids = new Set(c.members.map(member => member.steam_id));
  const extra = tun ? c.routes.filter(route => !route.is_local && !ids.has(route.steam_id)) : [];
  const members: ConnectSnapshot["members"] = [...c.members, ...extra];
  return (
    <section className="stt-ct-col stt-ct-side">
      <h2>房间成员<small>{members.length}</small></h2>
      <div className="stt-ct-member-list">
        {members.map(member => {
          const self = member.steam_id === c.steam_id;
          const host = member.steam_id === c.host_id || (self && c.is_host);
          const ip = (self && c.tun_ip) || routes.get(member.steam_id);
          const name = member.name || "成员";
          return (
            <div key={member.steam_id} className="stt-ct-member">
              <div className="stt-ct-member-head">
                <span className={`stt-ct-avatar${host ? " stt-ct-host" : ""}`} aria-hidden="true">{Array.from(name.trim())[0]?.toUpperCase()}</span>
                <div className="stt-ct-person">
                  <span title={name}>{name}</span>
                  {(host || self) && <small>{host ? (self ? "房主（我）" : "房主") : "我"}</small>}
                </div>
                {tun && (ip
                  ? <button type="button" className="stt-ct-link stt-ct-num" aria-label={`复制${name}的虚拟 IP ${ip}`} title="复制虚拟 IP" onClick={() => copy(ip, "虚拟 IP")}>{ip}<Icon path={COPY} /></button>
                  : <small>分配中</small>)}
              </div>
              {!self && <MemberLink link={member.link} />}
            </div>
          );
        })}
      </div>
      <div className="stt-ct-network">
        <div className="stt-ct-line">
          {MODES[modeOf(c)]}
          <span>{tun ? c.tun_device || "等待虚拟网卡" : c.listening ? "端口已开启" : "等待端口开启"}</span>
        </div>
        <p>{tun
          ? `已连通 ${c.routes.filter(route => !route.is_local).length} 人，点击 IP 即可复制。`
          : `${c.is_host ? `转发到本机的 ${c.local_port} 端口` : "转发到房主的游戏服务器"}，当前有 ${c.local_clients} 个连接。`}</p>
      </div>
    </section>
  );
}

function Chat({ c }: { c: ConnectSnapshot }) {
  const [draft, setDraft] = useState("");
  const value = draft.trim();
  const error = chatError(value, c.max_chat_bytes);
  const warn = useInputWarning("stt-connect-chat", !!error);
  const list = useRef<HTMLDivElement>(null);
  const last = c.chat[c.chat.length - 1];
  useEffect(() => {
    if (list.current) list.current.scrollTop = list.current.scrollHeight;
  }, [c.chat.length, last?.sender_id, last?.text]);
  const send = () => {
    if (!value) return;
    if (error) {
      warn("消息未发送", error);
      return;
    }
    emitIntent({ kind: "connect_send_chat", value });
    setDraft("");
  };
  return (
    <section className="stt-ct-col">
      <h2>房间聊天</h2>
      <div className="stt-ct-chat-list" ref={list} role="log" aria-label="聊天记录">
        {c.chat.length ? c.chat.map((entry, i) => {
          const self = entry.sender_id === c.steam_id;
          const nextSender = entry.sender_id !== c.chat[i - 1]?.sender_id;
          return (
            <div key={i} className={`stt-ct-msg${self ? " stt-ct-self" : ""}`}>
              {nextSender && <strong>{self ? "我" : entry.sender_name}</strong>}
              {entry.text}
            </div>
          );
        }) : <div className="stt-ct-empty">还没有聊天消息</div>}
      </div>
      <div className="stt-ct-line stt-ct-chat-form">
        <input className="stt-input" aria-label="聊天消息" placeholder="输入消息，按回车发送" value={draft} aria-invalid={!!error}
          onInput={e => setDraft(e.currentTarget.value)} onKeyDown={onEnter(send)} />
        <Button disabled={!value} primary={!!value} onClick={send}>发送</Button>
      </div>
    </section>
  );
}

function Room({ c }: { c: ConnectSnapshot }) {
  const tun = modeOf(c) === "tun";
  return (
    <>
      <div className="stt-ct-address">
        <CopyValue title="房间号" value={c.lobby_id} label="房间号" />
        <CopyValue title={tun ? "本机虚拟 IP" : "游戏连接地址"} label="地址"
          value={tun ? c.tun_ip : c.listening ? tcpAddress(c.bind_port) : ""} fallback={tun ? "正在分配…" : "端口未开启"} />
        <Button danger disabled={c.phase === "leaving"} onClick={leave}>离开房间</Button>
      </div>
      <div className="stt-ct-split">
        <Members c={c} />
        <Chat c={c} />
      </div>
    </>
  );
}

export function ConnectPage({ snapshot }: { snapshot: ConfigSnapshot }) {
  const c = snapshot.connect;
  const busy = !c.active || roomPending(c);
  const step = !c.enabled ? 0 : c.lobby_id ? 2 : 1;
  const previous = useRef(step);
  const page = useRef<HTMLDivElement>(null);
  // 首次打开由面板处理. 仅跨步骤时标记方向, 避免状态回写重播动画.
  useLayoutEffect(() => {
    if (previous.current === step) return;
    page.current!.dataset.enter = step > previous.current ? "next" : "back";
    previous.current = step;
  }, [step]);
  return (
    <div key={step} className="stt-connect" ref={page}>
      {!c.enabled ? <Setup c={c} /> : c.lobby_id ? <Room key={c.lobby_id} c={c} /> : (
        <>
          <div className="stt-ct-mode">
            <ModePicker c={c} />
            <ModeContent mode={c.mode} tcp="仅转发 TCP 连接，无需虚拟网卡。" tun={TUN_PERMISSION} />
          </div>
          <div className="stt-ct-split">
            <CreateRoom c={c} busy={busy} />
            <JoinRoom c={c} busy={busy} />
          </div>
        </>
      )}
    </div>
  );
}
