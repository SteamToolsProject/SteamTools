//! 配置入口与面板, 走 CDP 注入.

use serde_json::Value;
use stt_config::{ConfigIntent, ConfigSnapshot};

use crate::achievements::{AchievementSession, Editor};
use crate::ui_kit::UiInfobar;
use crate::ui_notice::UiNotice;

/// 一次 tick 最多认这么多条意图; 页面刷再多也没用.
const MAX_INTENTS: usize = 16;

/// 小于这个尺寸不算摆在面前, 1x1 的视图画了也没用.
const MIN_SURFACE: f64 = 400.0;

/// 读一条边长, 读不到当 0.
fn surface_side(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// 每轮短脚本: 补挂入口, 取意图, 报状态.
pub const NAV_TICK_JS: &str = include_str!("../ui/src/navigation.js");

/// 记录库内任意 app 右键, 放行原菜单. 认 app 靠胶囊图 URL.
pub const LIBRARY_MENU_JS: &str = r##"
(function(){
  if(window.__SteamToolsMenuHandler) return "already";
  var d=document;
  function appIdOf(node){
    var e=node;
    for(var up=0; e && up<12; up++, e=e.parentElement){
      var html=e.innerHTML;
      if(!html) continue;
      var m=/(?:assets|apps)\/(\d{3,8})\//.exec(html);
      if(m) return Number(m[1]);
    }
    return 0;
  }
  function onContextMenu(ev){
    var id=appIdOf(ev.target);
    if(!id) return;
    var seq=(window.__SteamToolsMenuSeq||0)+1;
    window.__SteamToolsMenuSeq=seq;
    window.__SteamToolsMenuContext={app_id:id,seq:seq,x:ev.clientX,y:ev.clientY};
  }
  d.addEventListener("contextmenu",onContextMenu,true);
  window.__SteamToolsMenuHandler=onContextMenu;
  return "armed";
})()
"##;

/// 右键菜单里 DLC 那一项: 未解锁给解锁, 已解锁给状态或补全.
fn library_menu_dlc_item(managed: bool, dlc_only: bool, missing_dlc: Option<u32>) -> String {
    if managed {
        return match missing_dlc {
            Some(0) => "addStatus(\"已补全 DLC\");\n  ".to_owned(),
            Some(n) => format!("add(\"补全 DLC ({n})\",\"complete_dlc\");\n  "),
            None => "add(\"补全 DLC\",\"complete_dlc\");\n  ".to_owned(),
        };
    }
    if dlc_only {
        return match missing_dlc {
            Some(0) => "addStatus(\"已解锁 DLC\");\n  ".to_owned(),
            Some(n) => format!("add(\"补充解锁 {n} 个 DLC\",\"complete_dlc\");\n  "),
            None => "add(\"补全 DLC\",\"complete_dlc\");\n  ".to_owned(),
        };
    }
    "add(\"解锁 DLC\",\"complete_dlc\");\n  ".to_owned()
}

/// 在 Steam 已生成的菜单底部追加操作. 找不到原生菜单项时不改 DOM.
/// managed 是整包受管; dlc_only 是只解锁了 DLC 的已拥有主游戏;
/// missing_dlc 是审计出的缺失 DLC 数, None = 还没审出来.
pub fn library_menu_inject_js(
    app_id: u32,
    managed: bool,
    dlc_only: bool,
    missing_dlc: Option<u32>,
    point: Option<(i32, i32)>,
) -> String {
    let point = point.map_or_else(|| "null".to_owned(), |(x, y)| format!("{{x:{x},y:{y}}}"));
    let refresh = if managed || dlc_only {
        "add(\"刷新清单\",\"refresh_app\");\n  "
    } else {
        ""
    };
    let remove = if managed {
        "add(\"移除入库\",\"remove_app\");\n  "
    } else if dlc_only {
        "add(\"移除 DLC 解锁\",\"remove_app\");\n  "
    } else {
        ""
    };
    let unlock = library_menu_dlc_item(managed, dlc_only, missing_dlc);
    let achievements = serde_json::json!(crate::achievement_text("title"));
    format!(
        r##"(function(){{
  var d=document,b=d.body,out={{s:"skip",w:window.innerWidth,h:window.innerHeight}},point={point};
  if(!b||d.visibilityState==="hidden"){{out.s="hidden";return out;}}
  var old=d.querySelector("[data-stt-menu-group]");
  if(old){{out.s="already";return out;}}
  var items=Array.prototype.slice.call(d.querySelectorAll('[role="menuitem"]'));
  items=items.filter(function(e){{
    var r=e.getBoundingClientRect();
    return r.width>=80&&r.height>=16&&r.height<=80;
  }});
  if(point){{
    var parents=[];
    items.forEach(function(item){{
      var parent=item.parentElement;
      if(parent&&parents.indexOf(parent)<0)parents.push(parent);
    }});
    var parent=parents.find(function(candidate){{
      var r=candidate.getBoundingClientRect();
      return r.width>=80&&r.height>=16&&r.height<=1000
        &&point.x>=r.left-48&&point.x<=r.right+48
        &&point.y>=r.top-48&&point.y<=r.bottom+48;
    }});
    if(!parent){{out.s="not-near-pointer";return out;}}
    items=items.filter(function(item){{return item.parentElement===parent;}});
  }}
  if(!items.length){{
    out.s="no-items";
    out.body=String(b.className||"").slice(0,160);
    return out;
  }}
  var sample=items[items.length-1],parent=sample.parentElement;
  if(!parent){{out.s="no-parent";return out;}}
  function popupRoot(node){{
    var root=node;
    for(var current=node.parentElement;current&&current!==b;current=current.parentElement){{
      var style=getComputedStyle(current);
      if(style.position==="absolute"||style.position==="fixed")root=current;
    }}
    return root;
  }}
  function fitPopup(root){{
    var r=root.getBoundingClientRect(),limit=window.innerHeight-8;
    if(r.bottom<=limit||r.height>=window.innerHeight-16)return;
    var top=parseFloat(getComputedStyle(root).top);
    if(isFinite(top))root.style.top=Math.max(8,top-(r.bottom-limit))+"px";
    else{{root.style.top="auto";root.style.bottom="8px";}}
  }}
  function sink(kind){{
    (window.__SteamToolsMenuActions=window.__SteamToolsMenuActions||[]).push({{kind:kind}});
  }}
  function add(label,kind){{
    var row=sample.cloneNode(false);
    if(row.removeAttribute){{row.removeAttribute("id");row.removeAttribute("aria-checked");}}
    row.setAttribute("data-stt-menu-group","1");
    row.setAttribute("role","menuitem");
    row.textContent=label;
    row.addEventListener("click",function(ev){{
      ev.preventDefault();ev.stopPropagation();sink(kind);
    }},true);
    row.addEventListener("keydown",function(ev){{
      if(ev.key==="Enter"||ev.key===" "){{ev.preventDefault();sink(kind);}}
    }},true);
    parent.appendChild(row);
  }}
  function addStatus(label){{
    var row=sample.cloneNode(false);
    if(row.removeAttribute){{row.removeAttribute("id");row.removeAttribute("aria-checked");}}
    row.setAttribute("data-stt-menu-group","1");
    row.setAttribute("role","menuitem");
    row.setAttribute("aria-disabled","true");
    row.textContent=label;
    row.style.opacity="0.55";
    row.style.cursor="default";
    row.addEventListener("click",function(ev){{ev.preventDefault();ev.stopPropagation();}},true);
    parent.appendChild(row);
  }}
  var nativeSep=parent.querySelector('[role="separator"]'),sep;
  if(nativeSep){{sep=nativeSep.cloneNode(false);}}
  else{{
    sep=d.createElement("div");
    sep.setAttribute("role","separator");
    sep.style.cssText="height:1px;margin:4px 8px;background:rgba(255,255,255,.12);";
  }}
  if(sep.removeAttribute)sep.removeAttribute("id");
  sep.setAttribute("data-stt-menu-group","1");
  parent.appendChild(sep);
  {refresh}{unlock}{remove}add({achievements},"edit_achievements");
  add("导出清单包","export_package");
  fitPopup(popupRoot(parent));
  out.s="injected";out.app_id={app_id};out.native_items=items.length;
  return out;
}})()"##
    )
}

/// 菜单动作留在当前 target, 宿主取回后再发 Escape 收起菜单.
pub const LIBRARY_MENU_DRAIN_JS: &str = r##"
(function(){
  var d=document,q=window.__SteamToolsMenuActions||[];
  window.__SteamToolsMenuActions=[];
  var alive=!!d.querySelector("[data-stt-menu-group]")
    &&d.visibilityState!=="hidden";
  return {q:q,alive:alive};
})()
"##;

/// 推受管 app 列表给页面, 右键时即刻判断.
pub fn managed_apps_js(ids: &[u32]) -> String {
    let list: Vec<String> = ids.iter().map(u32::to_string).collect();
    format!("window.__SteamToolsManaged=[{}];", list.join(","))
}

/// 只解锁了 DLC 的主游戏列表, 商店页据此区分整包入库与只写 DLC.
pub fn dlc_only_apps_js(ids: &[u32]) -> String {
    let list: Vec<String> = ids.iter().map(u32::to_string).collect();
    format!("window.__SteamToolsDlcOnly=[{}];", list.join(","))
}

/// 工具关掉时把右键菜单也撤掉.
pub const LIBRARY_MENU_TEARDOWN_JS: &str = r##"
(function(){
  var h=window.__SteamToolsMenuHandler;
  window.__sttAchievements?.close();
  if(h)document.removeEventListener("contextmenu",h,true);
  window.__SteamToolsMenuHandler=null;
  window.__SteamToolsMenuContext=null;
  window.__SteamToolsManaged=[];
  window.__SteamToolsDlcOnly=[];
  return "off";
})()
"##;

/// tick 脚本, `mount_entry` 只在客户端外壳为真.
pub fn nav_tick_js(mount_entry: bool) -> String {
    format!("window.__SteamToolsMountEntry={mount_entry};{NAV_TICK_JS}")
}

/// 打开配置面板.
pub const PANEL_JS: &str = include_str!("../ui/embed/panel.iife.js");

