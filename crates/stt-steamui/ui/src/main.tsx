import { render } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import css from "./panel.css";
import connectCSS from "./pages/connect.css";
import { ConfigSnapshot, EMPTY_SNAPSHOT, emitIntent } from "./bridge";
import { NightSky, SideNav, Page, PAGES, isPage, pageTitle } from "./components/nav";
import { PageBody, ToolsSummary } from "./pages/pages";
import { ConnectHeader } from "./pages/connect";
import { LoadingState } from "./components/ui";

type PanelPos = { x: number; y: number };
const POS_KEY = "stt-panel-pos";
let gotoPage: ((page: string) => void) | undefined;

function readPanelPos(): PanelPos {
  try {
    const raw = window.localStorage.getItem(POS_KEY);
    if (!raw) return { x: 0, y: 0 };
    const value = JSON.parse(raw) as Partial<PanelPos> | null;
    if (value && Number.isFinite(value.x) && Number.isFinite(value.y)) {
      return { x: Number(value.x), y: Number(value.y) };
    }
  } catch {
    // localStorage 不可用时回到居中.
  }
  return { x: 0, y: 0 };
}

function writePanelPos(pos: PanelPos): void {
  try {
    window.localStorage.setItem(POS_KEY, JSON.stringify(pos));
  } catch {
    // 存不下就只在本次会话生效.
  }
}

// 外层只负责平移, 不受内层开场动画影响. 拖动中每帧至多写一次样式.
function usePanelDrag() {
  const layer = useRef<HTMLDivElement>(null);
  const pos = useRef<PanelPos>({ x: 0, y: 0 });
  const drag = useRef<{ id: number; dx: number; dy: number } | null>(null);
  const limit = useRef({ x: 0, top: 0, bottom: 0 });
  const frame = useRef<number | null>(null);
  function paint() {
    frame.current = null;
    const { x, y } = pos.current;
    if (layer.current) layer.current.style.transform = `translate(${x}px, ${y}px)`;
  }
  function move(x: number, y: number) {
    const bounds = limit.current;
    pos.current = {
      x: Math.max(-bounds.x, Math.min(x, bounds.x)),
      y: Math.max(bounds.top, Math.min(y, bounds.bottom))
    };
  }
  function flush() {
    if (frame.current !== null) cancelAnimationFrame(frame.current);
    paint();
  }
  useLayoutEffect(() => {
    pos.current = readPanelPos();
    function resize() {
      const el = layer.current;
      if (!el) return;
      const { width, height } = el.getBoundingClientRect();
      const top = (height - window.innerHeight) / 2;
      limit.current = {
        x: (window.innerWidth + width) / 2 - Math.min(120, width),
        top,
        bottom: top + window.innerHeight - Math.min(48, height)
      };
      move(pos.current.x, pos.current.y);
      flush();
    }
    resize();
    window.addEventListener("resize", resize);
    return () => {
      window.removeEventListener("resize", resize);
      if (frame.current !== null) cancelAnimationFrame(frame.current);
    };
  }, []);
  function start(event: PointerEvent) {
    if (event.button !== 0 || drag.current || (event.target as Element).closest("button, input, a, select, textarea")) return;
    drag.current = { id: event.pointerId, dx: pos.current.x - event.clientX, dy: pos.current.y - event.clientY };
    try { (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId); } catch { /* 捕获失败也能拖 */ }
    event.preventDefault();
  }
  function update(event: PointerEvent) {
    const d = drag.current;
    if (!d || d.id !== event.pointerId) return;
    move(event.clientX + d.dx, event.clientY + d.dy);
    if (frame.current === null) frame.current = requestAnimationFrame(paint);
  }
  function finish(event: PointerEvent) {
    if (drag.current?.id !== event.pointerId) return;
    drag.current = null;
    flush();
    writePanelPos(pos.current);
  }
  function reset() {
    drag.current = null;
    move(0, 0);
    flush();
    writePanelPos(pos.current);
  }
  return { layer, start, update, finish, reset };
}

