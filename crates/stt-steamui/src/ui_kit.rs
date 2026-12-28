//! Steam 内统一 UI 套件: 弹窗与信息条.
//!
//! 注入到 Steam 各视图 (商店页 / 库 / 主窗口) 的独立脚本, 不依赖面板前端.
//! 配色与面板一致: 深灰底 + Steam 蓝主色, 警告黄 / 危险红.

use serde_json::{json, Value};
use std::sync::OnceLock;

/// 套件版本; 页面里已有同版本就不重复注入.
pub const UI_KIT_VERSION: &str = "1";

/// 弹窗 / 信息条的色调.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiTone {
    Info,
    Progress,
    Success,
    Warning,
    Danger,
}

impl UiTone {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Progress => "progress",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Danger => "danger",
        }
    }
}

/// 按钮点击后推给宿主的意图.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiIntent {
    pub kind: String,
    pub app_id: Option<u32>,
}

impl UiIntent {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            app_id: None,
        }
    }

    pub fn with_app(mut self, app_id: u32) -> Self {
        self.app_id = Some(app_id);
        self
    }
}

/// 弹窗 / 信息条上的按钮.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiAction {
    pub label: String,
    pub kind: Option<String>,
    pub intent: Option<UiIntent>,
    pub close: Option<bool>,
}

impl UiAction {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: None,
            intent: None,
            close: None,
        }
    }

    pub fn primary(mut self) -> Self {
        self.kind = Some("primary".into());
        self
    }

    pub fn secondary(mut self) -> Self {
        self.kind = Some("secondary".into());
        self
    }

    pub fn danger(mut self) -> Self {
        self.kind = Some("danger".into());
        self
    }

    pub fn intent(mut self, intent: UiIntent) -> Self {
        self.intent = Some(intent);
        self
    }

    pub fn keep_open(mut self) -> Self {
        self.close = Some(false);
        self
    }
}

/// 弹窗描述.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiModal {
    pub id: String,
    pub tone: UiTone,
    pub title: String,
    pub headline: Option<String>,
    pub subtitle: Option<String>,
    pub message: Option<String>,
    pub code_label: Option<String>,
    pub code: Option<String>,
    pub meta: Vec<String>,
    pub warning: Option<String>,
    pub actions: Vec<UiAction>,
    pub width: Option<u32>,
}

impl UiModal {
    pub fn new(id: impl Into<String>, tone: UiTone, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            tone,
            title: title.into(),
            headline: None,
            subtitle: None,
            message: None,
            code_label: None,
            code: None,
            meta: Vec::new(),
            warning: None,
            actions: Vec::new(),
            width: None,
        }
    }

    pub fn headline(mut self, text: impl Into<String>) -> Self {
        self.headline = Some(text.into());
        self
    }

    pub fn subtitle(mut self, text: impl Into<String>) -> Self {
        self.subtitle = Some(text.into());
        self
    }

    pub fn message(mut self, text: impl Into<String>) -> Self {
        self.message = Some(text.into());
        self
    }

    pub fn code(mut self, label: impl Into<String>, text: impl Into<String>) -> Self {
        self.code_label = Some(label.into());
        self.code = Some(text.into());
        self
    }

    pub fn meta(mut self, items: Vec<String>) -> Self {
        self.meta = items;
        self
    }

    pub fn warning(mut self, text: impl Into<String>) -> Self {
        self.warning = Some(text.into());
        self
    }

    pub fn action(mut self, action: UiAction) -> Self {
        self.actions.push(action);
        self
    }

    pub fn width(mut self, width: u32) -> Self {
        self.width = Some(width);
        self
    }
}

/// 信息条描述.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiInfobar {
    pub id: String,
    pub tone: UiTone,
    pub title: String,
    pub message: Option<String>,
    /// 毫秒; 0 = 不自动消失.
    pub duration: Option<u32>,
    pub actions: Vec<UiAction>,
}

impl UiInfobar {
    pub fn new(id: impl Into<String>, tone: UiTone, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            tone,
            title: title.into(),
            message: None,
            duration: None,
            actions: Vec::new(),
        }
    }

    pub fn message(mut self, text: impl Into<String>) -> Self {
        self.message = Some(text.into());
        self
    }

    pub fn duration(mut self, ms: u32) -> Self {
        self.duration = Some(ms);
        self
    }

    pub fn action(mut self, action: UiAction) -> Self {
        self.actions.push(action);
        self
    }
}