/// 只摘面板留入口, 供同步其他视图.
pub const PANEL_CLOSE_JS: &str = r##"
(function(){
  window.__SteamToolsWant=false;
  var p=document.getElementById("stt-panel");
  if(!p){ window.__SteamToolsClosed=false; return "none"; }
  if(typeof window.__SteamToolsClose==="function"){
    // 走它自己的 shut, 事件监听才解得干净.
    window.__SteamToolsClose();
  }else if(p.remove){
    p.remove();
  }
  window.__SteamToolsClosed=false;
  return "closed";
})()
"##;

/// 关工具时摘入口与面板.
pub const NAV_TEARDOWN_JS: &str = r##"
(function(){
  var d=document,n=0,i;
  var e=d.querySelectorAll("[data-stt-nav]");
  for(i=0;i<e.length;i++){ if(e[i].remove){ e[i].remove(); n++; } }
  if(typeof window.__SteamToolsClose==="function")window.__SteamToolsClose();
  var p=d.getElementById("stt-panel");
  if(p&&p.remove){ p.remove(); n++; }
  window.__SteamToolsNavNodes=window.__SteamToolsNavRow=null;
  window.__SteamToolsOpenLocal=window.__SteamToolsPanel=null;
  window.__SteamToolsReadNav=null;
  window.__SteamToolsLocalAllowed=window.__SteamToolsLocalOpen=false;
  window.__SteamToolsWant=false;
  window.__SteamToolsClosed=false;
  window.__SteamToolsClose=null;
  return n?"removed":"off";
})()
"##;

/// 把快照推给已经打开的面板.
pub fn panel_update_js(snapshot_json: &str) -> String {
    format!(
        "(function(){{var p=window.__SteamToolsPanel;if(!p)return \"no-panel\";\
         p.update({snapshot_json});return \"ok\";}})()"
    )
}

/// 快照序列化; 失败就当没有快照可推.
pub fn snapshot_json(snapshot: &ConfigSnapshot) -> Option<String> {
    serde_json::to_string(snapshot).ok()
}

/// 页面求值接口, ws 和管道共用.
pub(crate) trait EvalTarget {
    fn eval(&mut self, phase: &str, js: &str) -> Result<Value, String>;
}

/// 宿主这侧的面板后端.
pub trait PanelBridge {
    /// 配置页这一层开着没有.
    fn enabled(&mut self) -> bool;
    /// 当前要显示的快照 (面板开着时才要).
    fn snapshot(&mut self) -> Option<ConfigSnapshot>;
    /// 受管 app, 宿主应缓存别每轮扫盘.
    fn managed_apps(&mut self) -> Vec<u32>;
    /// 只解锁了 DLC 的已拥有主游戏.
    fn dlc_only_apps(&mut self) -> Vec<u32> {
        Vec::new()
    }
    /// 受管 app 的缺失 DLC 数; None = 还没审出来 (会顺带触发审计).
    fn missing_dlc(&mut self, _app_id: u32) -> Option<u32> {
        None
    }
    /// 页面发回来的改动.
    fn on_intents(&mut self, intents: &[ConfigIntent]);
    /// 认不出导航行时的候选样本, 供勘察.
    fn on_recon(&mut self, sample: &str);
    fn achievement_session(&mut self, _app_id: u32) -> Option<Box<dyn AchievementSession>> {
        None
    }
    /// 待显示的 Steam 内 UI 提示.
    fn pending_notice(&mut self) -> Option<UiNotice> {
        None
    }
    /// 提示已在页面上弹出来.
    fn on_notice_shown(&mut self, _app_id: u32) {}
    /// 待推到 Steam 视图的信息条.
    fn take_infobars(&mut self) -> Vec<UiInfobar> {
        Vec::new()
    }
}

/// 跨轮次记住的东西: 同一份快照不重复推.
#[derive(Debug, Default)]
pub struct PanelState {
    last_snapshot: std::collections::HashMap<String, ConfigSnapshot>,
    /// 上一轮工具是开着的.
    armed: bool,
    /// 面板是否显示, 全会话一份.
    open: bool,
    /// 由实际显示面板的视图消费, 点击入口的视图可能只负责导航.
    pending_page: Option<&'static str>,
    /// 上一轮视图, 用来挑面板位置.
    views: Vec<ViewInfo>,
    /// 本轮正在收的, 一轮结束顶替 views.
    pending: Vec<ViewInfo>,
    /// 上次推的受管列表, 没变不重推.
    last_managed: std::collections::HashMap<String, Vec<u32>>,
    /// 最近一次受管 App 右键. 只在少数轮次内匹配新出现的菜单 target.
    pending_menu: Option<PendingLibraryMenu>,
    /// 已追加过操作的菜单 target, 继续从里面取回兜底动作.
    active_menu: Option<(String, PendingLibraryMenu)>,
    editor: Option<Editor>,
}

#[derive(Debug, Clone)]
struct PendingLibraryMenu {
    app_id: u32,
    rounds_left: u8,
    source_key: String,
    point: Option<(i32, i32)>,
}

type PendingMenuContext<'a> = (&'a str, u32, Option<(i32, i32)>);

/// 本轮对视图的处理方式.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewRole {
    /// 配置页这一层开着; 关掉时只做收尾.
    pub enabled: bool,
    /// 是否找导航行挂入口, 只有外壳有.
    pub hosts_entry: bool,
}

/// 一个视图上一轮的样子.
#[derive(Debug, Clone)]
struct ViewInfo {
    key: String,
    /// 是否客户端外壳.
    shell: bool,
    showing: bool,
}

impl PanelState {
    /// 新一轮开始: 上一轮收齐的顶替旧的.
    pub fn begin_round(&mut self) {
        if !self.pending.is_empty() {
            self.views = std::mem::take(&mut self.pending);
            self.last_snapshot
                .retain(|id, _| self.views.iter().any(|v| &v.key == id));
            self.last_managed
                .retain(|id, _| self.views.iter().any(|v| &v.key == id));
            if self
                .editor
                .as_ref()
                .is_some_and(|editor| !self.views.iter().any(|v| v.shell && v.key == editor.key))
            {
                self.editor = None;
            }
        }
        self.pending.clear();
        if let Some(menu) = self.pending_menu.as_mut() {
            menu.rounds_left = menu.rounds_left.saturating_sub(1);
            if menu.rounds_left == 0 {
                self.pending_menu = None;
            }
        }
    }

    fn note_view(&mut self, key: &str, shell: bool, showing: bool) {
        self.pending.push(ViewInfo {
            key: key.to_owned(),
            shell,
            showing,
        });
    }

    /// 面板画在哪个视图, 网页视图优先.
    pub(crate) fn owner(&self) -> Option<&str> {
        // 首轮用本轮数据, 不然要白等一轮.
        let seen = if self.views.is_empty() {
            &self.pending
        } else {
            &self.views
        };
        seen.iter()
            .find(|v| !v.shell && v.showing)
            .or_else(|| seen.iter().find(|v| v.shell && v.showing))
            .map(|v| v.key.as_str())
    }

    /// 先收其他视图里的请求, 再交给面板. 不依赖窗口枚举顺序.
    pub(crate) fn owner_last<T>(&self, views: &mut [T], key: impl Fn(&T) -> &str) {
        if let Some(owner) = self.owner() {
            if let Some(i) = views.iter().position(|view| key(view) == owner) {
                views[i..].rotate_left(1);
            }
        }
    }

    fn note_menu_context(&mut self, key: &str, app_id: u32, point: Option<(i32, i32)>) {
        self.pending_menu = Some(PendingLibraryMenu {
            app_id,
            rounds_left: 4,
            source_key: key.to_owned(),
            point,
        });
        self.active_menu = None;
    }

    pub(crate) fn pending_menu(&self) -> Option<PendingMenuContext<'_>> {
        self.pending_menu
            .as_ref()
            .map(|menu| (menu.source_key.as_str(), menu.app_id, menu.point))
    }

    pub(crate) fn activate_menu(&mut self, key: &str, app_id: u32) {
        self.active_menu = self
            .pending_menu
            .take()
            .filter(|menu| menu.app_id == app_id)
            .map(|menu| (key.to_owned(), menu));
    }

    pub(crate) fn active_menu(&self) -> Option<(&str, u32)> {
        self.active_menu
            .as_ref()
            .map(|(key, menu)| (key.as_str(), menu.app_id))
    }

    pub(crate) fn clear_active_menu(&mut self) {
        self.active_menu = None;
    }

    pub(crate) fn request_open(&mut self) {
        self.open = true;
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }
}

impl PanelState {
    fn forget(&mut self, key: &str) {
        self.last_snapshot.remove(key);
    }

    /// 这轮要不要碰页面: 开着就碰; 刚关掉还得再碰一次把入口摘干净.
    pub fn should_run(&mut self, enabled: bool) -> bool {
        let run = enabled || self.armed;
        self.armed = enabled;
        if !enabled {
            self.pending_menu = None;
            self.active_menu = None;
            self.editor = None;
            self.pending_page = None;
            self.open = false;
        }
        run
    }
}

/// 一个目标走完一轮的结果.
pub(crate) struct PanelStepOutcome {
    pub tick: PanelTick,
    /// 这轮刚把面板打开.
    pub opened: bool,
    /// 本文档是否刚报要开面板.
    pub asked: bool,
    /// 要开面板的来源, 供诊断.
    pub asked_why: String,
}

/// 页面名白名单, 拼进 JS 前必须过这里.
fn safe_panel_page(page: &str) -> Option<&'static str> {
    match page {
        "tools" => Some("tools"),
        "source" => Some("source"),
        "apps" => Some("apps"),
        "lua" => Some("lua"),
        "status" => Some("status"),
        "connect" => Some("connect"),
        _ => None,
    }
}

fn panel_create_js(start_page: &str) -> String {
    // 独立打开联机页时也要有信息条, 不依赖商店工具是否开启.
    let start = safe_panel_page(start_page)
        .map(|page| format!("window.__SteamToolsStartPage=\"{page}\";"))
        .unwrap_or_default();
    format!("{start}{};\n{PANEL_JS}", crate::ui_kit::ui_kit_js())
}

fn panel_page_js(page: &str) -> String {
    format!(
        "(function(){{var p=window.__SteamToolsPanel;if(!p||typeof p.go!==\"function\")return \"no-panel\";\
         p.go(\"{page}\");return \"ok\";}})()"
    )
}