// 同一条快照错误只提示一次, 切页和轮询不重新弹出已经关闭的信息条.
function useConnectFeedback({ connect: c }: ConfigSnapshot) {
  const waiting = c.phase === "reconnecting";
  const error = c.enabled ? c.error : "";
  useEffect(() => {
    const ui = window.__STTUI;
    if (!ui || !c.enabled) return;
    const id = "stt-connect-feedback";
    if (error) {
      const bar = ui.infobar({ id, tone: "danger", title: "联机组网", message: error, duration: 0 });
      return () => bar.close();
    }
    if (waiting) {
      const bar = ui.infobar({
        id, tone: "progress", title: "正在等待 Steam 联网", duration: 0,
        message: "连接恢复后会自动继续建房.",
        actions: [{ label: "取消建房", kind: "secondary", onClick: () => emitIntent({ kind: "connect_leave" }) }],
      });
      return () => bar.close();
    }
  }, [c.enabled, error, waiting]);

  const invite = c.enabled && c.active && !c.lobby_id && !waiting && c.phase !== "creating" && c.phase !== "joining" ? c.invite_lobby : "";
  useEffect(() => {
    if (!invite) return;
    const bar = window.__STTUI?.infobar({
      id: "stt-connect-invite", tone: "info", title: "收到好友的房间邀请",
      message: `房间号 ${invite}`, duration: 0,
      actions: [{ label: "加入", kind: "primary", onClick: () => emitIntent({ kind: "connect_join", value: invite }) }],
    });
    return () => bar?.close();
  }, [invite]);
}

function PanelApp({ snapshot, onClose }: { snapshot: ConfigSnapshot; onClose: () => void }) {
  useConnectFeedback(snapshot);
  const [page, setPage] = useState<Page>(() => {
    const want = window.__SteamToolsStartPage || "";
    window.__SteamToolsStartPage = "";
    return isPage(want) ? want : "tools";
  });
  const [dir, setDir] = useState(0);
  const closeRef = useRef<HTMLButtonElement>(null);
  const bodyRef = useRef<HTMLElement>(null);
  const drag = usePanelDrag();
  const selectPage = (next: Page) => {
    if (next === page) return;
    const order = PAGES.map((item) => item.id);
    setDir(order.indexOf(next) > order.indexOf(page) ? 1 : -1);
    setPage(next);
  };
  gotoPage = (next: string) => {
    if (isPage(next)) selectPage(next);
  };
  useLayoutEffect(() => {
    bodyRef.current?.scrollTo(0, 0);
    // 概览按钮切页后会卸载, 把焦点交给对应的导航项.
    if (dir && document.activeElement === document.body) {
      drag.layer.current?.querySelector<HTMLButtonElement>(".stt-nav-active")?.focus();
    }
  }, [page]);
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    closeRef.current?.focus();
    return () => { if (previous?.isConnected) previous.focus(); };
  }, []);
  useEffect(() => {
    // 面板打开时信息条挪到视口顶部, 别盖住面板右上角.
    document.getElementById("stt-ui-infobars")?.classList.add("stt-ui-infobars-panel");
    return () => { document.getElementById("stt-ui-infobars")?.classList.remove("stt-ui-infobars-panel"); };
  }, []);
  return (
    <div className="stt-dialog-pos" ref={drag.layer}>
      <div className="stt-dialog" role="dialog" aria-modal="true" aria-label="SteamTools 设置">
        <aside className="stt-sidebar">
          <div className="stt-brand" title="SteamTools">
            <svg className="stt-brand-logo" viewBox="0 0 32 32" aria-hidden="true">
              <path fill="none" stroke="currentColor" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round" d="M25 19v4a2 2 0 0 1-2 2H9a2 2 0 0 1-2-2v-4M11 14l5 5 5-5M16 19V7" />
            </svg>
            <span>SteamTools</span>
          </div>
          <SideNav page={page} onSelect={selectPage} />
          <div className="stt-sidebar-footer">
            <NightSky />
            <span title={`版本 v${snapshot.version || "?"}`}>v{snapshot.version || "?"}</span>
          </div>
        </aside>
        <section className="stt-pane">
          <header className={`stt-header${page === "connect" ? " stt-header-connect" : ""}`} title="拖动移动面板, 双击居中" onPointerDown={drag.start} onPointerMove={drag.update} onPointerUp={drag.finish} onPointerCancel={drag.finish} onLostPointerCapture={drag.finish} onDblClick={drag.reset}>
            <h1 className={`stt-title${dir ? " stt-title-anim" : ""}`} key={page}>{pageTitle(page)}</h1>
            {page === "tools" && snapshot.tools.length > 0 && <ToolsSummary snapshot={snapshot} />}
            <div className="stt-header-actions">
              {page === "connect" && snapshot.tools.length ? <ConnectHeader snapshot={snapshot} /> : (
                <span className={`stt-connection${snapshot.channel ? " stt-connection-on" : ""}`}><span className="stt-connection-dot" />{snapshot.channel ? "已连接" : "等待连接"}</span>
              )}
              <button ref={closeRef} type="button" className="stt-close" aria-label="关闭设置" onClick={onClose}>
                <svg className="stt-nav-icon" viewBox="0 0 20 20" aria-hidden="true"><path stroke="currentColor" stroke-width="1.6" stroke-linecap="round" d="M5 5l10 10M15 5 5 15" /></svg>
              </button>
            </div>
          </header>
          <main className={`stt-body${page === "source" ? " stt-body-config" : page === "connect" ? " stt-body-connect" : ""}`} ref={bodyRef}>
            {snapshot.tools.length ? (
              <div key={page} className={`stt-page${dir ? ` stt-page-${dir > 0 ? "next" : "prev"}` : ""}`}>
                <PageBody page={page} snapshot={snapshot} onSelect={selectPage} />
              </div>
            ) : <LoadingState />}
          </main>
        </section>
      </div>
    </div>
  );
}