const UI_KIT_CSS: &str = r##"
.stt-ui-overlay {
  position: fixed;
  inset: 0;
  z-index: 2147483647;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  box-sizing: border-box;
  background: rgba(10, 10, 10, .66);
  color: #dcdcdc;
  font-family: "Motiva Sans", Arial, sans-serif;
  font-size: 14px;
  line-height: 1.5;
  -webkit-font-smoothing: antialiased;
}
.stt-ui-overlay *, .stt-ui-overlay *::before, .stt-ui-overlay *::after { box-sizing: border-box; }
.stt-ui-modal {
  display: flex;
  flex-direction: column;
  width: 480px;
  max-width: 100%;
  max-height: 86vh;
  overflow: hidden;
  border: 1px solid #0f0f0f;
  border-radius: 3px;
  background: #1a1a1a;
  box-shadow: 0 18px 60px rgba(0, 0, 0, .65);
}
.stt-ui-modal-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 16px 20px 14px 24px;
  border-bottom: 1px solid rgba(255, 255, 255, .07);
  background: #1e1e1e;
}
.stt-ui-modal-title {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
  color: #fff;
  font-size: 19px;
  font-weight: 300;
  line-height: 24px;
  letter-spacing: .1px;
}
.stt-ui-icon {
  display: inline-flex;
  width: 20px;
  height: 20px;
  flex: none;
  color: #66c0f4;
}
.stt-ui-icon svg { display: block; width: 20px; height: 20px; }
.stt-ui-tone-progress .stt-ui-icon svg { animation: stt-ui-spin 1s linear infinite; }
.stt-ui-tone-success .stt-ui-icon { color: #a4d007; }
.stt-ui-tone-warning .stt-ui-icon { color: #e8c87e; }
.stt-ui-tone-danger .stt-ui-icon { color: #d94126; }
.stt-ui-close {
  width: 30px;
  height: 30px;
  flex: none;
  padding: 0;
  border: 0;
  border-radius: 2px;
  background: transparent;
  color: rgba(255, 255, 255, .62);
  font: inherit;
  font-size: 21px;
  line-height: 28px;
  cursor: pointer;
}
.stt-ui-close:hover { background: rgba(255, 255, 255, .1); color: #fff; }
.stt-ui-close:focus-visible, .stt-ui-btn:focus-visible, .stt-ui-infobar-close:focus-visible {
  outline: 2px solid #66c0f4;
  outline-offset: 2px;
}
.stt-ui-modal-body {
  padding: 20px 24px 22px;
  overflow-y: auto;
}
.stt-ui-headline {
  color: rgba(255, 255, 255, .92);
  font-size: 15px;
  font-weight: 600;
  line-height: 21px;
  overflow-wrap: anywhere;
}
.stt-ui-sub {
  margin-top: 4px;
  color: rgba(255, 255, 255, .46);
  font-size: 12px;
  line-height: 17px;
  overflow-wrap: anywhere;
}
.stt-ui-message {
  margin-top: 10px;
  color: rgba(255, 255, 255, .78);
  font-size: 13px;
  line-height: 20px;
  overflow-wrap: anywhere;
}
.stt-ui-code-label {
  margin-top: 16px;
  color: rgba(255, 255, 255, .42);
  font-size: 11px;
  font-weight: 600;
  line-height: 16px;
  letter-spacing: .2px;
}
.stt-ui-code {
  margin-top: 5px;
  padding: 10px 12px;
  border: 1px solid rgba(255, 255, 255, .07);
  border-radius: 2px;
  background: #141414;
  color: #bcd8ea;
  font-family: Consolas, "Cascadia Mono", ui-monospace, monospace;
  font-size: 12px;
  line-height: 18px;
  overflow-wrap: anywhere;
  user-select: text;
}
.stt-ui-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 12px;
}
.stt-ui-chip {
  padding: 2px 7px;
  border: 1px solid rgba(255, 255, 255, .16);
  border-radius: 2px;
  color: rgba(255, 255, 255, .62);
  font-size: 11px;
  line-height: 16px;
}
.stt-ui-warning {
  margin-top: 12px;
  padding: 9px 12px;
  border-left: 3px solid #e8c87e;
  background: #24211b;
  color: #e8c87e;
  font-size: 12px;
  line-height: 18px;
  white-space: pre-line;
  overflow-wrap: anywhere;
}
.stt-ui-modal-foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  padding: 14px 24px 16px;
  border-top: 1px solid rgba(255, 255, 255, .07);
  background: #1e1e1e;
}
.stt-ui-btn {
  padding: 6px 13px;
  border: 0;
  border-radius: 2px;
  font: inherit;
  font-size: 12.5px;
  line-height: 17px;
  cursor: pointer;
}
.stt-ui-btn-secondary { background: rgba(255, 255, 255, .1); color: rgba(255, 255, 255, .86); }
.stt-ui-btn-secondary:hover { background: rgba(255, 255, 255, .18); color: #fff; }
.stt-ui-btn-primary { background: #0072c6; color: #fff; font-weight: 600; }
.stt-ui-btn-primary:hover { background: #1480d2; }
.stt-ui-btn-danger { background: rgba(217, 65, 38, .16); color: #f2a49c; }
.stt-ui-btn-danger:hover { background: rgba(217, 65, 38, .55); color: #fff; }
.stt-ui-picker-filter-wrap { position: relative; margin-top: 14px; }
.stt-ui-picker-filter {
  width: 100%;
  padding: 8px 10px 8px 30px;
  border: 1px solid rgba(255, 255, 255, .16);
  border-radius: 2px;
  outline: none;
  background: #202020;
  color: #e8e8e8;
  font: inherit;
  font-size: 12.5px;
  line-height: 17px;
}
.stt-ui-picker-filter::placeholder { color: rgba(255, 255, 255, .32); }
.stt-ui-picker-filter:focus { border-color: #66c0f4; box-shadow: 0 0 0 1px rgba(102, 192, 244, .22); }
.stt-ui-picker-filter-icon {
  position: absolute;
  top: 50%;
  left: 10px;
  width: 14px;
  height: 14px;
  color: rgba(255, 255, 255, .34);
  pointer-events: none;
  transform: translateY(-50%);
}
.stt-ui-picker-filter-icon svg { display: block; width: 14px; height: 14px; }
.stt-ui-picker-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-top: 10px;
}
.stt-ui-picker-count { color: rgba(255, 255, 255, .46); font-size: 12px; line-height: 17px; }
.stt-ui-picker-links { display: flex; flex: none; gap: 2px; }
.stt-ui-picker-link {
  padding: 3px 7px;
  border: 0;
  border-radius: 2px;
  background: transparent;
  color: #66c0f4;
  font: inherit;
  font-size: 12px;
  line-height: 17px;
  cursor: pointer;
}
.stt-ui-picker-link:hover { background: rgba(102, 192, 244, .14); color: #fff; }
.stt-ui-picker-link:focus-visible { outline: 2px solid #66c0f4; outline-offset: 1px; }
.stt-ui-picker-list {
  margin-top: 8px;
  max-height: 46vh;
  overflow: auto;
  border: 1px solid rgba(255, 255, 255, .07);
  border-radius: 2px;
  background: #141414;
  padding: 4px 0;
}
.stt-ui-picker-row {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 8px 12px;
  color: rgba(255, 255, 255, .84);
  font-size: 12.5px;
  line-height: 18px;
  cursor: pointer;
}
.stt-ui-picker-row:hover { background: rgba(255, 255, 255, .05); }
.stt-ui-picker-row input { width: 14px; height: 14px; flex: none; margin: 0; accent-color: #0072c6; }
.stt-ui-picker-name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.stt-ui-picker-id { flex: none; color: rgba(255, 255, 255, .34); font-size: 11.5px; font-variant-numeric: tabular-nums; }
.stt-ui-picker-empty { padding: 18px 12px; color: rgba(255, 255, 255, .46); font-size: 12.5px; text-align: center; }
.stt-ui-picker-foot { margin-top: 8px; color: rgba(255, 255, 255, .42); font-size: 11px; line-height: 16px; }
.stt-ui-foot-note { margin-right: auto; color: rgba(255, 255, 255, .46); font-size: 12px; line-height: 17px; }
.stt-ui-menu {
  position: absolute;
  z-index: 2147483647;
  min-width: 220px;
  max-width: 320px;
  padding: 6px;
  border: 1px solid rgba(255, 255, 255, .08);
  border-radius: 3px;
  background: #1a1a1a;
  box-shadow: 0 10px 30px rgba(0, 0, 0, .55);
  color: #dcdcdc;
  font-family: "Motiva Sans", Arial, sans-serif;
  font-size: 13px;
  line-height: 1.45;
  -webkit-font-smoothing: antialiased;
  animation: stt-ui-menu-in .14s ease-out;
}
.stt-ui-menu-item {
  display: flex;
  align-items: center;
  padding: 8px 10px;
  border-radius: 2px;
  cursor: pointer;
  transition: background .1s;
}
.stt-ui-menu-item:hover, .stt-ui-menu-item:focus-visible { outline: none; background: rgba(255, 255, 255, .08); }
.stt-ui-menu-item-primary:hover, .stt-ui-menu-item-primary:focus-visible { background: rgba(0, 114, 198, .3); }
.stt-ui-menu-text { display: flex; min-width: 0; flex-direction: column; gap: 2px; }
.stt-ui-menu-title { color: rgba(255, 255, 255, .9); font-size: 13px; line-height: 18px; }
.stt-ui-menu-item-primary .stt-ui-menu-title { color: #66c0f4; }
.stt-ui-menu-item-primary:hover .stt-ui-menu-title, .stt-ui-menu-item-primary:focus-visible .stt-ui-menu-title { color: #fff; }
.stt-ui-menu-hint { color: rgba(255, 255, 255, .42); font-size: 11.5px; line-height: 16px; }
.stt-ui-menu-sep { height: 1px; margin: 5px 6px; background: rgba(255, 255, 255, .08); }
@keyframes stt-ui-menu-in { from { opacity: 0; transform: translateY(-4px); } to { opacity: 1; transform: translateY(0); } }
#stt-ui-infobars {
  position: fixed;
  top: 48px;
  right: 16px;
  z-index: 2147483640;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 8px;
  width: 380px;
  max-width: calc(100vw - 32px);
  pointer-events: none;
  font-family: "Motiva Sans", Arial, sans-serif;
  font-size: 13px;
  line-height: 1.45;
  -webkit-font-smoothing: antialiased;
}
#stt-ui-infobars.stt-ui-infobars-panel { top: 8px; }
.stt-ui-infobar {
  position: relative;
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  padding: 10px 12px 10px 14px;
  overflow: hidden;
  border: 1px solid rgba(255, 255, 255, .08);
  border-left: 3px solid #66c0f4;
  border-radius: 3px;
  background: #1e1e1e;
  box-shadow: 0 10px 30px rgba(0, 0, 0, .55);
  color: #dcdcdc;
  pointer-events: auto;
  animation: stt-ui-bar-in .18s ease-out;
}
.stt-ui-infobar *, .stt-ui-infobar *::before, .stt-ui-infobar *::after { box-sizing: border-box; }
.stt-ui-infobar.stt-ui-tone-success { border-left-color: #a4d007; }
.stt-ui-infobar.stt-ui-tone-warning { border-left-color: #e8c87e; }
.stt-ui-infobar.stt-ui-tone-danger { border-left-color: #d94126; }
.stt-ui-infobar .stt-ui-icon { width: 18px; height: 18px; }
.stt-ui-infobar .stt-ui-icon svg { width: 18px; height: 18px; }
.stt-ui-infobar-text { flex: 1; min-width: 0; }
.stt-ui-infobar-title { color: #fff; font-size: 13px; font-weight: 600; line-height: 18px; overflow-wrap: anywhere; }
.stt-ui-infobar-msg {
  display: -webkit-box;
  margin-top: 1px;
  overflow: hidden;
  color: rgba(255, 255, 255, .55);
  font-size: 12px;
  line-height: 17px;
  overflow-wrap: anywhere;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
}
.stt-ui-infobar-actions { display: flex; flex: none; gap: 6px; }
.stt-ui-infobar-actions .stt-ui-btn { padding: 4px 10px; font-size: 12px; line-height: 16px; }
.stt-ui-infobar-close {
  width: 24px;
  height: 24px;
  flex: none;
  padding: 0;
  border: 0;
  border-radius: 2px;
  background: transparent;
  color: rgba(255, 255, 255, .5);
  font: inherit;
  font-size: 17px;
  line-height: 22px;
  cursor: pointer;
}
.stt-ui-infobar-close:hover { background: rgba(255, 255, 255, .1); color: #fff; }
.stt-ui-infobar-progress {
  position: absolute;
  left: 0;
  bottom: 0;
  width: 100%;
  height: 2px;
  background: #66c0f4;
  opacity: .75;
  transform-origin: left center;
  animation: stt-ui-bar-progress linear forwards;
}
.stt-ui-tone-success .stt-ui-infobar-progress { background: #a4d007; }
.stt-ui-tone-warning .stt-ui-infobar-progress { background: #e8c87e; }
.stt-ui-tone-danger .stt-ui-infobar-progress { background: #d94126; }
.stt-ui-infobar-progress-indeterminate {
  position: absolute;
  left: 0;
  bottom: 0;
  width: 100%;
  height: 2px;
  overflow: hidden;
  background: rgba(102, 192, 244, .16);
}
.stt-ui-infobar-progress-indeterminate::after {
  content: "";
  position: absolute;
  top: 0;
  left: 0;
  width: 38%;
  height: 100%;
  background: #66c0f4;
  opacity: .85;
  animation: stt-ui-bar-slide 1.15s ease-in-out infinite;
}
@keyframes stt-ui-bar-in { from { opacity: 0; transform: translateX(14px); } to { opacity: 1; transform: translateX(0); } }
@keyframes stt-ui-bar-progress { from { transform: scaleX(1); } to { transform: scaleX(0); } }
@keyframes stt-ui-bar-slide { from { transform: translateX(-110%); } to { transform: translateX(370%); } }
@keyframes stt-ui-spin { to { transform: rotate(360deg); } }
"##;

const UI_KIT_JS: &str = r##"
(function(){
  if(window.__STTUI && window.__STTUI.version === "1") return "kit";
  var d = document;
  var CSS = __STT_CSS__;
  function ensureStyle(){
    var s = d.getElementById("stt-ui-kit-style");
    if(!s){
      s = d.createElement("style");
      s.id = "stt-ui-kit-style";
      s.textContent = CSS;
      (d.head || d.documentElement).appendChild(s);
    }
  }
  var ICONS = {
    info: '<svg viewBox="0 0 20 20" aria-hidden="true" focusable="false"><circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M10 9v4.6" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><circle cx="10" cy="6.4" r="1" fill="currentColor"/></svg>',
    progress: '<svg viewBox="0 0 20 20" aria-hidden="true" focusable="false"><circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" stroke-opacity=".25" stroke-width="1.6"/><path d="M10 2.5a7.5 7.5 0 0 1 7.5 7.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>',
    success: '<svg viewBox="0 0 20 20" aria-hidden="true" focusable="false"><circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M6.4 10.2l2.3 2.3 4.9-5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>',
    warning: '<svg viewBox="0 0 20 20" aria-hidden="true" focusable="false"><circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M10 6.4v4.6" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><circle cx="10" cy="13.8" r="1" fill="currentColor"/></svg>',
    danger: '<svg viewBox="0 0 20 20" aria-hidden="true" focusable="false"><circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M7.2 7.2l5.6 5.6M12.8 7.2l-5.6 5.6" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>',
    list: '<svg viewBox="0 0 20 20" aria-hidden="true" focusable="false"><path d="M4 5.5h1.6M8 5.5h8M4 10h1.6M8 10h8M4 14.5h1.6M8 14.5h8" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>'
  };
  function el(tag, cls, text){
    var n = d.createElement(tag);
    if(cls) n.className = cls;
    if(text !== undefined && text !== null) n.textContent = text;
    return n;
  }
  function icon(tone){
    var s = el("span", "stt-ui-icon");
    s.innerHTML = ICONS[tone] || ICONS.info;
    return s;
  }
  function toneClass(tone){ return "stt-ui-tone-" + (tone || "info"); }
  function pushIntent(intent){
    if(!intent) return;
    try{ (window.__SteamToolsIntents = window.__SteamToolsIntents || []).push(intent); }catch(e){}
  }
  var modals = {}, bars = {};
  function modal(opts){
    ensureStyle();
    opts = opts || {};
    var id = opts.id || "stt-ui-modal";
    if(modals[id]) modals[id].close();
    var old = d.getElementById(id);
    if(old && old.parentNode) old.parentNode.removeChild(old);
    var tone = opts.tone || "info";
    var wrap = el("div", "stt-ui-overlay " + toneClass(tone));
    wrap.id = id;
    wrap.setAttribute("role", "dialog");
    wrap.setAttribute("aria-modal", "true");
    var titleId = id + "-title";
    wrap.setAttribute("aria-labelledby", titleId);
    var card = el("div", "stt-ui-modal");
    if(opts.width) card.style.width = opts.width + "px";
    var head = el("div", "stt-ui-modal-head");
    var title = el("div", "stt-ui-modal-title");
    title.id = titleId;
    title.appendChild(icon(opts.icon || tone));
    title.appendChild(el("span", "", opts.title || ""));
    var closeX = el("button", "stt-ui-close", "×");
    closeX.type = "button";
    closeX.setAttribute("aria-label", "关闭");
    head.appendChild(title);
    head.appendChild(closeX);
    var body = el("div", "stt-ui-modal-body");
    if(opts.headline) body.appendChild(el("div", "stt-ui-headline", opts.headline));
    if(opts.subtitle) body.appendChild(el("div", "stt-ui-sub", opts.subtitle));
    if(opts.message) body.appendChild(el("div", "stt-ui-message", opts.message));
    if(opts.code){
      if(opts.codeLabel) body.appendChild(el("div", "stt-ui-code-label", opts.codeLabel));
      body.appendChild(el("div", "stt-ui-code", opts.code));
    }
    if(opts.meta && opts.meta.length){
      var meta = el("div", "stt-ui-meta");
      for(var i = 0; i < opts.meta.length; i++) meta.appendChild(el("span", "stt-ui-chip", opts.meta[i]));
      body.appendChild(meta);
    }
    if(opts.warning) body.appendChild(el("div", "stt-ui-warning", opts.warning));
    var foot = el("div", "stt-ui-modal-foot");
    var focusables = [closeX];
    var prevFocus = d.activeElement;
    var closed = false;
    var api = {
      el: wrap,
      card: card,
      body: body,
      foot: foot,
      close: function(){
        if(closed) return;
        closed = true;
        delete modals[id];
        if(wrap.parentNode) wrap.parentNode.removeChild(wrap);
        d.removeEventListener("keydown", onKey, true);
        if(typeof opts.onClose === "function"){ try{ opts.onClose(); }catch(e){} }
        try{ if(prevFocus && prevFocus.focus) prevFocus.focus(); }catch(e){}
      },
      addAction: function(a){
        var btn = el("button", "stt-ui-btn stt-ui-btn-" + (a.kind || "secondary"), a.label || "");
        btn.type = "button";
        btn.onclick = function(ev){
          try{ ev.preventDefault(); ev.stopPropagation(); }catch(e){}
          if(typeof a.onClick === "function") a.onClick(api, ev);
          pushIntent(a.intent);
          if(a.close !== false) api.close();
        };
        foot.appendChild(btn);
        focusables.push(btn);
        return btn;
      }
    };
    function onKey(ev){
      if(ev.key === "Escape"){
        ev.preventDefault();
        ev.stopPropagation();
        api.close();
        return;
      }
      if(ev.key === "Tab"){
        ev.preventDefault();
        ev.stopPropagation();
        var cur = focusables.indexOf(d.activeElement);
        var step = ev.shiftKey ? -1 : 1;
        var next = (cur + step + focusables.length) % focusables.length;
        try{ focusables[next].focus(); }catch(e){}
      }
    }
    if(typeof opts.content === "function"){ try{ opts.content(body, api); }catch(e){} }
    var actions = opts.actions || [];
    for(var j = 0; j < actions.length; j++) api.addAction(actions[j]);
    card.appendChild(head);
    card.appendChild(body);
    card.appendChild(foot);
    wrap.appendChild(card);
    closeX.addEventListener("click", api.close);
    wrap.addEventListener("click", function(ev){
      if(ev.target === wrap && opts.dismissible !== false) api.close();
    });
    d.addEventListener("keydown", onKey, true);
    (d.body || d.documentElement).appendChild(wrap);
    modals[id] = api;
    var focusTarget = closeX;
    for(var k = 0; k < focusables.length; k++){
      if(focusables[k].className.indexOf("stt-ui-btn-primary") >= 0){ focusTarget = focusables[k]; break; }
    }
    if(focusTarget === closeX && focusables.length > 1) focusTarget = focusables[1];
    try{ focusTarget.focus(); }catch(e){}
    return api;
  }
  function closeModal(id){
    var key = id || "stt-ui-modal";
    if(modals[key]) modals[key].close();
  }
  function infobarContainer(){
    var c = d.getElementById("stt-ui-infobars");
    if(!c){
      c = el("div", "");
      c.id = "stt-ui-infobars";
      (d.body || d.documentElement).appendChild(c);
    }
    // 面板开着时挪到视口顶部, 别盖住面板右上角.
    if(c.classList) c.classList.toggle("stt-ui-infobars-panel", !!d.getElementById("stt-panel"));
    return c;
  }
  function infobar(opts){
    ensureStyle();
    opts = opts || {};
    var id = opts.id || "stt-ui-infobar";
    if(bars[id]) bars[id].close();
    var tone = opts.tone || "info";
    var c = infobarContainer();
    var bar = el("div", "stt-ui-infobar " + toneClass(tone));
    bar.setAttribute("data-stt-bar", String(id));
    bar.setAttribute("role", tone === "danger" ? "alert" : "status");
    bar.setAttribute("aria-live", tone === "danger" ? "assertive" : "polite");
    bar.appendChild(icon(tone));
    var text = el("div", "stt-ui-infobar-text");
    text.appendChild(el("div", "stt-ui-infobar-title", opts.title || ""));
    if(opts.message) text.appendChild(el("div", "stt-ui-infobar-msg", opts.message));
    bar.appendChild(text);
    var actions = opts.actions || [];
    if(actions.length){
      var act = el("div", "stt-ui-infobar-actions");
      for(var i = 0; i < actions.length; i++){
        (function(a){
          var btn = el("button", "stt-ui-btn stt-ui-btn-" + (a.kind || "secondary"), a.label || "");
          btn.type = "button";
          btn.onclick = function(ev){
            try{ ev.preventDefault(); ev.stopPropagation(); }catch(e){}
            if(typeof a.onClick === "function") a.onClick(api, ev);
            pushIntent(a.intent);
            if(a.close !== false) api.close();
          };
          act.appendChild(btn);
        })(actions[i]);
      }
      bar.appendChild(act);
    }
    var closeBtn = el("button", "stt-ui-infobar-close", "×");
    closeBtn.type = "button";
    closeBtn.setAttribute("aria-label", "关闭");
    bar.appendChild(closeBtn);
    var duration = opts.duration === undefined ? 4000 : opts.duration;
    var progress = null;
    if(duration > 0){
      progress = el("div", "stt-ui-infobar-progress");
      progress.style.animationDuration = duration + "ms";
      bar.appendChild(progress);
    } else if(tone === "progress"){
      // 进行中: 不定长进度条, 一直走到结果回来.
      bar.appendChild(el("div", "stt-ui-infobar-progress-indeterminate"));
    }
    var timer = null, remaining = duration, startedAt = 0, closed = false, safety = null;
    var api = {
      el: bar,
      close: function(){
        if(closed) return;
        closed = true;
        delete bars[id];
        if(timer) clearTimeout(timer);
        if(safety) clearTimeout(safety);
        if(bar.parentNode) bar.parentNode.removeChild(bar);
        var cont = d.getElementById("stt-ui-infobars");
        if(cont && !cont.children.length && cont.parentNode) cont.parentNode.removeChild(cont);
      }
    };
    function schedule(){
      if(duration <= 0) return;
      startedAt = Date.now();
      timer = setTimeout(api.close, remaining);
    }
    function pause(){
      if(timer){ clearTimeout(timer); timer = null; remaining -= Date.now() - startedAt; if(remaining < 0) remaining = 0; }
      if(progress) progress.style.animationPlayState = "paused";
    }
    function resume(){
      if(closed || timer) return;
      if(remaining <= 0){ api.close(); return; }
      schedule();
      if(progress) progress.style.animationPlayState = "running";
    }
    closeBtn.addEventListener("click", api.close);
    if(duration > 0){
      bar.addEventListener("mouseenter", pause);
      bar.addEventListener("mouseleave", resume);
      if(progress) progress.addEventListener("animationend", api.close);
    }
    if(tone === "progress" && duration <= 0){
      // 兜底: 结果一直没回来也别永远挂着.
      safety = setTimeout(api.close, 300000);
    }
    c.insertBefore(bar, c.firstChild);
    bars[id] = api;
    schedule();
    return api;
  }
  function closeInfobar(id){
    var key = id || "stt-ui-infobar";
    if(bars[key]){ bars[key].close(); return; }
    var c = d.getElementById("stt-ui-infobars");
    if(!c) return;
    var nodes = c.querySelectorAll(".stt-ui-infobar");
    for(var i = 0; i < nodes.length; i++){
      if(nodes[i].getAttribute("data-stt-bar") === String(key) && nodes[i].parentNode) nodes[i].parentNode.removeChild(nodes[i]);
    }
    if(!c.children.length && c.parentNode) c.parentNode.removeChild(c);
  }
  window.__STTUI = {
    version: "1",
    ensureStyle: ensureStyle,
    modal: modal,
    closeModal: closeModal,
    infobar: infobar,
    closeInfobar: closeInfobar
  };
  return "kit";
})()
"##;

/// 套件引导脚本; 页面里已有同版本时直接返回.
pub fn ui_kit_js() -> &'static str {
    static KIT: OnceLock<String> = OnceLock::new();
    KIT.get_or_init(|| {
        let css = serde_json::to_string(UI_KIT_CSS).unwrap_or_else(|_| "\"\"".to_owned());
        UI_KIT_JS.replacen("__STT_CSS__", &css, 1)
    })
}

fn action_json(action: &UiAction) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("label".into(), json!(action.label));
    if let Some(kind) = &action.kind {
        obj.insert("kind".into(), json!(kind));
    }
    if let Some(intent) = &action.intent {
        let mut item = serde_json::Map::new();
        item.insert("kind".into(), json!(intent.kind));
        if let Some(app_id) = intent.app_id {
            item.insert("app_id".into(), json!(app_id));
        }
        obj.insert("intent".into(), Value::Object(item));
    }
    if let Some(close) = action.close {
        obj.insert("close".into(), json!(close));
    }
    Value::Object(obj)
}

fn actions_json(actions: &[UiAction]) -> Vec<Value> {
    actions.iter().map(action_json).collect()
}

/// 弹窗脚本: 引导套件并打开弹窗.
pub fn ui_modal_js(modal: &UiModal) -> String {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(modal.id));
    obj.insert("tone".into(), json!(modal.tone.as_str()));
    obj.insert("title".into(), json!(modal.title));
    if let Some(text) = &modal.headline {
        obj.insert("headline".into(), json!(text));
    }
    if let Some(text) = &modal.subtitle {
        obj.insert("subtitle".into(), json!(text));
    }
    if let Some(text) = &modal.message {
        obj.insert("message".into(), json!(text));
    }
    if let Some(text) = &modal.code_label {
        obj.insert("codeLabel".into(), json!(text));
    }
    if let Some(text) = &modal.code {
        obj.insert("code".into(), json!(text));
    }
    if !modal.meta.is_empty() {
        obj.insert("meta".into(), json!(modal.meta));
    }
    if let Some(text) = &modal.warning {
        obj.insert("warning".into(), json!(text));
    }
    if !modal.actions.is_empty() {
        obj.insert("actions".into(), Value::Array(actions_json(&modal.actions)));
    }
    if let Some(width) = modal.width {
        obj.insert("width".into(), json!(width));
    }
    let data = Value::Object(obj).to_string();
    format!(
        "{}\n;window.__STTUI&&window.__STTUI.modal({data});",
        ui_kit_js()
    )
}

/// 信息条脚本: 引导套件并显示/更新信息条.
pub fn ui_infobar_js(bar: &UiInfobar) -> String {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(bar.id));
    obj.insert("tone".into(), json!(bar.tone.as_str()));
    obj.insert("title".into(), json!(bar.title));
    if let Some(text) = &bar.message {
        obj.insert("message".into(), json!(text));
    }
    if let Some(duration) = bar.duration {
        obj.insert("duration".into(), json!(duration));
    }
    if !bar.actions.is_empty() {
        obj.insert("actions".into(), Value::Array(actions_json(&bar.actions)));
    }
    let data = Value::Object(obj).to_string();
    format!(
        "{}\n;window.__STTUI&&window.__STTUI.infobar({data});",
        ui_kit_js()
    )
}

/// 关掉指定信息条.
pub fn ui_close_infobar_js(id: &str) -> String {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_owned());
    format!("window.__STTUI&&window.__STTUI.closeInfobar({id_json});")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kit_js_carries_theme_and_api() {
        let js = ui_kit_js();
        assert!(js.contains("window.__STTUI"));
        assert!(js.contains("stt-ui-overlay"));
        assert!(js.contains("stt-ui-infobar"));
        assert!(js.contains("#1a1a1a"));
        assert!(js.contains("#1e1e1e"));
        assert!(js.contains("#0072c6"));
        assert!(js.contains("#66c0f4"));
        assert!(js.contains("#e8c87e"));
        assert!(js.contains("#d94126"));
        assert!(js.contains("stt-ui-kit-style"));
        // 右上角堆叠 + 进行中不定长进度条.
        assert!(js.contains("right: 16px"));
        assert!(js.contains("stt-ui-infobar-progress-indeterminate"));
        assert!(js.contains("stt-ui-bar-slide"));
        assert!(js.contains("insertBefore"));
        // 面板打开时信息条上移, 正文最多两行.
        assert!(js.contains("stt-ui-infobars-panel"));
        assert!(js.contains("-webkit-line-clamp"));
        // 下拉菜单 / DLC 选择浮层样式与列表图标.
        assert!(js.contains("stt-ui-menu"));
        assert!(js.contains("stt-ui-menu-item-primary"));
        assert!(js.contains("stt-ui-picker-filter-wrap"));
        assert!(js.contains("stt-ui-foot-note"));
        assert!(js.contains("opts.icon || tone"));
        assert!(js.contains("list: '<svg"));
        // 同版本重复注入直接返回.
        assert!(js.contains("window.__STTUI.version === \"1\""));
    }

    #[test]
    fn modal_js_serializes_fields_and_actions() {
        let modal = UiModal::new("stt-export-notice", UiTone::Warning, "导出完成")
            .headline("Counter-Strike 2")
            .subtitle("清单包已保存")
            .code("导出位置", r#"E:\Steam\x.zip"#)
            .meta(vec!["2 个 manifest".into()])
            .warning("缺少密钥: 999")
            .action(UiAction::new("关闭").secondary())
            .action(
                UiAction::new("打开文件夹")
                    .primary()
                    .intent(UiIntent::new("open_export_folder").with_app(730)),
            );
        let js = ui_modal_js(&modal);
        assert!(js.contains("window.__STTUI.modal("));
        assert!(js.contains(r#""id":"stt-export-notice""#));
        assert!(js.contains(r#""tone":"warning""#));
        assert!(js.contains(r#""title":"导出完成""#));
        assert!(js.contains(r#""headline":"Counter-Strike 2""#));
        assert!(js.contains(r#""codeLabel":"导出位置""#));
        assert!(js.contains(r#""code":"E:\\Steam\\x.zip""#));
        assert!(js.contains(r#""warning":"缺少密钥: 999""#));
        assert!(js.contains(r#""kind":"primary""#));
        assert!(js.contains(r#""intent":{"#));
        assert!(js.contains(r#""kind":"open_export_folder""#));
        assert!(js.contains(r#""app_id":730"#));
        assert!(js.contains(r#""label":"关闭""#));
    }

    #[test]
    fn infobar_js_serializes_tone_and_duration() {
        let bar = UiInfobar::new("stt-job-730", UiTone::Progress, "正在解锁 DLC")
            .message("AppID 730 · 已加入队列")
            .duration(0);
        let js = ui_infobar_js(&bar);
        assert!(js.contains("window.__STTUI.infobar("));
        assert!(js.contains(r#""id":"stt-job-730""#));
        assert!(js.contains(r#""tone":"progress""#));
        assert!(js.contains(r#""title":"正在解锁 DLC""#));
        assert!(js.contains(r#""message":"AppID 730 · 已加入队列""#));
        assert!(js.contains(r#""duration":0"#));
        // 不传 duration 时由页面默认 4 秒.
        let plain = ui_infobar_js(&UiInfobar::new("x", UiTone::Success, "已解锁 DLC"));
        assert!(!plain.contains(r#""duration""#));
    }

    #[test]
    fn close_infobar_js_escapes_id() {
        let js = ui_close_infobar_js("stt-job-730");
        assert!(js.contains(r#"closeInfobar("stt-job-730")"#));
        let bad = ui_close_infobar_js("a\";alert(1);//");
        // 引号被 JSON 转义, 不会提前闭合字符串.
        assert!(bad.contains(r#"closeInfobar("a\";alert(1);//")"#));
    }
}