// 同一文档复用导航逻辑. 刷新后原函数会消失, 当轮立即恢复.
fn read_panel_tick(
    target: &mut dyn EvalTarget,
    known: bool,
    mount: bool,
    local: bool,
) -> Result<PanelTick, String> {
    let mut script =
        format!("window.__SteamToolsLocalAllowed={local};window.__SteamToolsMountEntry={mount};");
    if known {
        let poll = format!("{script}typeof window.__SteamToolsReadNav==='function'?window.__SteamToolsReadNav():null");
        let value = target.eval("nav_poll", &poll)?;
        if value.is_object() {
            return Ok(parse_panel_tick(&value));
        }
    }
    script.push_str(NAV_TICK_JS);
    Ok(parse_panel_tick(&target.eval("nav_tick", &script)?))
}

/// 一页一轮: 挂入口, 收意图, 开关面板, 推快照.
pub(crate) fn panel_step(
    key: &str,
    target: &mut dyn EvalTarget,
    bridge: &mut dyn PanelBridge,
    state: &mut PanelState,
    role: ViewRole,
) -> Result<PanelStepOutcome, String> {
    if !role.enabled {
        let _ = target.eval("library_menu_teardown", LIBRARY_MENU_TEARDOWN_JS);
        state.last_managed.remove(key);
        let res = target.eval("nav_teardown", NAV_TEARDOWN_JS)?;
        state.forget(key);
        state.open = false;
        return Ok(PanelStepOutcome {
            tick: PanelTick {
                state: res.as_str().unwrap_or("off").to_owned(),
                ..PanelTick::default()
            },
            opened: false,
            asked: false,
            asked_why: String::new(),
        });
    }
    let local = role.hosts_entry && state.owner() == Some(key);
    let known = state.views.iter().any(|v| v.key == key);
    let tick = read_panel_tick(target, known, role.hosts_entry, local)?;
    if tick.fresh {
        state.forget(key);
    }
    if let Some(app_id) = tick.menu_app_id.filter(|_| role.hosts_entry) {
        state.note_menu_context(key, app_id, tick.menu_point);
    }
    if !tick.intents.is_empty() {
        bridge.on_intents(&tick.intents);
    }
    // 同值保存和失败也要让页面结束等待. 分块上传只等最后一块.
    if tick.dropped > 0
        || tick.intents.iter().any(|intent| {
            !matches!(intent, ConfigIntent::ImportPackageChunk { index, total, .. } if index + 1 < *total)
        })
    {
        state.last_snapshot.remove(key);
    }
    if let Some(sample) = tick.recon.as_deref() {
        bridge.on_recon(sample);
    }
    state.note_view(key, role.hosts_entry, tick.showing);
    if let Some(editor) = state.editor.as_mut().filter(|editor| editor.key == key) {
        if !role.hosts_entry || !editor.step(target)? {
            state.editor = None;
        }
    }
    // 提示只在当前可见的视图弹一次, 不在每个窗口各画一份.
    if tick.showing && state.owner() == Some(key) {
        for bar in bridge.take_infobars() {
            let js = crate::ui_kit::ui_infobar_js(&bar);
            let _ = target.eval("ui_infobar", &js);
        }
        if let Some(notice) = bridge.pending_notice() {
            let js = crate::ui_notice::export_done_notice_js(&notice);
            if let Ok(value) = target.eval("ui_notice", &js) {
                if value.as_str() == Some("shown") {
                    bridge.on_notice_shown(notice.app_id);
                }
            }
        }
    }
    // 右键菜单只装外壳, 受管列表没变不重推.
    if role.hosts_entry && tick.mounted() {
        if tick.just_mounted() {
            // 只预备渲染函数, 不提前读配置或创建隐藏面板. 失败仍按普通流程打开.
            let prepare = format!(
                "window.__SteamToolsOpenLocal??=function(page){{window.__SteamToolsStartPage=page;\n{}\n}};true",
                panel_create_js("")
            );
            let _ = target.eval("panel_prepare", &prepare);
        }
        if !tick.menu_armed {
            target.eval("library_menu_install", LIBRARY_MENU_JS)?;
        }
        {
            let ids = bridge.managed_apps();
            if !tick.menu_armed || state.last_managed.get(key) != Some(&ids) {
                target.eval("managed_apps_update", &managed_apps_js(&ids))?;
                state.last_managed.insert(key.to_owned(), ids);
            }
        }
    }
    let mut just_asked = false;
    if tick.want {
        just_asked = !state.open;
        state.pending_page = safe_panel_page(&tick.want_page);
        if tick.fresh && tick.has && state.owner() == Some(key) {
            state.pending_page = None;
        }
        state.open = true;
    }
    if tick.closed {
        state.open = false;
        state.pending_page = None;
    }
    if tick.state == "empty" {
        // 文档还是空壳 (Steam 先建窗口再渲染), 下轮再来.
        state.forget(key);
        return Ok(PanelStepOutcome {
            asked_why: tick.why.clone(),

            tick,
            opened: false,
            asked: just_asked,
        });
    }

    if !state.open {
        // 关掉了就收干净.
        if tick.has {
            target.eval("panel_close", PANEL_CLOSE_JS)?;
        }
        state.forget(key);
        return Ok(PanelStepOutcome {
            asked_why: tick.why.clone(),

            tick,
            opened: false,
            asked: just_asked,
        });
    }

    let owner = state.owner();
    if owner.is_none() || (owner == Some(key) && !tick.showing) {
        // 全 hidden 多半是失焦, 别当成关闭.
        return Ok(PanelStepOutcome {
            asked_why: tick.why.clone(),
            tick,
            opened: false,
            asked: just_asked,
        });
    }
    if owner != Some(key) {
        // 面板要迁到别的视图, 这里收干净.
        if tick.has {
            target.eval("panel_close", PANEL_CLOSE_JS)?;
        }
        state.forget(key);
        return Ok(PanelStepOutcome {
            asked_why: tick.why.clone(),
            tick,
            opened: false,
            asked: just_asked,
        });
    }

    let opened = !tick.has;
    if opened {
        target.eval(
            "panel_create",
            &panel_create_js(state.pending_page.unwrap_or("")),
        )?;
        state.pending_page = None;
    } else if let Some(page) = state.pending_page {
        let result = target.eval("panel_page", &panel_page_js(page))?;
        if result.as_str() != Some("ok") {
            return Ok(PanelStepOutcome {
                asked_why: tick.why.clone(),
                tick,
                opened: false,
                asked: just_asked,
            });
        }
        state.pending_page = None;
    }
    if let Some(snapshot) = bridge.snapshot() {
        // 先比较共享快照, 避免每次轮询都序列化封面.
        if opened || state.last_snapshot.get(key) != Some(&snapshot) {
            let json = snapshot_json(&snapshot).ok_or("面板快照序列化失败")?;
            let result = target.eval("panel_snapshot_update", &panel_update_js(&json))?;
            if result.as_str() == Some("ok") {
                state.last_snapshot.insert(key.to_owned(), snapshot);
            }
        }
    }
    Ok(PanelStepOutcome {
        asked_why: tick.why.clone(),
        tick,
        opened,
        asked: just_asked,
    })
}

/// 一次 tick 的结果.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PanelTick {
    /// empty / already / nav / float, 供日志用.
    pub state: String,
    /// 用户点了入口, 想看面板.
    pub want: bool,
    /// 入口指定的初始页, 空串按默认.
    pub want_page: String,
    /// 用户在这个视图里关掉了面板.
    pub closed: bool,
    /// 来源 click:user 或 click:synthetic.
    pub why: String,
    /// 可见且够大才算摆在面前.
    pub showing: bool,
    /// 库右键菜单已经装过监听了.
    pub menu_armed: bool,
    /// 这一轮新捕获的受管 App 右键上下文.
    pub menu_app_id: Option<u32>,
    /// 右键位置, 同文档回退用.
    pub menu_point: Option<(i32, i32)>,
    /// 面板已经在页面上.
    pub has: bool,
    /// 入口刚在本地创建了空面板, 需要重新推送快照.
    pub fresh: bool,
    pub intents: Vec<ConfigIntent>,
    /// 认不出来被丢掉的条数.
    pub dropped: usize,
    /// 认不出导航行时的候选样本.
    pub recon: Option<String>,
}

impl PanelTick {
    /// 入口挂上了没有 (already 也算挂着).
    pub fn mounted(&self) -> bool {
        matches!(self.state.as_str(), "nav" | "already")
    }

    /// 刚挂上, already 不算.
    pub fn just_mounted(&self) -> bool {
        matches!(self.state.as_str(), "nav")
    }
}

pub fn parse_panel_tick(v: &Value) -> PanelTick {
    let (intents, dropped) = parse_intents(v.get("q"));
    PanelTick {
        state: v
            .get("s")
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_owned(),
        want: v.get("want").and_then(Value::as_bool).unwrap_or(false),
        want_page: v
            .get("want_page")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        closed: v.get("closed").and_then(Value::as_bool).unwrap_or(false),
        why: v
            .get("why")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        // 可见且够大才算, 尺寸按 f64 读.
        menu_armed: v.get("menu").and_then(Value::as_bool).unwrap_or(false),
        menu_app_id: v
            .get("menu_app")
            .and_then(Value::as_u64)
            .and_then(|id| u32::try_from(id).ok())
            .filter(|id| *id > 0),
        menu_point: match (
            v.get("menu_x").and_then(Value::as_i64),
            v.get("menu_y").and_then(Value::as_i64),
        ) {
            (Some(x), Some(y)) => i32::try_from(x).ok().zip(i32::try_from(y).ok()),
            _ => None,
        },
        showing: v.get("vis").and_then(Value::as_bool).unwrap_or(false)
            && surface_side(v, "w") >= MIN_SURFACE
            && surface_side(v, "h") >= MIN_SURFACE,
        has: v.get("has").and_then(Value::as_bool).unwrap_or(false),
        fresh: v.get("fresh").and_then(Value::as_bool).unwrap_or(false),
        intents,
        dropped,
        recon: v
            .get("recon")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    }
}

