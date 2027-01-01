import type { ComponentChildren, JSX } from "preact";
import { h } from "preact";

export function Icon({ path }: { path: string }) {
  return (
    <svg className="stt-nav-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
      <path d={path} />
    </svg>
  );
}

export function Button({ children, danger = false, primary = false, onClick, disabled = false, className = "" }: {
  children: ComponentChildren;
  danger?: boolean;
  primary?: boolean;
  onClick?: JSX.MouseEventHandler<HTMLButtonElement>;
  disabled?: boolean;
  className?: string;
}) {
  return <button type="button" className={`stt-button${primary ? " stt-button-primary" : ""}${danger ? " stt-button-danger" : ""}${className ? ` ${className}` : ""}`} onClick={onClick} disabled={disabled}>{children}</button>;
}

export function Toggle({ checked, onChange, label, disabled = false }: { checked: boolean; onChange: () => void; label: string; disabled?: boolean }) {
  return (
    <button type="button" role="switch" aria-checked={checked} aria-label={label} aria-disabled={disabled || undefined} disabled={disabled} className={`stt-toggle${checked ? " stt-toggle-on" : ""}`} onClick={onChange}>
      <span className="stt-toggle-knob" />
    </button>
  );
}

export function Segmented({ values, current, labels, label = "选项", disabled = false, onChange }: {
  values: string[];
  current: string;
  labels?: Record<string, string>;
  label?: string;
  disabled?: boolean;
  onChange: (value: string) => void;
}) {
  return (
    <div className="stt-segmented" role="group" aria-label={label}>
      {values.map((value) => <button type="button" key={value} disabled={disabled} className={`stt-segment${value === current ? " stt-segment-active" : ""}`} aria-pressed={value === current} onClick={() => onChange(value)}>{labels?.[value] ?? value}</button>)}
    </div>
  );
}

export function FormRow({ title, detail, control }: {
  title: ComponentChildren;
  detail?: string;
  control?: ComponentChildren;
}) {
  return (
    <div className="stt-row">
      <div className="stt-row-main">
        <div className="stt-row-title" title={typeof title === "string" ? title : undefined}>{title}</div>
        {detail ? <div className="stt-row-detail" title={detail}>{detail}</div> : null}
      </div>
      {control ? <div className="stt-row-control">{control}</div> : null}
    </div>
  );
}

export function FolderArt({ search = false }: { search?: boolean }) {
  return (
    <svg className="stt-folder" aria-hidden="true" viewBox="0 0 64 52" shape-rendering="crispEdges">
      <path fill="#101b2a" d="M8 46h48v3H8z" />
      <path fill="#468bc6" d="M8 15h2v-2h13v2h3v2h26v2h2v25H8z" />
      <path fill="#255580" d="M10 20h42v24H10z" />
      <g className="stt-sheet">
        <path fill="#a0cbe8" d="M19 7h21v3h3v3h3v22H19z" />
        <path fill="#e0f4ff" d="M19 7h19v8h8v16H19z" />
        <path fill="#699ac3" d="M23 12h10v2H23zm0 5h14v2H23zm0 5h9v2h-9z" />
      </g>
      <path fill="#91d9fe" d="M9 28h20v-2h3v-2h24v2h2v5H9z" />
      <path fill="#4eacf0" d="M9 30h21v-2h3v-2h25v7h-1v6h-1v5h-2v2H11v-7h-1v-5H9z" />
      <path fill="#3485ce" d="M11 42h43v-4h2v6h-2v2H11z" />
      <path fill="#d1f3ff" d={search
        ? "M29 30h7v2h2v6h-1v1h2v2h2v2h-4v-2h-2v-1h-6v-2h-2v-6h2zM30 32v6h5v-6z"
        : "M31 30h4v6h4v2h-2v2h-2v2h-4v-2h-2v-2h-2v-2h4z"} />
      <path fill="#88caff" d="M3 23h3v2H3zm50-14h2v6h-2zm-2 2h6v2h-6zM60 35h2v2h-2z" />
      <path fill="#ffcb77" d="M11 4h2v6h-2zM9 6h6v2H9zm50 14h2v2h-2z" />
    </svg>
  );
}

export function EmptyState({ title, detail }: { title: string; detail: string }) {
  return (
    <div className="stt-empty-state" role="status">
      <FolderArt search />
      <div className="stt-empty-title">{title}</div>
      <div className="stt-empty-detail">{detail}</div>
    </div>
  );
}

export function LoadingState() {
  return <div className="stt-loading" role="status">正在读取配置...</div>;
}
