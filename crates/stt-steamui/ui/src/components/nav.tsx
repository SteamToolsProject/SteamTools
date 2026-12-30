import { h } from "preact";
import { Icon } from "./ui";

export type Page = "tools" | "source" | "apps" | "lua" | "connect" | "status";

export const PAGES: Array<{ id: Page; label: string; path: string }> = [
  { id: "tools", label: "工具", path: "M4 8h3m4 0h9M4 16h9m4 0h3M11 8a2 2 0 10-4 0 2 2 0 004 0M17 16a2 2 0 10-4 0 2 2 0 004 0" },
  { id: "source", label: "配置", path: "M4 6h8M16 6h4M14 6h.01M10 12h.01M16 18h.01M4 12h4M12 12h8M4 18h10M18 18h2" },
  { id: "apps", label: "已添加", path: "M20 7l-8-4-8 4m16 0l-8 4m8-4v10l-8 4m0-10L4 7m8 4v10M4 7v10l8 4" },
  { id: "lua", label: "脚本目录", path: "M3 7a2 2 0 012-2h4l2 2h8a2 2 0 012 2v8a2 2 0 01-2 2H5a2 2 0 01-2-2z" },
  { id: "connect", label: "联机", path: "M12 3a9 9 0 100 18 9 9 0 000-18zM3 12h18M12 3c2.8 3.6 2.8 14.4 0 18M12 3c-2.8 3.6-2.8 14.4 0 18" },
  { id: "status", label: "状态", path: "M12 21a9 9 0 100-18 9 9 0 000 18zM12 8h.01M11 12h1v5h1" }
];

export function isPage(value: string): value is Page {
  return PAGES.some((item) => item.id === value);
}

export function SideNav({ page, onSelect }: { page: Page; onSelect: (page: Page) => void }) {
  const active = Math.max(0, PAGES.findIndex((item) => item.id === page));
  return (
    <nav className="stt-nav-list" aria-label="配置分区">
      <span className="stt-nav-indicator" aria-hidden="true" style={{ transform: `translateY(${active * 44}px)` }} />
      {PAGES.map((item) => <button type="button" key={item.id} className={`stt-nav${item.id === page ? " stt-nav-active" : ""}`} aria-current={item.id === page ? "page" : undefined} aria-label={item.label} title={item.label} onClick={() => onSelect(item.id)}><Icon path={item.path} /></button>)}
    </nav>
  );
}

export function pageTitle(page: Page): string {
  return PAGES.find((item) => item.id === page)?.label ?? "设置";
}