/// 校验意图数组, 认不出的丢掉.
fn parse_intents(v: Option<&Value>) -> (Vec<ConfigIntent>, usize) {
    let Some(arr) = v.and_then(Value::as_array) else {
        return (Vec::new(), 0);
    };
    let mut out = Vec::new();
    let mut dropped = 0;
    for item in arr.iter().take(MAX_INTENTS) {
        match parse_one(item) {
            Some(intent) => out.push(intent),
            None => dropped += 1,
        }
    }
    dropped += arr.len().saturating_sub(MAX_INTENTS);
    (out, dropped)
}

/// 意图里的 app_id; 负数 / 越界 / 0 都不是合法 app.
fn app_id(item: &Value) -> Option<u32> {
    let id = item.get("app_id")?.as_u64()?;
    u32::try_from(id).ok().filter(|&id| id > 0)
}

fn port_value(item: &Value) -> Option<u16> {
    let port = item.get("port")?.as_u64()?;
    u16::try_from(port).ok().filter(|&port| port != 0)
}

fn parse_one(item: &Value) -> Option<ConfigIntent> {
    let kind = item.get("kind")?.as_str()?;
    let value = item.get("value").and_then(Value::as_str).unwrap_or("");
    match kind {
        "set_tool" => {
            let id = item.get("id")?.as_str()?;
            let on = item.get("on")?.as_bool()?;
            ConfigIntent::set_tool(id, on)
        }
        "set_log_level" => ConfigIntent::set_log_level(value),
        "set_catalog_mode" => ConfigIntent::set_catalog_mode(value),
        "set_catalog_url_template" => ConfigIntent::set_catalog_url_template(value),
        "set_catalog_auto_dlc" => {
            let on = item.get("on")?.as_bool()?;
            Some(ConfigIntent::set_catalog_auto_dlc(on))
        }
        "set_manifest_url" => ConfigIntent::set_manifest_url(value),
        "set_manifest_failover" => {
            let on = item.get("on")?.as_bool()?;
            Some(ConfigIntent::set_manifest_failover(on))
        }
        "set_ipc_forge_mode" => ConfigIntent::set_ipc_forge_mode(value),
        "set_stats_enable_api" => {
            let on = item.get("on")?.as_bool()?;
            Some(ConfigIntent::set_stats_enable_api(on))
        }
        "set_cloud_enabled" => {
            let on = item.get("on")?.as_bool()?;
            Some(ConfigIntent::set_cloud_enabled(on))
        }
        "set_cloud_mode" => ConfigIntent::set_cloud_mode(value),
        "set_cloud_root" => ConfigIntent::set_cloud_root(value),
        "set_inject_enabled" => {
            let on = item.get("on")?.as_bool()?;
            Some(ConfigIntent::set_inject_enabled(on))
        }
        "set_inject_library_x64" => ConfigIntent::set_inject_library_x64(value),
        "set_inject_library_x86" => ConfigIntent::set_inject_library_x86(value),
        "set_connect_mode" => ConfigIntent::set_connect_mode(value),
        "set_connect_bind_port" => ConfigIntent::set_connect_bind_port(port_value(item)?),
        "set_connect_local_port" => ConfigIntent::set_connect_local_port(port_value(item)?),
        "set_connect_room_name" => ConfigIntent::set_connect_room_name(value),
        "set_connect_publish" => {
            let on = item.get("on")?.as_bool()?;
            Some(ConfigIntent::set_connect_publish(on))
        }
        "connect_create" => Some(ConfigIntent::connect_create()),
        "connect_refresh" => Some(ConfigIntent::connect_refresh()),
        "connect_join" => ConfigIntent::connect_join(value),
        "connect_leave" => Some(ConfigIntent::connect_leave()),
        "connect_send_chat" => ConfigIntent::connect_send_chat(value),
        "refresh_app" => ConfigIntent::refresh_app(app_id(item)?),
        "complete_dlc" => ConfigIntent::complete_dlc(app_id(item)?),
        "remove_app" => ConfigIntent::remove_app(app_id(item)?),
        "export_package" => ConfigIntent::export_package(app_id(item)?),
        "open_export_folder" => ConfigIntent::open_export_folder(app_id(item)?),
        "import_package_chunk" => {
            let upload_id = item.get("upload_id")?.as_str()?;
            let name = item.get("name")?.as_str()?;
            let index = u32::try_from(item.get("index")?.as_u64()?).ok()?;
            let total = u32::try_from(item.get("total")?.as_u64()?).ok()?;
            let total_bytes = item.get("total_bytes")?.as_u64()?;
            let data = item.get("data")?.as_str()?;
            ConfigIntent::import_package_chunk(upload_id, name, index, total, total_bytes, data)
        }
        "import_lua" => {
            let arr = item.get("files")?.as_array()?;
            let mut files = Vec::with_capacity(arr.len());
            for f in arr {
                let name = f.get("name")?.as_str()?.to_owned();
                let body = f.get("body")?.as_str()?.to_owned();
                files.push((name, body));
            }
            ConfigIntent::import_lua(files)
        }
        _ => None,
    }
}

/// 从菜单 popup 的本地兜底队列取回白名单动作.
pub(crate) struct LibraryMenuDrain {
    pub intents: Vec<ConfigIntent>,
    pub edit_achievements: bool,
    pub open_tools: bool,
    pub alive: bool,
    pub dropped: usize,
}

pub(crate) fn parse_library_menu_drain(value: &Value, app_id: u32) -> LibraryMenuDrain {
    let alive = value.get("alive").and_then(Value::as_bool).unwrap_or(false);
    let Some(actions) = value.get("q").and_then(Value::as_array) else {
        return LibraryMenuDrain {
            intents: Vec::new(),
            edit_achievements: false,
            open_tools: false,
            alive,
            dropped: 0,
        };
    };
    let mut intents = Vec::new();
    let mut open_tools = false;
    let mut edit_achievements = false;
    let mut dropped = actions.len().saturating_sub(MAX_INTENTS);
    for action in actions.iter().take(MAX_INTENTS) {
        match action.get("kind").and_then(Value::as_str) {
            Some("refresh_app") => {
                if let Some(intent) = ConfigIntent::refresh_app(app_id) {
                    intents.push(intent);
                }
            }
            Some("remove_app") => {
                if let Some(intent) = ConfigIntent::remove_app(app_id) {
                    intents.push(intent);
                }
            }
            Some("complete_dlc") => {
                if let Some(intent) = ConfigIntent::complete_dlc(app_id) {
                    intents.push(intent);
                }
            }
            Some("export_package") => {
                if let Some(intent) = ConfigIntent::export_package(app_id) {
                    intents.push(intent);
                }
            }
            Some("edit_achievements") => edit_achievements = true,
            Some("open_tools") => open_tools = true,
            _ => dropped += 1,
        }
    }
    LibraryMenuDrain {
        intents,
        edit_achievements,
        open_tools,
        alive,
        dropped,
    }
}

