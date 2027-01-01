import { h } from "preact";
import { Icon } from "./ui";

export type Page = "tools" | "source" | "apps" | "lua" | "connect" | "status";

export const PAGES: Array<{ id: Page; label: string; path: string }> = [
  { id: "tools", label: "工具", path: "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM17.5 14v7M14 17.5h7" },
  { id: "source", label: "配置", path: "M3 7h4m4 0h10M3 17h10m4 0h4M11 7a2 2 0 10-4 0 2 2 0 004 0M17 17a2 2 0 10-4 0 2 2 0 004 0" },
  { id: "apps", label: "已添加", path: "M20 7l-8-4-8 4m16 0l-8 4m8-4v10l-8 4m0-10L4 7m8 4v10M4 7v10l8 4" },
  { id: "lua", label: "脚本目录", path: "M3 7a2 2 0 012-2h4l2 2h8a2 2 0 012 2v8a2 2 0 01-2 2H5a2 2 0 01-2-2z" },
  { id: "connect", label: "联机", path: "M12 3a9 9 0 100 18 9 9 0 000-18zM3 12h18M12 3c2.8 3.6 2.8 14.4 0 18M12 3c-2.8 3.6-2.8 14.4 0 18" },
  { id: "status", label: "状态", path: "M2 12h5l3-9 4 18 3-9h5" }
];

export function isPage(value: string): value is Page {
  return PAGES.some((item) => item.id === value);
}

export function SideNav({ page, onSelect }: { page: Page; onSelect: (page: Page) => void }) {
  const active = Math.max(0, PAGES.findIndex((item) => item.id === page));
  return (
    <nav className="stt-nav-list" aria-label="配置分区">
      <span className="stt-nav-indicator" aria-hidden="true" style={{ transform: `translateY(${active * 100}%)` }} />
      {PAGES.map((item) => (
        <button type="button" key={item.id} className={`stt-nav${item.id === page ? " stt-nav-active" : ""}`} aria-current={item.id === page ? "page" : undefined} aria-label={item.label} title={item.label} onClick={() => onSelect(item.id)}>
          <Icon path={item.path} /><span>{item.label}</span>
        </button>
      ))}
    </nav>
  );
}

// 侧栏插画与联机页用同样的像素比例, 矮窗优先留出导航空间.
export function NightSky() {
  return (
    <svg className="stt-sky" viewBox="0 0 88 72" shape-rendering="crispEdges" aria-hidden="true">
      <defs>
        <linearGradient id="stt-dusk" x2="0" y2="1">
          <stop stop-color="#141c28" stop-opacity="0" />
          <stop offset=".74" stop-color="#285178" />
        </linearGradient>
        <path id="stt-pine" d="M0 0h1v3h1v3h1v2H2v2h2v2H3v2h2v3H1v3H0v-3h-4v-3h2v-2h-1v-2h2V8h-1V6h1V3h1z" />
      </defs>
      <path fill="url(#stt-dusk)" d="M0 0h88v72H0z" />
      <path fill="#99d6ff" d="M12 15h1v1h-1zM42 7h1v1h-1zM30 32h1v1h-1zM76 27h1v1h-1zM81 12h1v1h-1zM43 22h1v1h-1zM23 19h1v5h-1zM21 21h5v1h-5z" />
      <path fill="#cef1ff" d="M61 13h5v1h-3v2h-2v6h2v2h2v1h5v-2h2v3h-2v2h-3v1h-7v-1h-2v-2h-2v-3h-1v-5h1v-2h2v-2h3z" />
      <path fill="#426d91" d="M0 42h11v-4h5v-3h5v3h4v3h4v3h9v-2h4v-4h4v-3h4v-3h4v4h4v3h4v3h9v-2h6v-3h11v20H0z" />
      <path fill="#264465" d="M0 37h6v4h6v3h6v4h10v3h21v-2h9v-3h6v-2h10v-4h8v-3h6v35H0z" />
      <path fill="#507fa0" d="M22 51h44v15H22z" />
      <path fill="#93cced" d="M50 52h10v1H50zM45 55h9v1h-9zM32 53h5v1h-5zM51 58h12v1H51zM49 61h5v1h-5z" />
      <g fill="#101c2c">
        <use href="#stt-pine" x="3" y="33" /><use href="#stt-pine" x="12" y="40" />
        <use href="#stt-pine" x="73" y="38" /><use href="#stt-pine" x="82" y="31" />
        <path d="M0 49h17v4h11v3h8v3h6v4h9v2h8v-4h6v-5h4v-5h10v-3h9v24H0zM19 54V44h-2v-2h3v-2h3v-2h3v2h3v2h3v2h-2v10z" />
      </g>
      <path fill="#ffc87c" d="M21 46h2v3h-2zM26 46h2v3h-2z" />
    </svg>
  );
}

export function pageTitle(page: Page): string {
  return PAGES.find((item) => item.id === page)?.label ?? "设置";
}
