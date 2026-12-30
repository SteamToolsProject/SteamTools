import { render } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import css from "./panel.css";
import connectCSS from "./pages/connect.css";
import { ConfigSnapshot, EMPTY_SNAPSHOT, emitIntent } from "./bridge";
import { SideNav, Page, PAGES, isPage, pageTitle } from "./components/nav";
import { PageBody } from "./pages/pages";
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

/// 把目标位置夹到可视区里, 至少留 120px 宽 / 48px 高可见.
function clampPanelPos(el: HTMLElement | null, current: PanelPos, next: PanelPos): PanelPos {
  if (!el) return next;
  const rect = el.getBoundingClientRect();
  const baseLeft = rect.left - current.x;
  const baseTop = rect.top - current.y;
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const keepX = Math.min(120, rect.width);
  const keepY = Math.min(48, rect.height);
  let x = next.x;
  let y = next.y;
  const left = baseLeft + x;
  const top = baseTop + y;
  if (left + rect.width < keepX) x += keepX - (left + rect.width);
  else if (left > vw - keepX) x -= left - (vw - keepX);
  if (top < 0) y -= top;
  else if (top > vh - keepY) y -= top - (vh - keepY);
  return { x, y };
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
  const dialogRef = useRef<HTMLDivElement>(null);
  const bodyRef = useRef<HTMLElement>(null);
  const [pos, setPos] = useState<PanelPos>(() => readPanelPos());
  const drag = useRef<{ id: number; startX: number; startY: number; baseX: number; baseY: number } | null>(null);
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
  useEffect(() => {
    // 还原的位置可能来自更大的窗口, 拉回可视区.
    setPos((current) => clampPanelPos(dialogRef.current, current, current));
  }, []);
  useEffect(() => {
    const onResize = () => setPos((current) => clampPanelPos(dialogRef.current, current, current));
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);
  const onHeaderPointerDown = (event: PointerEvent) => {
    if (event.button !== 0) return;
    const target = event.target as HTMLElement | null;
    if (target && target.closest("button, input, a, select, textarea")) return;
    drag.current = { id: event.pointerId, startX: event.clientX, startY: event.clientY, baseX: pos.x, baseY: pos.y };
    try { (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId); } catch { /* 捕获失败也能拖 */ }
    event.preventDefault();
  };
  const onHeaderPointerMove = (event: PointerEvent) => {
    const d = drag.current;
    if (!d || d.id !== event.pointerId) return;
    const next = { x: d.baseX + (event.clientX - d.startX), y: d.baseY + (event.clientY - d.startY) };
    setPos((current) => clampPanelPos(dialogRef.current, current, next));
  };
  const endDrag = (event: PointerEvent) => {
    const d = drag.current;
    if (!d || d.id !== event.pointerId) return;
    drag.current = null;
    try { (event.currentTarget as HTMLElement).releasePointerCapture(event.pointerId); } catch { /* 已释放 */ }
    setPos((current) => {
      const clamped = clampPanelPos(dialogRef.current, current, current);
      writePanelPos(clamped);
      return clamped;
    });
  };
  const resetPos = () => {
    drag.current = null;
    setPos({ x: 0, y: 0 });
    writePanelPos({ x: 0, y: 0 });
  };
  return (
    <div className="stt-dialog-pos" style={{ transform: `translate(${pos.x}px, ${pos.y}px)` }}>
      <div ref={dialogRef} className="stt-dialog" role="dialog" aria-modal="true" aria-label="SteamTools 设置">
        <aside className="stt-sidebar">
          <div className="stt-brand" title="SteamTools">
            <svg className="stt-brand-logo" viewBox="0 0 256 256" aria-hidden="true">
              <rect width="256" height="256" rx="56" fill="#171a21" />
              <g transform="translate(64,64) scale(5.3333)" fill="none" stroke="#66c0f4" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
                <polyline points="7 10 12 15 17 10" />
                <line x1="12" y1="15" x2="12" y2="3" />
              </g>
            </svg>
          </div>
          <SideNav page={page} onSelect={selectPage} />
          <div className="stt-sidebar-footer" title={`版本 v${snapshot.version || "?"}`}>v{snapshot.version || "?"}</div>
        </aside>
        <section className="stt-pane">
          <header className={`stt-header${page === "connect" ? " stt-header-connect" : ""}`} title="拖动移动面板, 双击居中" onPointerDown={onHeaderPointerDown} onPointerMove={onHeaderPointerMove} onPointerUp={endDrag} onPointerCancel={endDrag} onDblClick={resetPos}>
            <h1 className={`stt-title${dir ? " stt-title-anim" : ""}`} key={page}>
              <span className="stt-drag-grip" aria-hidden="true">
                <svg viewBox="0 0 10 16" fill="currentColor"><circle cx="3" cy="3.5" r="1.1" /><circle cx="7" cy="3.5" r="1.1" /><circle cx="3" cy="8" r="1.1" /><circle cx="7" cy="8" r="1.1" /><circle cx="3" cy="12.5" r="1.1" /><circle cx="7" cy="12.5" r="1.1" /></svg>
              </span>
              {pageTitle(page)}
            </h1>
            <div className="stt-header-actions">
              {page === "connect" && snapshot.tools.length ? <ConnectHeader snapshot={snapshot} /> : (
                <span className={`stt-connection${snapshot.channel ? " stt-connection-on" : ""}`}><span className="stt-connection-dot" />{snapshot.channel ? "已连接" : "等待连接"}</span>
              )}
              <button ref={closeRef} type="button" className="stt-close" aria-label="关闭设置" onClick={onClose}><span aria-hidden="true">×</span></button>
            </div>
          </header>
          <main className={`stt-body${page === "source" ? " stt-body-config" : page === "connect" ? " stt-body-connect" : ""}`} ref={bodyRef}>
            {snapshot.tools.length ? (
              <div key={page} className={`stt-page${dir ? ` stt-page-${dir > 0 ? "next" : "prev"}` : ""}`}>
                <PageBody page={page} snapshot={snapshot} />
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
    const focusable = Array.from(root.querySelectorAll<HTMLElement>('button:not([disabled]), input:not([disabled]), [tabindex]:not([tabindex="-1"])'));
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