pub(crate) fn apply_library_menu_drain(
    value: &Value,
    app_id: u32,
    bridge: &mut dyn PanelBridge,
    state: &mut PanelState,
) -> (bool, usize) {
    let drain = parse_library_menu_drain(value, app_id);
    if drain.edit_achievements && state.editor.is_none() {
        if let Some((_, menu)) = &state.active_menu {
            if app_id != 0 && menu.app_id == app_id {
                if let Some(session) = bridge.achievement_session(app_id) {
                    state.editor = Some(Editor::new(menu.source_key.clone(), app_id, session));
                }
            }
        }
    }
    if !drain.intents.is_empty() {
        bridge.on_intents(&drain.intents);
    }
    if drain.open_tools {
        state.request_open();
    }
    (drain.alive, drain.dropped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use stt_config::ToolId;

    /// 只看面板动作, 库右键那两下无关.
    fn panel_acts(page: &FakePage) -> Vec<&'static str> {
        page.seen
            .iter()
            .copied()
            .filter(|a| !matches!(*a, "menu" | "managed" | "menu_off"))
            .collect()
    }

    /// 测试里的角色速写, 免得每处都展开字段.
    fn role(enabled: bool, hosts_entry: bool) -> ViewRole {
        ViewRole {
            enabled,
            hosts_entry,
        }
    }

    #[test]
    fn tick_reports_state_and_panel_flags() {
        let tick = parse_panel_tick(&json!({"s":"nav","want":true,"has":false,"q":[]}));
        assert_eq!(tick.state, "nav");
        assert!(tick.want);
        assert!(!tick.has);
        assert!(tick.just_mounted());
        assert!(tick.mounted());
    }

    #[test]
    fn connect_intents_are_parsed() {
        let tick = parse_panel_tick(&json!({"q":[
            {"kind":"set_tool","id":"connect","on":true},
            {"kind":"set_connect_mode","value":"tcp"},
            {"kind":"set_connect_bind_port","port":8888},
            {"kind":"set_connect_local_port","port":25565},
            {"kind":"set_connect_room_name","value":"联机房"},
            {"kind":"set_connect_publish","on":false},
            {"kind":"connect_create"},
            {"kind":"connect_refresh"},
            {"kind":"connect_join","value":"123456789012345678"},
            {"kind":"connect_leave"},
            {"kind":"connect_send_chat","value":"hi"}
        ]}));
        assert_eq!(
            tick.intents,
            vec![
                ConfigIntent::SetTool {
                    id: ToolId::Connect,
                    on: true
                },
                ConfigIntent::SetConnectMode("tcp".into()),
                ConfigIntent::SetConnectBindPort(8888),
                ConfigIntent::SetConnectLocalPort(25565),
                ConfigIntent::SetConnectRoomName("联机房".into()),
                ConfigIntent::SetConnectPublish(false),
                ConfigIntent::connect_create(),
                ConfigIntent::connect_refresh(),
                ConfigIntent::connect_join("123456789012345678").unwrap(),
                ConfigIntent::connect_leave(),
                ConfigIntent::connect_send_chat("hi").unwrap(),
            ]
        );
        assert_eq!(tick.dropped, 0);
        let bad = parse_panel_tick(&json!({"q":[
            {"kind":"set_connect_mode","value":"udp"},
            {"kind":"set_connect_bind_port","port":0},
            {"kind":"set_connect_bind_port","port":70000},
            {"kind":"connect_join","value":"abc"},
            {"kind":"connect_send_chat","value":"  "}
        ]}));
        assert!(bad.intents.is_empty());
        assert_eq!(bad.dropped, 5);
    }

    #[test]
    fn clicking_the_connect_entry_opens_the_panel_on_connect_page() {
        let mut page =
            FakePage::new(json!({"s":"already","want":true,"want_page":"connect","has":false}));
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        let out = panel_step("t1", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        assert!(out.opened);
        assert!(panel_acts(&page).contains(&"open_page"));
        assert!(!panel_acts(&page).contains(&"open"));
    }

    #[test]
    fn clicking_the_connect_entry_while_open_switches_page() {
        let mut page = FakePage::new(json!({"s":"already","want":true,"has":false}));
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        panel_step("t1", &mut page, &mut host, &mut state, role(true, true)).unwrap();

        let mut page =
            FakePage::new(json!({"s":"already","want":true,"want_page":"connect","has":true}));
        panel_step("t1", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        assert!(panel_acts(&page).contains(&"go"));
    }

    #[test]
    fn connect_request_reaches_the_visible_panel_in_the_same_round() {
        for mut keys in [["shell", "store"], ["store", "shell"]] {
            let mut host = FakeHost::default();
            let mut state = PanelState::default();
            state.request_open();
            state.note_view("shell", true, true);
            state.note_view("store", false, true);
            state.begin_round();
            state.owner_last(&mut keys, |key| key);
            for key in keys {
                let shell = key == "shell";
                let mut page = FakePage::new(json!({
                    "s": if shell { "already" } else { "guest" },
                    "has": !shell, "want": shell, "want_page": "connect"
                }));
                panel_step(key, &mut page, &mut host, &mut state, role(true, shell)).unwrap();
                assert_eq!(page.seen.contains(&"go"), !shell);
            }
            assert_eq!(state.pending_page, None);
        }
    }

    #[test]
    fn local_open_does_not_recreate_the_panel_and_resends_an_unchanged_snapshot() {
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        let mut entry = FakePage::new(json!({"s":"nav"}));
        panel_step("t", &mut entry, &mut host, &mut state, role(true, true)).unwrap();
        assert!(entry.seen.contains(&"prepare"));
        assert_eq!(host.snapshots, 0);
        for _ in 0..2 {
            state.begin_round();
            let mut page = FakePage::new(json!({
                "s":"already", "want":true, "want_page":"connect", "has":true, "fresh":true
            }));
            panel_step("t", &mut page, &mut host, &mut state, role(true, true)).unwrap();
            assert_eq!(panel_acts(&page), ["tick", "update"]);
        }
    }

    #[test]
    fn a_reloaded_view_recovers_its_navigation_in_one_round() {
        struct Reloaded(Vec<usize>);
        impl EvalTarget for Reloaded {
            fn eval(&mut self, phase: &str, js: &str) -> Result<Value, String> {
                self.0.push(js.len());
                match phase {
                    "nav_poll" => Ok(Value::Null),
                    "nav_tick" => Ok(json!({"s":"nav"})),
                    _ => panic!("unexpected {phase}"),
                }
            }
        }
        let mut view = Reloaded(vec![]);
        let tick = read_panel_tick(&mut view, true, true, true).unwrap();
        assert!(tick.just_mounted());
        assert_eq!(view.0.len(), 2);
        assert!(view.0[0] < 256 && view.0[1] >= NAV_TICK_JS.len());
    }

    #[test]
    fn a_hidden_panel_defers_navigation_until_visible() {
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        state.request_open();
        state.pending_page = Some("connect");
        state.note_view("t", true, true);
        state.begin_round();
        let mut page = FakePage::new(json!({"s":"already","has":true,"vis":false}));
        panel_step("t", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        assert_eq!(host.snapshots, 0);
        assert_eq!(state.pending_page, Some("connect"));
        page.tick["vis"] = json!(true);
        panel_step("t", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        assert!(page.seen.contains(&"go"));
        assert_eq!(state.pending_page, None);
    }

    #[test]
    fn panel_page_is_allowlisted_before_being_embedded() {
        assert!(panel_create_js("connect").starts_with("window.__SteamToolsStartPage=\"connect\";"));
        let default = panel_create_js("");
        assert_eq!(panel_create_js("bogus"), default);
        assert!(default.starts_with(crate::ui_kit::ui_kit_js()));
        assert!(default.ends_with(PANEL_JS));
        assert!(PANEL_JS.contains("stt-connect-feedback"));
        assert!(PANEL_JS.contains("stt-connect-invite"));
        assert!(!PANEL_JS.contains("stt-ct-alert"));
        assert!(!PANEL_JS.contains("stt-ct-invite"));
        assert!(safe_panel_page("connect").is_some());
        assert!(safe_panel_page("bogus").is_none());
    }

    #[test]
    fn tick_reports_new_library_menu_context_once() {
        let tick = parse_panel_tick(&json!({"menu_app":447040,"menu_x":100,"menu_y":200}));

        assert_eq!(tick.menu_app_id, Some(447040));
        assert_eq!(tick.menu_point, Some((100, 200)));
        assert_eq!(parse_panel_tick(&json!({"menu_app":0})).menu_app_id, None);
    }

    #[test]
    fn menu_drain_does_not_fake_keyboard_events_in_the_page() {
        assert!(LIBRARY_MENU_DRAIN_JS.contains("window.__SteamToolsMenuActions=[]"));
        assert!(LIBRARY_MENU_DRAIN_JS.contains("return {q:q,alive:alive}"));
        assert!(!LIBRARY_MENU_DRAIN_JS.contains("KeyboardEvent"));
        assert!(!LIBRARY_MENU_DRAIN_JS.contains("window.close"));
    }

    /// already 是常态, 不能当成"刚挂上"再打一行日志.
    #[test]
    fn already_is_mounted_but_not_news() {
        let tick = parse_panel_tick(&json!({"s":"already"}));
        assert!(tick.mounted());
        assert!(!tick.just_mounted());
    }

    #[test]
    fn intents_are_parsed_and_validated() {
        let tick = parse_panel_tick(&json!({"s":"already","q":[
            {"kind":"set_tool","id":"library_ux","on":false},
            {"kind":"set_log_level","value":"info"}
        ]}));
        assert_eq!(
            tick.intents,
            vec![
                ConfigIntent::SetTool {
                    id: ToolId::LibraryUx,
                    on: false
                },
                ConfigIntent::SetLogLevel("info".into()),
            ]
        );
        assert_eq!(tick.dropped, 0);
    }

    /// 认不出的意图一律丢掉.
    #[test]
    fn unknown_intents_are_dropped() {
        let tick = parse_panel_tick(&json!({"q":[
            {"kind":"exec","value":"calc.exe"},
            {"kind":"set_tool","id":"nope","on":true},
            {"kind":"set_log_level","value":"verbose"},
            {"nope":1}
        ]}));
        assert!(tick.intents.is_empty());
        assert_eq!(tick.dropped, 4);
    }

    #[test]
    fn ipc_forge_mode_intent_is_parsed() {
        let tick = parse_panel_tick(&json!({"q":[
            {"kind":"set_ipc_forge_mode","value":"record"}
        ]}));
        assert_eq!(
            tick.intents,
            vec![ConfigIntent::SetIpcForgeMode("record".into())]
        );
        let bad = parse_panel_tick(&json!({"q":[{"kind":"set_ipc_forge_mode","value":"exploit"}]}));
        assert!(bad.intents.is_empty());
        assert_eq!(bad.dropped, 1);
    }

    #[test]
    fn ecosystem_intents_are_parsed() {
        let tick = parse_panel_tick(&json!({"q":[
            {"kind":"set_stats_enable_api","on":false},
            {"kind":"set_cloud_enabled","on":true},
            {"kind":"set_cloud_mode","value":"local"},
            {"kind":"set_cloud_root","value":"steamtools/saves"},
            {"kind":"set_inject_enabled","on":true},
            {"kind":"set_inject_library_x64","value":"mods/x64.dll"},
            {"kind":"set_inject_library_x86","value":"mods/x86.dll"}
        ]}));
        assert_eq!(
            tick.intents,
            vec![
                ConfigIntent::SetStatsEnableApi(false),
                ConfigIntent::SetCloudEnabled(true),
                ConfigIntent::SetCloudMode("local".into()),
                ConfigIntent::SetCloudRoot("steamtools/saves".into()),
                ConfigIntent::SetInjectEnabled(true),
                ConfigIntent::SetInjectLibraryX64("mods/x64.dll".into()),
                ConfigIntent::SetInjectLibraryX86("mods/x86.dll".into()),
            ]
        );
        assert_eq!(tick.dropped, 0);
        let bad_legacy = parse_panel_tick(
            &json!({"q":[{"kind":"set_cloud_library","value":"cr/cloud_redirect.dll"}]}),
        );
        assert!(bad_legacy.intents.is_empty());
        assert_eq!(bad_legacy.dropped, 1);
        let bad_mode = parse_panel_tick(&json!({"q":[{"kind":"set_cloud_mode","value":"ftp"}]}));
        assert_eq!(bad_mode.dropped, 1);
        // 空 root 表示恢复默认目录, 允许清空.
        let cleared = parse_panel_tick(&json!({"q":[{"kind":"set_cloud_root","value":""}]}));
        assert_eq!(
            cleared.intents,
            vec![ConfigIntent::SetCloudRoot(String::new())]
        );
    }

    #[test]
    fn a_flood_of_intents_is_capped() {
        let q: Vec<Value> = (0..64)
            .map(|_| json!({"kind":"set_log_level","value":"warn"}))
            .collect();
        let tick = parse_panel_tick(&json!({ "q": q }));
        assert_eq!(tick.intents.len(), MAX_INTENTS);
        assert_eq!(tick.dropped, 64 - MAX_INTENTS);
    }

    #[test]
    fn missing_fields_do_not_panic() {
        let tick = parse_panel_tick(&json!({}));
        assert_eq!(tick.state, "none");
        assert!(!tick.mounted());
        assert!(tick.intents.is_empty());
        assert!(tick.recon.is_none());
    }

    #[test]
    fn views_without_navigation_are_not_mounted() {
        for state in ["small", "sparse", "norow"] {
            let tick = parse_panel_tick(&json!({"s":state}));
            assert!(!tick.mounted(), "{state}");
            assert!(!tick.just_mounted(), "{state}");
        }
    }

    #[test]
    fn panel_script_keeps_its_contract() {
        for marker in [
            "__SteamToolsPanel",
            "stt-panel",
            "set_tool",
            "refresh_app",
            "remove_app",
            "import_lua",
            "stt-dropzone",
            "set_catalog_url_template",
        ] {
            assert!(PANEL_JS.contains(marker), "缺少 {marker}");
        }
    }

    /// 内嵌包保留 Steam 原生设置页的中性视觉基线, 不依赖 Steam 私有模块.
    #[test]
    fn panel_bundle_keeps_visual_baseline() {
        for marker in [
            "#1a1a1a",
            "#141414",
            "#66c0f4",
            "#0072c6",
            "Motiva Sans",
            "Consolas",
        ] {
            assert!(PANEL_JS.contains(marker), "缺少 {marker}");
        }
    }

    #[test]
    fn injected_bundle_is_scoped_and_static() {
        assert!(PANEL_JS.matches("#stt-panel").count() >= 10);
        // CSS 压缩后 .stt-body{ 会撞上 body{ 字面量, 这里只排除无作用域的 body 规则.
        assert!(!["}body{", "{body{", ",body{", "`body{"]
            .iter()
            .any(|p| PANEL_JS.contains(p)));
        assert!(!PANEL_JS.contains("fetch("));
        assert!(!PANEL_JS.contains("XMLHttpRequest"));
        assert!(!PANEL_JS.contains("WebSocket"));
        assert!(!PANEL_JS.contains("window.open"));
        assert!(!PANEL_JS.contains("import("));
    }

    #[test]
    fn panel_bundle_keeps_dom_lifecycle_contract() {
        assert!(PANEL_JS.contains("__SteamToolsClose"));
        assert!(PANEL_JS.contains("__SteamToolsClosed"));
        assert!(PANEL_JS.contains("Escape"));
        assert!(PANEL_JS.contains("stt-dialog"));
        assert!(PANEL_JS.contains("stt-close"));
    }

    /// 挑视图要可见且够大, 1x1 不算.
    #[test]
    fn the_tick_reports_what_it_takes_to_pick_a_view() {
        assert!(!parse_panel_tick(&json!({"vis":true,"w":1,"h":1})).showing);
        assert!(parse_panel_tick(&json!({"vis":true,"w":1200,"h":800})).showing);
        assert!(!parse_panel_tick(&json!({"vis":false,"w":1200,"h":800})).showing);
    }

    #[test]
    fn the_dialog_is_shaped_like_steam_settings() {
        assert!(PANEL_JS.contains("SteamTools"));
        assert!(PANEL_JS.contains("stt-brand"));
        for page in ["tools", "source", "apps", "lua", "status", "connect"] {
            assert!(PANEL_JS.contains(page), "缺分区 {page}");
        }
        assert!(PANEL_JS.contains("stt-nav-active"));
    }

    #[test]
    fn panel_bundle_includes_switch_and_focus_styles() {
        assert!(PANEL_JS.contains("stt-toggle"));
        assert!(PANEL_JS.contains("aria-checked"));
        assert!(PANEL_JS.contains("\"switch\""));
        assert!(PANEL_JS.contains("focus-visible"));
        assert!(PANEL_JS.contains("stt-button"));
        assert!(PANEL_JS.contains("stt-input"));
    }

    #[test]
    fn update_script_carries_the_snapshot() {
        let js = panel_update_js("{\"owned_count\":3}");
        assert!(js.contains("__SteamToolsPanel"));
        assert!(js.contains("{\"owned_count\":3}"));
    }

    /// 假页面: 记下宿主发过来的每段脚本, tick 的返回值由测试摆布.
    struct FakePage {
        tick: Value,
        seen: Vec<&'static str>,
    }

    impl FakePage {
        /// 默认就是"摆在用户面前"的视图; 要测隐藏视图的用例自己写 vis/w/h.
        fn new(mut tick: Value) -> Self {
            if let Some(o) = tick.as_object_mut() {
                o.entry("vis").or_insert(json!(true));
                o.entry("w").or_insert(json!(1200));
                o.entry("h").or_insert(json!(800));
            }
            Self {
                tick,
                seen: Vec::new(),
            }
        }
    }

    impl EvalTarget for FakePage {
        fn eval(&mut self, phase: &str, js: &str) -> Result<Value, String> {
            // tick 脚本带一段前缀 (挂不挂入口的开关), 所以按包含判断.
            if js.ends_with(NAV_TICK_JS) || phase == "nav_poll" {
                self.seen.push("tick");
                return Ok(self.tick.clone());
            }
            if phase == "panel_prepare" {
                self.seen.push("prepare");
                return Ok(json!(true));
            }
            if js == PANEL_JS || js.ends_with(PANEL_JS) {
                self.seen
                    .push(if js.starts_with("window.__SteamToolsStartPage=") {
                        "open_page"
                    } else {
                        "open"
                    });
                return Ok(json!("popup"));
            }
            if js.contains("p.go(") {
                self.seen.push("go");
                return Ok(json!("ok"));
            }
            if js == NAV_TEARDOWN_JS {
                self.seen.push("teardown");
                return Ok(json!("removed"));
            }
            if js == PANEL_CLOSE_JS {
                self.seen.push("close");
                return Ok(json!("closed"));
            }
            if js == LIBRARY_MENU_JS {
                self.seen.push("menu");
                return Ok(json!("armed"));
            }
            if js == LIBRARY_MENU_TEARDOWN_JS {
                self.seen.push("menu_off");
                return Ok(json!("off"));
            }
            if js.contains("stt-export-notice") {
                self.seen.push("notice");
                return Ok(json!("shown"));
            }
            if js.contains("stt-ui-infobar") {
                self.seen.push("infobar");
                return Ok(json!("ok"));
            }
            if js.starts_with("window.__SteamToolsManaged=") {
                self.seen.push("managed");
                return Ok(Value::Null);
            }
            self.seen.push("update");
            Ok(json!("ok"))
        }
    }

    #[derive(Default)]
    struct FakeHost {
        /// 算过几次快照, 关着时不该算.
        snapshots: usize,
        note: String,
        got: Vec<ConfigIntent>,
        recon: Vec<String>,
        notice: Option<UiNotice>,
        shown_notice: Option<u32>,
        infobars: Vec<UiInfobar>,
    }

    impl PanelBridge for FakeHost {
        fn achievement_session(&mut self, app_id: u32) -> Option<Box<dyn AchievementSession>> {
            struct TestSession;
            impl AchievementSession for TestSession {
                fn start(&mut self, _: Option<&[usize]>) -> Result<(), String> {
                    Ok(())
                }
                fn poll(&mut self) -> Option<Result<Value, String>> {
                    None
                }
            }
            assert_eq!(app_id, 42);
            Some(Box::new(TestSession))
        }

        fn enabled(&mut self) -> bool {
            true
        }
        fn snapshot(&mut self) -> Option<ConfigSnapshot> {
            self.snapshots += 1;
            Some(ConfigSnapshot::from_state(
                &stt_config::ConfigState::new(),
                std::path::Path::new("C:/steam"),
                "pipe",
                &self.note,
            ))
        }
        fn managed_apps(&mut self) -> Vec<u32> {
            Vec::new()
        }
        fn on_intents(&mut self, intents: &[ConfigIntent]) {
            self.got.extend_from_slice(intents);
        }
        fn on_recon(&mut self, sample: &str) {
            self.recon.push(sample.to_owned());
        }
        fn pending_notice(&mut self) -> Option<UiNotice> {
            self.notice.clone()
        }
        fn on_notice_shown(&mut self, app_id: u32) {
            self.shown_notice = Some(app_id);
            if self.notice.as_ref().is_some_and(|n| n.app_id == app_id) {
                self.notice = None;
            }
        }
        fn take_infobars(&mut self) -> Vec<UiInfobar> {
            std::mem::take(&mut self.infobars)
        }
    }

    #[test]
    fn clicking_the_entry_opens_the_panel_and_fills_it() {
        let mut page = FakePage::new(json!({"s":"already","want":true,"has":false}));
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        let out = panel_step("t1", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        assert!(out.opened);
        assert_eq!(panel_acts(&page), vec!["tick", "open", "update"]);
    }

    /// 内容没变就别推.
    #[test]
    fn an_unchanged_snapshot_is_not_pushed_twice() {
        let mut page = FakePage::new(json!({"s":"already","want":true,"has":true}));
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        panel_step("t1", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        panel_step("t1", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        assert_eq!(panel_acts(&page), vec!["tick", "update", "tick"]);

        host.note = "已保存".into();
        panel_step("t1", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        assert_eq!(panel_acts(&page).last(), Some(&"update"));
    }

    #[test]
    fn unchanged_setting_still_receives_a_snapshot_after_submit() {
        let mut state = PanelState::default();
        let mut host = FakeHost::default();
        let mut page = FakePage::new(json!({"s":"already","want":true,"has":true}));
        panel_step("t", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        let mut submit = FakePage::new(json!({
            "s":"already","has":true,"q":[{"kind":"set_cloud_root","value":""}]
        }));
        panel_step("t", &mut submit, &mut host, &mut state, role(true, true)).unwrap();
        assert_eq!(host.got, [ConfigIntent::SetCloudRoot(String::new())]);
        assert_eq!(panel_acts(&submit), ["tick", "update"]);
    }

    /// 关着时不算快照, 菜单仍要收到受管列表.
    #[test]
    fn closed_panel_only_polls_without_taking_a_snapshot() {
        for menu in [false, true] {
            let mut page = FakePage::new(json!({"s":"already","menu":menu}));
            let mut host = FakeHost::default();
            let mut state = PanelState::default();
            panel_step("shell", &mut page, &mut host, &mut state, role(true, true)).unwrap();
            assert_eq!(panel_acts(&page), ["tick"], "menu={menu}");
            assert_eq!(host.snapshots, 0, "menu={menu}");
            if menu {
                assert!(page.seen.contains(&"managed"));
            }
        }
    }

    /// 窗口刚建出来时 body 是空的, 这轮什么都别做.
    #[test]
    fn an_empty_document_is_left_alone() {
        let mut page = FakePage::new(json!({"s":"empty","want":true,"has":false}));
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        let out = panel_step("t1", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        assert!(!out.opened);
        assert_eq!(panel_acts(&page), vec!["tick"]);
    }

    /// 商店视图在面前时面板要画进它.
    #[test]
    fn the_panel_goes_into_the_view_on_top() {
        let mut state = PanelState::default();
        let mut host = FakeHost::default();

        // 先跑一轮把两个视图的样子收齐 (商店摆在面前).
        state.begin_round();
        let mut shell = FakePage::new(json!({"s":"already","want":true}));
        panel_step("shell", &mut shell, &mut host, &mut state, role(true, true)).unwrap();
        let mut store = FakePage::new(json!({"s":"guest"}));
        panel_step(
            "store",
            &mut store,
            &mut host,
            &mut state,
            role(true, false),
        )
        .unwrap();

        // 下一轮: 面板该落在商店视图, 不该落在外壳.
        state.begin_round();
        let mut shell2 = FakePage::new(json!({"s":"already"}));
        let a = panel_step(
            "shell",
            &mut shell2,
            &mut host,
            &mut state,
            role(true, true),
        )
        .unwrap();
        let mut store2 = FakePage::new(json!({"s":"guest"}));
        let b = panel_step(
            "store",
            &mut store2,
            &mut host,
            &mut state,
            role(true, false),
        )
        .unwrap();
        assert!(!a.opened, "面板落进了会被盖住的客户端文档");
        assert!(b.opened, "面板没落到最上面那个视图");
    }

    /// 商店视图收起来之后, 面板要回到客户端外壳.
    #[test]
    fn the_panel_falls_back_to_the_shell() {
        let mut state = PanelState::default();
        let mut host = FakeHost::default();
        state.begin_round();
        let mut shell = FakePage::new(json!({"s":"already","want":true}));
        panel_step("shell", &mut shell, &mut host, &mut state, role(true, true)).unwrap();
        // 商店视图这轮是隐藏的.
        let mut store = FakePage::new(json!({"s":"guest","vis":false}));
        panel_step(
            "store",
            &mut store,
            &mut host,
            &mut state,
            role(true, false),
        )
        .unwrap();

        state.begin_round();
        let mut shell2 = FakePage::new(json!({"s":"already"}));
        let a = panel_step(
            "shell",
            &mut shell2,
            &mut host,
            &mut state,
            role(true, true),
        )
        .unwrap();
        assert!(a.opened, "商店收起来了, 面板没回到外壳");
    }

    /// Steam 最小化期间所有 CEF 视图都可能暂时报 hidden, 不能把已开的面板当成关闭.
    #[test]
    fn losing_focus_does_not_close_an_open_panel() {
        let mut state = PanelState::default();
        let mut host = FakeHost::default();

        state.begin_round();
        let mut visible = FakePage::new(json!({"s":"already","want":true,"has":false}));
        let opened = panel_step(
            "shell",
            &mut visible,
            &mut host,
            &mut state,
            role(true, true),
        )
        .unwrap();
        assert!(opened.opened);

        // 第一轮失焦时 owner 还可能是上一轮的可见视图.
        state.begin_round();
        let mut hidden_once = FakePage::new(json!({"s":"already","has":true,"vis":false}));
        panel_step(
            "shell",
            &mut hidden_once,
            &mut host,
            &mut state,
            role(true, true),
        )
        .unwrap();

        // 持续 hidden 后 owner 暂时为空, 仍应保持面板, 等 Steam 恢复前台.
        state.begin_round();
        let mut hidden = FakePage::new(json!({"s":"already","has":true,"vis":false}));
        let out = panel_step(
            "shell",
            &mut hidden,
            &mut host,
            &mut state,
            role(true, true),
        )
        .unwrap();
        assert!(!out.opened);
        assert!(!hidden.seen.contains(&"close"), "失焦不应摘掉已开的面板");
    }

    /// SharedJSContext 报 visible 但只有 1x1, 画进去等于没画.
    #[test]
    fn a_pinhole_view_is_never_chosen() {
        let mut state = PanelState::default();
        let mut host = FakeHost::default();
        state.begin_round();
        let mut ctx = FakePage::new(json!({"s":"guest","want":true,"w":1,"h":1}));
        panel_step("ctx", &mut ctx, &mut host, &mut state, role(true, false)).unwrap();
        state.begin_round();
        let mut ctx2 = FakePage::new(json!({"s":"guest","w":1,"h":1}));
        let out = panel_step("ctx", &mut ctx2, &mut host, &mut state, role(true, false)).unwrap();
        assert!(!out.opened, "面板画进了 1x1 的视图");
    }

    /// 库右键对任意 app 都记录, 仍不吃掉 Steam 原菜单.
    #[test]
    fn the_library_menu_preserves_steams_default_action() {
        assert!(!LIBRARY_MENU_JS.contains("managed.indexOf(id)<0"));
        assert!(LIBRARY_MENU_JS.contains("var id=appIdOf(ev.target)"));
        assert!(!LIBRARY_MENU_JS.contains("preventDefault"));
        assert!(LIBRARY_MENU_JS.contains("__SteamToolsMenuContext"));
        // 认 app 靠图片路径, 不靠混淆的类名.
        assert!(LIBRARY_MENU_JS.contains("(?:assets|apps)"));
    }

    #[test]
    fn native_menu_actions_stay_on_the_active_target_until_the_host_drains_them() {
        let js = library_menu_inject_js(42, true, false, None, None);

        assert!(js.contains("[role=\"menuitem\"]"));
        assert!(js.contains("sample.cloneNode(false)"));
        assert!(js.contains("parent.querySelector"));
        assert!(js.contains("fitPopup(popupRoot(parent))"));
        assert!(js.contains("__SteamToolsMenuActions"));
        assert!(!js.contains("window.opener"));
        assert!(!js.contains("window.close()"));
        assert!(!LIBRARY_MENU_DRAIN_JS.contains("window.close()"));
        assert!(!LIBRARY_MENU_DRAIN_JS.contains("KeyboardEvent"));
        assert!(LIBRARY_MENU_DRAIN_JS.contains("return {q:q,alive:alive}"));
        assert!(js.contains("刷新清单"));
        assert!(js.contains(crate::achievement_text("title")));
        assert!(js.contains("导出清单包"));
        assert!(js.contains("移除入库"));
        assert!(js.contains("补全 DLC"));
        assert!(!js.contains("打开 SteamTools"));

        let export_only = library_menu_inject_js(42, false, false, None, None);
        assert!(export_only.contains("导出清单包"));
        assert!(export_only.contains(crate::achievement_text("title")));
        assert!(!export_only.contains("刷新清单"));
        assert!(!export_only.contains("移除入库"));
        // 未受管 (真拥有) 也能解锁 DLC.
        assert!(export_only.contains("解锁 DLC"));
        assert!(export_only.contains("complete_dlc"));

        let dlc_only = library_menu_inject_js(42, false, true, None, None);
        assert!(dlc_only.contains("刷新清单"));
        assert!(dlc_only.contains("移除 DLC 解锁"));
        assert!(dlc_only.contains("补全 DLC"));
        assert!(dlc_only.contains("complete_dlc"));
        assert!(!dlc_only.contains("移除入库"));
    }

    #[test]
    fn library_menu_dlc_item_follows_audit_state() {
        // 未受管: 解锁 DLC.
        let locked = library_menu_inject_js(42, false, false, None, None);
        assert!(locked.contains("add(\"解锁 DLC\",\"complete_dlc\")"));

        // 只解锁 DLC 且没有新 DLC: 状态项, 不再给解锁动作.
        let done = library_menu_inject_js(42, false, true, Some(0), None);
        assert!(done.contains("addStatus(\"已解锁 DLC\")"));
        assert!(!done.contains("complete_dlc"));

        // 只解锁 DLC 但有新 DLC: 补充解锁 N 个.
        let new_dlc = library_menu_inject_js(42, false, true, Some(3), None);
        assert!(new_dlc.contains("add(\"补充解锁 3 个 DLC\",\"complete_dlc\")"));

        // 整包受管且 DLC 齐全: 状态项.
        let full_done = library_menu_inject_js(42, true, false, Some(0), None);
        assert!(full_done.contains("addStatus(\"已补全 DLC\")"));
        assert!(!full_done.contains("complete_dlc"));

        // 整包受管但缺 DLC: 补全 DLC (N).
        let full_missing = library_menu_inject_js(42, true, false, Some(2), None);
        assert!(full_missing.contains("add(\"补全 DLC (2)\",\"complete_dlc\")"));

        // 审计还没出来: 回退到可点的补全.
        let unknown = library_menu_inject_js(42, false, true, None, None);
        assert!(unknown.contains("add(\"补全 DLC\",\"complete_dlc\")"));
    }

    #[test]
    fn achievement_editor_belongs_to_the_library_not_the_popup_or_store() {
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        let mut store = FakePage::new(json!({"s":"already","menu_app":999}));
        panel_step(
            "store",
            &mut store,
            &mut host,
            &mut state,
            role(true, false),
        )
        .unwrap();
        assert_eq!(state.pending_menu(), None);
        state.note_menu_context("library", 42, None);
        state.activate_menu("popup", 42);
        let action = json!({"q":[{"kind":"edit_achievements","app_id":999}]});
        apply_library_menu_drain(&action, 42, &mut host, &mut state);
        state.clear_active_menu();
        assert_eq!(state.editor.as_ref().unwrap().key, "library");
        assert!(host.got.is_empty());
        state.should_run(false);
        assert!(state.editor.is_none());
    }

    #[test]
    fn popup_actions_are_bound_to_the_captured_app() {
        let value = json!({
            "alive": true,
            "q": [
                {"kind": "refresh_app", "app_id": 999},
                {"kind": "edit_achievements", "app_id": 999},
                {"kind": "export_package"},
                {"kind": "complete_dlc"},
                {"kind": "remove_app"},
                {"kind": "open_tools"},
                {"kind": "unknown"}
            ]
        });

        let drain = parse_library_menu_drain(&value, 42);

        assert_eq!(
            drain.intents,
            vec![
                ConfigIntent::RefreshApp(42),
                ConfigIntent::ExportPackage(42),
                ConfigIntent::CompleteDlc(42),
                ConfigIntent::RemoveApp(42)
            ]
        );
        assert!(drain.open_tools);
        assert!(drain.edit_achievements);
        assert!(drain.alive);
        assert_eq!(drain.dropped, 1);
    }

    #[test]
    fn menu_context_expires_before_an_unrelated_later_popup() {
        let mut state = PanelState::default();
        state.note_menu_context("library", 42, Some((10, 20)));

        for _ in 0..4 {
            state.begin_round();
        }

        assert_eq!(state.pending_menu(), None);
    }

    #[test]
    fn tick_reports_whether_menu_is_armed() {
        assert!(parse_panel_tick(&json!({"menu":true})).menu_armed);
        assert!(!parse_panel_tick(&json!({})).menu_armed);
    }

    #[test]
    fn managed_ids_reach_the_page_as_a_literal_array() {
        assert_eq!(
            managed_apps_js(&[7, 42]),
            "window.__SteamToolsManaged=[7,42];"
        );
        assert_eq!(managed_apps_js(&[]), "window.__SteamToolsManaged=[];");
        assert_eq!(
            dlc_only_apps_js(&[7, 42]),
            "window.__SteamToolsDlcOnly=[7,42];"
        );
        assert_eq!(dlc_only_apps_js(&[]), "window.__SteamToolsDlcOnly=[];");
    }

    #[test]
    fn import_lua_intent_is_parsed() {
        let tick = parse_panel_tick(&json!({"q":[
            {"kind":"import_lua","files":[{"name":"570.lua","body":"addappid(570)\n"}]}
        ]}));
        assert_eq!(
            tick.intents,
            vec![
                ConfigIntent::import_lua(vec![("570.lua".into(), "addappid(570)\n".into())])
                    .unwrap()
            ]
        );
    }

    #[test]
    fn app_intents_are_parsed() {
        let tick = parse_panel_tick(&json!({"q":[
            {"kind":"refresh_app","app_id":730},
            {"kind":"complete_dlc","app_id":440},
            {"kind":"remove_app","app_id":440},
            {"kind":"export_package","app_id":730},
            {"kind":"open_export_folder","app_id":730}
        ]}));
        assert_eq!(
            tick.intents,
            vec![
                ConfigIntent::RefreshApp(730),
                ConfigIntent::CompleteDlc(440),
                ConfigIntent::RemoveApp(440),
                ConfigIntent::ExportPackage(730),
                ConfigIntent::OpenExportFolder(730)
            ]
        );
    }

    #[test]
    fn package_chunk_intent_is_parsed() {
        let tick = parse_panel_tick(&json!({"q":[
            {"kind":"import_package_chunk","upload_id":"u1","name":"dir/pack.zip","index":0,"total":2,"total_bytes":10,"data":"QUJD"}
        ]}));
        assert_eq!(
            tick.intents,
            vec![ConfigIntent::import_package_chunk("u1", "pack.zip", 0, 2, 10, "QUJD").unwrap()]
        );
        let bad = parse_panel_tick(&json!({"q":[
            {"kind":"import_package_chunk","upload_id":"u1","name":"pack.txt","index":0,"total":1,"total_bytes":1,"data":"QQ=="}
        ]}));
        assert!(bad.intents.is_empty());
        assert_eq!(bad.dropped, 1);
    }

    #[test]
    fn catalog_intents_are_parsed_separately_from_manifest() {
        let tick = parse_panel_tick(&json!({"q":[
            {"kind":"set_catalog_url_template","value":"https://catalog.test/{app_id}"},
            {"kind":"set_catalog_mode","value":"custom_http"},
            {"kind":"set_manifest_url","value":"wudrm"},
            {"kind":"set_manifest_failover","on":false}
        ]}));

        assert_eq!(tick.intents.len(), 4);
        assert!(matches!(
            tick.intents[1],
            ConfigIntent::SetCatalogMode(stt_config::CatalogMode::CustomHttp)
        ));
        assert_eq!(
            tick.intents[2],
            ConfigIntent::SetManifestUrl("wudrm".into())
        );
        assert_eq!(tick.intents[3], ConfigIntent::SetManifestFailover(false));
    }

    /// app_id 缺失 / 为 0 / 越界都不是合法目标.
    #[test]
    fn bad_app_ids_are_dropped() {
        let tick = parse_panel_tick(&json!({"q":[
            {"kind":"remove_app"},
            {"kind":"remove_app","app_id":0},
            {"kind":"refresh_app","app_id":99999999999u64}
        ]}));
        assert!(tick.intents.is_empty());
        assert_eq!(tick.dropped, 3);
    }

    /// 用户关掉面板 (tick 报 closed), 宿主要认账, 否则会以为还开着, 再也不给开.
    #[test]
    fn closing_lets_it_be_reopened() {
        let mut state = PanelState::default();
        let mut host = FakeHost::default();
        state.begin_round();
        let mut p0 = FakePage::new(json!({"s":"already"}));
        panel_step("shell", &mut p0, &mut host, &mut state, role(true, true)).unwrap();

        state.begin_round();
        let mut p1 = FakePage::new(json!({"s":"already","want":true,"has":false}));
        let out = panel_step("shell", &mut p1, &mut host, &mut state, role(true, true)).unwrap();
        assert!(out.opened);

        state.begin_round();
        let mut p2 = FakePage::new(json!({"s":"already","closed":true,"has":false}));
        panel_step("shell", &mut p2, &mut host, &mut state, role(true, true)).unwrap();

        state.begin_round();
        let mut p3 = FakePage::new(json!({"s":"already","want":true,"has":false}));
        let out = panel_step("shell", &mut p3, &mut host, &mut state, role(true, true)).unwrap();
        assert!(out.opened, "关掉之后再也开不出来了");
    }

    /// 工具关掉要把入口摘干净: 留个点了没反应的入口比没有还糟.
    #[test]
    fn turning_the_tool_off_takes_the_entry_down() {
        let mut page = FakePage::new(json!({"s":"already","want":false,"has":true}));
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        let out = panel_step("t1", &mut page, &mut host, &mut state, role(false, true)).unwrap();
        assert_eq!(panel_acts(&page), vec!["teardown"]);
        assert_eq!(out.tick.state, "removed");
    }

    /// 关掉之后只收尾一轮, 之后别再碰页面.
    #[test]
    fn the_teardown_round_happens_once() {
        let mut state = PanelState::default();
        assert!(state.should_run(true));
        assert!(state.should_run(false));
        assert!(!state.should_run(false));
        assert!(state.should_run(true));
    }

    #[test]
    fn intents_and_recon_reach_the_host() {
        let mut page = FakePage::new(json!({
            "s":"norow","recon":"DIV.foo kids=4",
            "q":[{"kind":"set_tool","id":"catalog_add","on":false}]
        }));
        let mut host = FakeHost::default();
        let mut state = PanelState::default();
        panel_step("t1", &mut page, &mut host, &mut state, role(true, true)).unwrap();
        assert_eq!(
            host.got,
            vec![ConfigIntent::SetTool {
                id: ToolId::CatalogAdd,
                on: false
            }]
        );
        assert_eq!(host.recon, vec!["DIV.foo kids=4"]);
    }

    #[test]
    fn pending_notice_is_shown_once_in_a_visible_view() {
        let mut page = FakePage::new(json!({"s":"already","want":false,"has":false}));
        let mut host = FakeHost {
            notice: Some(UiNotice {
                app_id: 730,
                title: "导出完成".into(),
                headline: "Counter-Strike 2".into(),
                subtitle: "清单包已保存 · 本机 Steam 数据".into(),
                path: r#"E:\Steam\730.zip"#.into(),
                meta: vec!["1 个 manifest".into()],
                warning: String::new(),
            }),
            ..FakeHost::default()
        };
        let mut state = PanelState::default();
        panel_step("t1", &mut page, &mut host, &mut state, role(true, false)).unwrap();
        assert!(page.seen.contains(&"notice"));
        assert_eq!(host.shown_notice, Some(730));
        assert!(host.notice.is_none());

        let mut hidden = FakePage::new(json!({"s":"already","want":false,"has":false,"vis":false}));
        let mut host = FakeHost {
            notice: Some(UiNotice {
                app_id: 730,
                title: "导出完成".into(),
                headline: "Counter-Strike 2".into(),
                subtitle: "清单包已保存 · 本机 Steam 数据".into(),
                path: r#"E:\Steam\730.zip"#.into(),
                meta: vec!["1 个 manifest".into()],
                warning: String::new(),
            }),
            ..FakeHost::default()
        };
        panel_step("t2", &mut hidden, &mut host, &mut state, role(true, false)).unwrap();
        assert!(!hidden.seen.contains(&"notice"));
        assert!(host.notice.is_some());
    }

    #[test]
    fn pending_infobars_are_shown_once_in_a_visible_view() {
        let bar = UiInfobar::new(
            "stt-job-730",
            crate::ui_kit::UiTone::Progress,
            "正在解锁 DLC",
        )
        .message("AppID 730 · 已加入队列")
        .duration(0);
        let mut page = FakePage::new(json!({"s":"already","want":false,"has":false}));
        let mut host = FakeHost {
            infobars: vec![bar.clone()],
            ..FakeHost::default()
        };
        let mut state = PanelState::default();
        panel_step("t1", &mut page, &mut host, &mut state, role(true, false)).unwrap();
        assert!(page.seen.contains(&"infobar"));
        assert!(host.infobars.is_empty());

        let mut hidden = FakePage::new(json!({"s":"already","want":false,"has":false,"vis":false}));
        let mut host = FakeHost {
            infobars: vec![bar],
            ..FakeHost::default()
        };
        panel_step("t2", &mut hidden, &mut host, &mut state, role(true, false)).unwrap();
        assert!(!hidden.seen.contains(&"infobar"));
        assert_eq!(host.infobars.len(), 1);
    }

    #[test]
    fn snapshot_serializes_for_the_page() {
        let state = stt_config::ConfigState::new();
        let snap =
            ConfigSnapshot::from_state(&state, std::path::Path::new("C:/steam"), "pipe", "ok");
        let json = snapshot_json(&snap).unwrap();
        assert!(json.contains("\"config_ui\""), "{json}");
        assert!(json.contains("\"channel\":\"pipe\""), "{json}");
    }
}