(function mount() {
  const documentRoot = document;
  const existing = documentRoot.getElementById("stt-panel");
  if (existing) {
    if (!existing.classList.contains("stt-panel-closing")) return "already";
    existing.remove();
  }

  const root = documentRoot.createElement("div");
  root.id = "stt-panel";
  const style = documentRoot.createElement("style");
  style.textContent = css + connectCSS;
  root.appendChild(style);
  (documentRoot.body || documentRoot.documentElement).appendChild(root);

  let setSnapshot: ((snapshot: ConfigSnapshot) => void) | undefined;
  let disposed = false;
  const navRow = window.__SteamToolsNavRow ?? null;
  const onKey = (event: KeyboardEvent) => {
    if (event.key === "Escape") close();
    if (event.key !== "Tab" || !root.contains(document.activeElement)) return;
    const focusable = Array.from(root.querySelectorAll<HTMLElement>('button, input, summary, [tabindex]'))
      .filter(el => el.tabIndex >= 0 && !el.matches(":disabled") && !el.closest("[inert]") && el.getClientRects().length);
    if (!focusable.length) return;
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  };
  const onRootClick = (event: MouseEvent) => {
    if (event.target === root) close();
  };
  const onNavClick = (event: Event) => {
    let target = event.target as Element | null;
    while (target && target !== navRow) {
      if (target.getAttribute("data-stt-nav") !== null) return;
      target = target.parentElement;
    }
    close();
  };
  const cleanup = () => {
    documentRoot.removeEventListener("keydown", onKey, true);
    root.removeEventListener("click", onRootClick);
    navRow?.removeEventListener("click", onNavClick, true);
  };
  function close() {
    if (disposed) return;
    disposed = true;
    window.__SteamToolsWant = false;
    window.__SteamToolsClosed = true;
    window.__SteamToolsClose = null;
    window.__SteamToolsPanel = undefined;
    gotoPage = undefined;
    setSnapshot = undefined;
    cleanup();
    const finish = () => { render(null, root); root.remove(); };
    if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      finish();
      return;
    }
    root.classList.add("stt-panel-closing");
    setTimeout(finish, 150);
  }

  documentRoot.addEventListener("keydown", onKey, true);
  root.addEventListener("click", onRootClick);
  if (navRow) navRow.addEventListener("click", onNavClick, true);
  window.__SteamToolsClose = close;
  window.__SteamToolsIntents = window.__SteamToolsIntents ?? [];
  window.__SteamToolsPanel = { update(snapshot) { setSnapshot?.(snapshot); }, go(page) { gotoPage?.(page); } };

  function App() {
    const [snapshot, update] = useState<ConfigSnapshot>(EMPTY_SNAPSHOT);
    setSnapshot = update;
    return <PanelApp snapshot={snapshot} onClose={close} />;
  }
  render(<App />, root);
  return "opened";
})();
