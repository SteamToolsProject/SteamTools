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

export function EmptyState({ title, detail }: { title: string; detail: string }) {
  return <div className="stt-empty-state"><div className="stt-empty-title">{title}</div><div className="stt-empty-detail">{detail}</div></div>;
}

export function LoadingState() {
  return <div className="stt-loading" role="status">正在读取配置...</div>;
}
