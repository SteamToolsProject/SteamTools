//! 端口通道的 CDP 桥, 向商店页注入并取回点击.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::config_panel::{
    apply_library_menu_drain, library_menu_inject_js, panel_step, EvalTarget, PanelBridge,
    PanelState, ViewRole, LIBRARY_MENU_DRAIN_JS,
};
use crate::store_debug::{cdp_host_port, session_port_live};
use crate::store_inject::{app_id_from_store_path, STORE_INJECT_JS};

pub(crate) const DRAIN_JS: &str = r#"(function(){var p=window.__SteamToolsPending||[];window.__SteamToolsPending=[];return p;})()"#;

/// 商店页一次入库意图 (主击 / 菜单 / DLC 列表 / DLC 确认).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePendingJob {
    pub app_id: u32,
    /// full | game_only | select_dlc
    pub mode: String,
    /// 仅 select_dlc: list 拉候选 / commit 写入.
    pub stage: Option<String>,
    pub dlc_ids: Vec<u32>,
    pub reason: String,
    /// 真拥有的主游戏只解锁 DLC.
    pub dlc_only: bool,
}

impl StorePendingJob {
    pub fn is_dlc_list(&self) -> bool {
        self.mode == "select_dlc" && self.stage.as_deref() == Some("list")
    }

    pub fn is_dlc_commit(&self) -> bool {
        self.mode == "select_dlc" && self.stage.as_deref() != Some("list")
    }
}

/// 商店注入短脚本, 点击只入队列不回传.
pub const CDP_STORE_INJECT_JS: &str = r##"
(function(){
  window.__SteamToolsPending = window.__SteamToolsPending || [];
  window.__SteamToolsManaged = window.__SteamToolsManaged || [];
  window.__SteamToolsDlcOnly = window.__SteamToolsDlcOnly || [];
  var href = String(location.href||"");
  var m = String(location.pathname||"").match(/^\/(?:agecheck\/)?app\/(\d+)(?:\/|$)/);
  var appId = m ? m[1] : null;
  if(!appId) return "no-appid";
  function isManaged(){
    var list = window.__SteamToolsManaged || [];
    var id = Number(appId);
    for(var i=0;i<list.length;i++){ if(Number(list[i])===id) return true; }
    return false;
  }
  function isDlcOnly(){
    var list = window.__SteamToolsDlcOnly || [];
    var id = Number(appId);
    for(var i=0;i<list.length;i++){ if(Number(list[i])===id) return true; }
    return false;
  }
  function isOwnedUi(){
    return !!document.querySelector(".game_area_already_owned,.game_area_already_owned_ctn,.already_in_library");
  }
  function anchorHost(){
    var games = document.querySelectorAll(".game_area_purchase_game");
    for(var i=0;i<games.length;i++){
      var g = games[i];
      if(String(g.className).indexOf("demo_above_purchase") >= 0) continue;
      if(g.closest && (g.closest(".demo_above_purchase") || g.closest("[data-ds-bundleid]"))) continue;
      var cart = g.querySelector(".btn_addtocart");
      if(cart && cart.parentElement) return cart.parentElement;
      var bg = g.querySelector(".game_purchase_action_bg");
      if(bg) return bg;
    }
    var c = document.querySelector(".btn_addtocart");
    return (c && c.parentElement)
        || document.querySelector(".game_purchase_action_bg")
        || document.querySelector(".game_purchase_action");
  }
  function toFixed(el){
    el.style.position="fixed"; el.style.right="24px"; el.style.bottom="88px";
    el.style.marginLeft="0"; el.style.zIndex="2147483647";
    el.style.boxShadow="0 2px 8px rgba(0,0,0,.45)";
    el.setAttribute("data-stt-fallback","1");
  }
  function toInline(el){
    el.style.position=""; el.style.right=""; el.style.bottom="";
    el.style.marginLeft="2px"; el.style.zIndex=""; el.style.boxShadow="";
    el.removeAttribute("data-stt-fallback");
  }
  function closeMenu(){
    var mnu=document.getElementById("stt-store-menu");
    if(mnu && mnu.parentNode) mnu.parentNode.removeChild(mnu);
  }
  // Steam 原生按钮靠外层 a.btn_* + 内层 span 出渐变/高度; 不要改外层 display.
  function setLabel(wrap, text, withChev){
    wrap.innerHTML="";
    var shell=document.createElement("span");
    shell.style.cssText="display:inline-flex;align-items:center;gap:0;";
    var main=document.createElement("span");
    main.setAttribute("data-stt-main","1");
    main.textContent=text;
    shell.appendChild(main);
    if(withChev){
      var chev=document.createElement("span");
      chev.setAttribute("data-stt-chev","1");
      chev.setAttribute("aria-label","更多添加选项");
      // 小三角, 跟主文案同一行; 左边一条淡分隔, 不另起一块底色.
      chev.innerHTML="&#9662;";
      chev.style.cssText="margin-left:7px;padding-left:7px;border-left:1px solid rgba(255,255,255,.22);font-size:11px;line-height:1;opacity:.92;";
      shell.appendChild(chev);
    }
    wrap.appendChild(shell);
    return {main:main, chev:wrap.querySelector("[data-stt-chev]")};
  }
  function setBusy(wrap, text){
    closeMenu();
    wrap.setAttribute("data-stt-busy","1");
    wrap.className="btn_grey_steamui btn_medium";
    wrap.style.cursor="default";
    wrap.onclick=null;
    setLabel(wrap, text, false);
  }
  function enqueue(mode, stage, dlcIds, reason, dlcOnly){
    var item={app_id:Number(appId),mode:mode||"full",reason:reason||"store_btn",href:href,ts:Date.now()};
    if(stage) item.stage=stage;
    if(dlcIds && dlcIds.length) item.dlc_ids=dlcIds;
    if(dlcOnly) item.dlc_only=true;
    window.__SteamToolsPending.push(item);
  }
  // 统一信息条: 点击后立刻给正向反馈, 结果由宿主回写同 id 覆盖.
  function appName(){
    var n=document.querySelector("#appHubAppName,.apphub_AppName");
    return n && n.textContent ? String(n.textContent).trim() : "";
  }
  function jobBar(tone, title, detail, duration){
    try{
      if(window.__STTUI && window.__STTUI.infobar){
        var name=appName();
        var head=name ? (name+" · AppID "+appId) : ("AppID "+appId);
        window.__STTUI.infobar({id:"stt-job-"+appId, tone:tone, title:title, message:detail ? (head+" · "+detail) : head, duration:duration});
      }
    }catch(e){}
  }
  function openMenu(wrap, dlcOnly){
    closeMenu();
    if(wrap.getAttribute("data-stt-busy")) return;
    try{ if(window.__STTUI && window.__STTUI.ensureStyle) window.__STTUI.ensureStyle(); }catch(e){}
    var menu=document.createElement("div");
    menu.id="stt-store-menu";
    menu.className="stt-ui-menu";
    menu.setAttribute("data-stt-store-menu","1");
    menu.setAttribute("role","menu");
    function addItem(title, hint, fn, primary){
      var row=document.createElement("div");
      row.className="stt-ui-menu-item"+(primary?" stt-ui-menu-item-primary":"");
      row.setAttribute("role","menuitem");
      row.tabIndex=0;
      var text=document.createElement("span");
      text.className="stt-ui-menu-text";
      var t=document.createElement("span");
      t.className="stt-ui-menu-title";
      t.textContent=title;
      text.appendChild(t);
      if(hint){
        var h=document.createElement("span");
        h.className="stt-ui-menu-hint";
        h.textContent=hint;
        text.appendChild(h);
      }
      row.appendChild(text);
      function run(ev){
        try{ev.preventDefault();ev.stopPropagation();}catch(e){}
        closeMenu();
        fn();
      }
      row.onclick=run;
      row.onkeydown=function(ev){ if(ev.key==="Enter"||ev.key===" ") run(ev); };
      menu.appendChild(row);
    }
    function addSep(){
      var sep=document.createElement("div");
      sep.className="stt-ui-menu-sep";
      menu.appendChild(sep);
    }
    if(dlcOnly){
      addItem("解锁全部 DLC","自动识别并解锁全部 DLC",function(){ enqueue("full",null,null,"store_menu",true); setBusy(wrap,"已排队"); jobBar("progress","正在解锁 DLC","已加入队列",0); },true);
      addSep();
      addItem("选择 DLC…","手动勾选要解锁的 DLC",function(){ enqueue("select_dlc","list",null,"store_dlc",true); setBusy(wrap,"加载 DLC…"); jobBar("progress","正在读取 DLC 列表","",0); });
    } else {
      addItem("全部添加 (含 DLC)","游戏本体与全部 DLC",function(){ enqueue("full",null,null,"store_menu"); setBusy(wrap,"已排队"); jobBar("progress","正在添加入库","已加入队列",0); },true);
      addItem("仅游戏","只添加游戏本体",function(){ enqueue("game_only",null,null,"store_menu"); setBusy(wrap,"已排队"); jobBar("progress","正在添加入库","仅游戏",0); });
      addSep();
      addItem("选择 DLC…","手动勾选要添加的 DLC",function(){ enqueue("select_dlc","list",null,"store_dlc"); setBusy(wrap,"加载 DLC…"); jobBar("progress","正在读取 DLC 列表","",0); });
    }
    menu.style.left="-9999px";
    menu.style.top="-9999px";
    (document.body||document.documentElement).appendChild(menu);
    var rect=wrap.getBoundingClientRect();
    var mw=menu.offsetWidth||220, mh=menu.offsetHeight||120, gap=4, margin=8;
    // 右缘对齐按钮, 不压右侧栏; 越界再翻转.
    var left=rect.right-mw;
    if(left<margin) left=rect.left;
    if(left+mw>window.innerWidth-margin) left=window.innerWidth-margin-mw;
    if(left<margin) left=margin;
    var top=rect.bottom+gap;
    if(top+mh>window.innerHeight-margin) top=rect.top-gap-mh;
    if(top<margin) top=margin;
    menu.style.left=(left+(window.scrollX||0))+"px";
    menu.style.top=(top+(window.scrollY||0))+"px";
    setTimeout(function(){
      function onDoc(ev){
        if(menu.contains(ev.target) || wrap.contains(ev.target)) return;
        closeMenu();
        document.removeEventListener("mousedown", onDoc, true);
      }
      document.addEventListener("mousedown", onDoc, true);
    },0);
  }
  function paintOwned(wrap){
    closeMenu();
    wrap.className="btn_grey_steamui btn_medium";
    wrap.style.cursor="default";
    wrap.style.display="";
    wrap.style.alignItems="";
    wrap.removeAttribute("data-stt-busy");
    wrap.onclick=null;
    setLabel(wrap, "已添加入库", false);
  }
  function paintActive(wrap){
    wrap.className="btn_blue_steamui btn_medium";
    wrap.style.cursor="pointer";
    wrap.style.display="";
    wrap.style.alignItems="";
    wrap.removeAttribute("data-stt-busy");
    // 一体式: 外层仍是单颗 Steam 蓝钮; 内层「添加入库 + ▾」共享同一渐变.
    var parts=setLabel(wrap, "添加入库", true);
    parts.main.style.cursor="pointer";
    if(parts.chev) parts.chev.style.cursor="pointer";
    parts.main.onclick=function(ev){
      try{ev.preventDefault();ev.stopPropagation();}catch(e){}
      if(wrap.getAttribute("data-stt-busy")) return;
      enqueue("full",null,null,"store_btn");
      setBusy(wrap,"已排队");
      jobBar("progress","正在添加入库","已加入队列",0);
    };
    if(parts.chev){
      parts.chev.onclick=function(ev){
        try{ev.preventDefault();ev.stopPropagation();}catch(e){}
        if(wrap.getAttribute("data-stt-busy")) return;
        openMenu(wrap, false);
      };
    }
  }
  // 真拥有 / 只解锁 DLC: 蓝钮「解锁 DLC」; 已只写 DLC 时主文案换成已解锁, 主击改为开菜单.
  function paintDlc(wrap, done){
    wrap.className="btn_blue_steamui btn_medium";
    wrap.style.cursor="pointer";
    wrap.style.display="";
    wrap.style.alignItems="";
    wrap.removeAttribute("data-stt-busy");
    var parts=setLabel(wrap, done ? "已解锁 DLC" : "解锁 DLC", true);
    parts.main.style.cursor="pointer";
    if(parts.chev) parts.chev.style.cursor="pointer";
    parts.main.onclick=function(ev){
      try{ev.preventDefault();ev.stopPropagation();}catch(e){}
      if(wrap.getAttribute("data-stt-busy")) return;
      if(done){ openMenu(wrap, true); return; }
      enqueue("full",null,null,"store_dlc",true);
      setBusy(wrap,"已排队");
      jobBar("progress","正在解锁 DLC","已加入队列",0);
    };
    if(parts.chev){
      parts.chev.onclick=function(ev){
        try{ev.preventDefault();ev.stopPropagation();}catch(e){}
        if(wrap.getAttribute("data-stt-busy")) return;
        openMenu(wrap, true);
      };
    }
  }
  var host = anchorHost();
  var old = document.querySelector("[data-stt-store-btn]");
  var dlcOnly = isDlcOnly();
  var managed = isManaged() && !dlcOnly;
  var unlocked = !managed && (dlcOnly || isOwnedUi());
  function paint(wrap){
    if(managed) paintOwned(wrap);
    else if(unlocked) paintDlc(wrap, dlcOnly);
    else paintActive(wrap);
  }
  if(old){
    if(old.getAttribute("data-stt-app") !== String(appId)){
      // app 变了: 重建
      if(old.parentNode) old.parentNode.removeChild(old);
      old=null;
    } else {
      if(old.getAttribute("data-stt-fallback") && host){
        toInline(old); host.appendChild(old);
      }
      // busy 中不打断; 否则按当前状态重绘 (也清掉旧版 split 的 display:flex 残留).
      if(!old.getAttribute("data-stt-busy")){
        paint(old);
      } else if(managed){
        paintOwned(old);
      }
      return old.getAttribute("data-stt-fallback") && host ? ("moved "+appId) : "already";
    }
  }
  var btn=document.createElement("a");
  btn.setAttribute("role","button");
  btn.setAttribute("data-stt-store-btn","1");
  btn.setAttribute("data-stt-app", String(appId));
  btn.style.cssText="margin-left:2px;";
  paint(btn);
  if(host){ host.appendChild(btn); return "near-cart "+appId; }
  toFixed(btn);
  (document.body||document.documentElement).appendChild(btn);
  return "fixed "+appId;
})()
"##;

pub fn cdp_store_inject_js() -> String {
    CDP_STORE_INJECT_JS.to_owned()
}

/// 关工具时摘按钮的脚本.
pub const STORE_TEARDOWN_JS: &str = r##"
(function(){
  var b=document.querySelectorAll("[data-stt-store-btn]");
  var menu=document.getElementById("stt-store-menu");
  var picker=document.getElementById("stt-dlc-picker");
  var bars=document.getElementById("stt-ui-infobars");
  var overlays=document.querySelectorAll(".stt-ui-overlay");
  var n=b.length;
  for(var i=0;i<b.length;i++){ if(b[i].remove) b[i].remove(); }
  if(menu && menu.parentNode) menu.parentNode.removeChild(menu);
  if(picker && picker.parentNode) picker.parentNode.removeChild(picker);
  if(bars && bars.parentNode) bars.parentNode.removeChild(bars);
  for(var j=0;j<overlays.length;j++){ if(overlays[j].parentNode) overlays[j].parentNode.removeChild(overlays[j]); }
  if(!n && !menu && !picker && !bars && !overlays.length) return "off";
  return "removed";
})()
"##;

/// 工具关掉时该往商店页发的脚本.
pub fn store_teardown_js() -> String {
    STORE_TEARDOWN_JS.to_owned()
}

/// 缺下载数据时弹遮罩提示.
pub fn store_missing_key_warn_js(app_id: u32, missing_text: &str) -> String {
    // 只留安全字符, 防引号进脚本.
    let safe: String = missing_text
        .chars()
        .filter(|c| {
            c.is_alphanumeric() || *c == ' ' || *c == ',' || *c == '、' || *c == '(' || *c == ')'
        })
        .take(80)
        .collect();
    let text = format!(
        "已添加入库, 但 AppID {app_id} 缺少{safe}, 暂时无法下载。可在 Steam 库中右键该游戏「刷新清单」重试, 数据齐全后可在库中下载。"
    );
    let modal = crate::ui_kit::UiModal::new(
        "stt-missing-key",
        crate::ui_kit::UiTone::Warning,
        "缺少下载数据",
    )
    .message(text)
    .action(crate::ui_kit::UiAction::new("知道了").primary());
    crate::ui_kit::ui_modal_js(&modal)
}

/// 把结果写回按钮, 只改对得上 app 的那个.
pub fn store_button_result_js(app_id: u32, ok: bool, label: &str) -> String {
    let safe: String = label
        .chars()
        .map(|c| match c {
            // 引号和分号抹成空格.
            '\\' | '"' | '\'' | ';' | '\n' | '\r' | '\u{2028}' | '\u{2029}' => ' ',
            _ => c,
        })
        .take(24)
        .collect();
    let _ = ok;
    format!(
        "(function(){{\n  var id=String({app_id});\n  \
  var nodes=document.querySelectorAll('[data-stt-store-btn]');\n  \
  for(var i=0;i<nodes.length;i++){{\n    var b=nodes[i];\n    \
    var marked=b.getAttribute('data-stt-app');\n    \
    if(marked && marked!==id) continue;\n    \
    b.setAttribute('data-stt-app', id);\n    \
    b.className='btn_grey_steamui btn_medium';\n    \
    b.style.cursor='default';\n    \
    if('{safe}'.indexOf('已添加')===0||'{safe}'.indexOf('已解锁')===0){{ b.removeAttribute('data-stt-busy'); }}\n    \
    else {{ b.setAttribute('data-stt-busy','1'); }}\n    \
    b.innerHTML='';\n    \
    var sp=document.createElement('span');\n    \
    sp.setAttribute('data-stt-main','1');\n    \
    sp.textContent='{safe}';\n    \
    b.appendChild(sp);\n  }}\n  return 'ok';\n}})()"
    )
}

/// 打开 DLC 多选浮层; dlc_only 时标题/按钮/空选行为换成解锁文案.
pub fn store_dlc_picker_js(
    app_id: u32,
    items_json: &str,
    truncated: bool,
    dlc_only: bool,
) -> String {
    let foot = if truncated {
        "列表已截断, 仅显示部分候选"
    } else {
        ""
    };
    let title = if dlc_only {
        "选择要解锁的 DLC"
    } else {
        "选择要添加的 DLC"
    };
    let ok_label = if dlc_only {
        "确认解锁"
    } else {
        "确认添加"
    };
    let empty_text = if dlc_only {
        "未找到可解锁的 DLC"
    } else {
        "未找到 DLC, 确认将仅添加主游戏"
    };
    let empty_guard = if dlc_only {
        "if(!ids.length){ api.close(); return; }\n        "
    } else {
        ""
    };
    let commit_flag = if dlc_only { ",dlc_only:true" } else { "" };
    let progress_title = if dlc_only {
        "正在解锁 DLC"
    } else {
        "正在添加入库"
    };
    format!(
        r##"{kit}
;(function(){{
  var d=document, appId={app_id};
  var items={items_json};
  var committed=false;
  function restoreBtn(){{
    var nodes=d.querySelectorAll("[data-stt-store-btn]");
    for(var i=0;i<nodes.length;i++){{
      var b=nodes[i];
      if(b.getAttribute("data-stt-app")!==String(appId)) continue;
      b.removeAttribute("data-stt-busy");
    }}
  }}
  if(window.__STTUI && window.__STTUI.closeInfobar) window.__STTUI.closeInfobar("stt-job-"+appId);
  var nameEl=d.querySelector("#appHubAppName,.apphub_AppName");
  var gameName=nameEl && nameEl.textContent ? String(nameEl.textContent).trim() : "";
  var jobHead=gameName ? (gameName+" · AppID "+appId) : ("AppID "+appId);
  var selected={{}};
  for(var si=0;si<items.length;si++) selected[String(items[si].id)]=true;
  window.__STTUI.modal({{
    id:"stt-dlc-picker",
    tone:"info",
    icon:"list",
    title:"{title}",
    headline:gameName,
    subtitle:"AppID "+appId+(items.length?(" · "+items.length+" 个 DLC"):" · 未找到 DLC"),
    width:520,
    onClose:function(){{ if(!committed) restoreBtn(); }},
    content:function(body, api){{
      var fwrap=d.createElement("div");
      fwrap.className="stt-ui-picker-filter-wrap";
      var fi=d.createElement("span");
      fi.className="stt-ui-picker-filter-icon";
      fi.innerHTML='<svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="7" cy="7" r="4.5" fill="none" stroke="currentColor" stroke-width="1.5"/><path d="M10.5 10.5L14 14" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>';
      var filter=d.createElement("input");
      filter.className="stt-ui-picker-filter";
      filter.placeholder="筛选 DLC 名称或 AppID…";
      fwrap.appendChild(fi); fwrap.appendChild(filter);
      body.appendChild(fwrap);
      var bar=d.createElement("div");
      bar.className="stt-ui-picker-bar";
      var count=d.createElement("span");
      count.className="stt-ui-picker-count";
      var links=d.createElement("div");
      links.className="stt-ui-picker-links";
      function mkLink(t){{ var b=d.createElement("button"); b.type="button"; b.className="stt-ui-picker-link"; b.textContent=t; return b; }}
      var all=mkLink("全选"), none=mkLink("全不选");
      links.appendChild(all); links.appendChild(none);
      bar.appendChild(count); bar.appendChild(links);
      body.appendChild(bar);
      var list=d.createElement("div");
      list.className="stt-ui-picker-list";
      body.appendChild(list);
      var summary=d.createElement("span");
      summary.className="stt-ui-foot-note";
      api.foot.insertBefore(summary, api.foot.firstChild);
      var checks=[];
      function isSelected(id){{ return selected[String(id)]!==false; }}
      function selectedCount(){{
        var n=0;
        for(var i=0;i<items.length;i++){{ if(isSelected(items[i].id)) n++; }}
        return n;
      }}
      function updateCount(){{ summary.textContent="已选 "+selectedCount()+" / "+items.length+" 项"; }}
      function render(q){{
        list.innerHTML=""; checks=[];
        q=(q||"").toLowerCase();
        var shown=0;
        for(var i=0;i<items.length;i++){{
          var it=items[i];
          var id=String(it.id);
          var name=String(it.name||("DLC "+id));
          if(q && name.toLowerCase().indexOf(q)<0 && id.indexOf(q)<0) continue;
          shown++;
          var row=d.createElement("label");
          row.className="stt-ui-picker-row";
          var cb=d.createElement("input");
          cb.type="checkbox"; cb.value=id; cb.checked=isSelected(id);
          (function(itemId, box){{
            box.onchange=function(){{ selected[itemId]=box.checked; updateCount(); }};
          }})(id, cb);
          var tx=d.createElement("span");
          tx.className="stt-ui-picker-name";
          tx.textContent=name;
          tx.title=name;
          row.appendChild(cb); row.appendChild(tx);
          if(name.indexOf(id)<0){{
            var idEl=d.createElement("span");
            idEl.className="stt-ui-picker-id";
            idEl.textContent=id;
            row.appendChild(idEl);
          }}
          list.appendChild(row); checks.push(cb);
        }}
        if(!shown){{
          var empty=d.createElement("div");
          empty.className="stt-ui-picker-empty";
          empty.textContent=items.length?"无匹配项":"{empty_text}";
          list.appendChild(empty);
        }}
        count.textContent=q?("匹配 "+shown+" / "+items.length+" 项"):("共 "+items.length+" 项");
        updateCount();
      }}
      render("");
      all.onclick=function(){{ for(var i=0;i<checks.length;i++){{ selected[checks[i].value]=true; checks[i].checked=true; }} updateCount(); }};
      none.onclick=function(){{ for(var i=0;i<checks.length;i++){{ selected[checks[i].value]=false; checks[i].checked=false; }} updateCount(); }};
      filter.oninput=function(){{ render(filter.value); }};
      if("{foot}"){{
        var foot=d.createElement("div");
        foot.className="stt-ui-picker-foot";
        foot.textContent="{foot}";
        body.appendChild(foot);
      }}
    }},
    actions:[
      {{ label:"取消", kind:"secondary" }},
      {{ label:"{ok_label}", kind:"primary", close:false, onClick:function(api){{
        var ids=[];
        for(var i=0;i<items.length;i++){{ if(selected[String(items[i].id)]!==false) ids.push(Number(items[i].id)); }}
        {empty_guard}committed=true;
        window.__SteamToolsPending=window.__SteamToolsPending||[];
        window.__SteamToolsPending.push({{app_id:Number(appId),mode:"select_dlc",stage:"commit",dlc_ids:ids,reason:"store_dlc",href:String(location.href||""),ts:Date.now(){commit_flag}}});
        api.close();
        var nodes=d.querySelectorAll("[data-stt-store-btn]");
        for(var j=0;j<nodes.length;j++){{
          var b=nodes[j];
          if(b.getAttribute("data-stt-app")!==String(appId)) continue;
          b.setAttribute("data-stt-busy","1");
          b.className="btn_grey_steamui btn_medium";
          b.style.cursor="default";
          b.innerHTML="";
          var sp=d.createElement("span"); sp.setAttribute("data-stt-main","1"); sp.textContent="已排队"; b.appendChild(sp);
        }}
        if(window.__STTUI && window.__STTUI.infobar){{
          window.__STTUI.infobar({{id:"stt-job-"+appId, tone:"progress", title:"{progress_title}", message:jobHead+" · 已选择 "+ids.length+" 个 DLC", duration:0}});
        }}
      }} }}
    ]
  }});
  return "picker";
}})()"##,
        kit = crate::ui_kit::ui_kit_js()
    )
}

/// DLC 列表失败时恢复按钮并提示.
pub fn store_dlc_picker_error_js(app_id: u32, message: &str) -> String {
    let safe: String = message
        .chars()
        .map(|c| match c {
            '\\' | '"' | '\'' | ';' | '\n' | '\r' | '\u{2028}' | '\u{2029}' => ' ',
            _ => c,
        })
        .take(40)
        .collect();
    let bar = crate::ui_kit::UiInfobar::new(
        format!("stt-job-{app_id}"),
        crate::ui_kit::UiTone::Danger,
        "DLC 列表失败",
    )
    .message(format!("AppID {app_id} · {safe}"))
    .duration(0);
    format!(
        "{}\n;(function(){{\n  var id=String({app_id});\n  \
  var nodes=document.querySelectorAll('[data-stt-store-btn]');\n  \
  for(var i=0;i<nodes.length;i++){{\n    var b=nodes[i];\n    \
    if(b.getAttribute('data-stt-app')!==id) continue;\n    \
    b.removeAttribute('data-stt-busy');\n  }}\n  return 'err';\n}})()",
        crate::ui_kit::ui_infobar_js(&bar)
    )
}

/// 一次轮询结果.
#[derive(Debug, Default, Clone)]
pub struct StoreCdpPoll {
    pub cdp_up: bool,
    pub store_pages: usize,
    pub injected: usize,
    /// 兼容旧调用方: 仅 app_id 列表 (由 pending_jobs 派生).
    pub pending_app_ids: Vec<u32>,
    /// 结构化入库意图 (含 mode / dlc).
    pub pending_jobs: Vec<StorePendingJob>,
    pub notes: Vec<String>,
    /// 摸到的商店页, 回写按钮用.
    pub store_targets: Vec<String>,
}

/// 列出调试目标并注入/取队列 (单次, 可失败).
pub fn poll_store_cdp(host_port: &str, inject_js: &str) -> StoreCdpPoll {
    let mut out = StoreCdpPoll::default();
    let list_url = format!("http://{host_port}/json");
    let body = match http_get(&list_url, Duration::from_secs(2)) {
        Ok(b) => b,
        Err(e) => {
            out.notes.push(format!("cdp_list_err={e}"));
            return out;
        }
    };
    out.cdp_up = true;
    // 去掉 BOM / 空白, 避免 CEF 偶发前缀导致 json 失败.
    let body = body.trim_start_matches('\u{feff}').trim();
    let raw_store_hits = body.matches("store.steampowered.com").count();
    let raw_app_hits = body.matches("/app/").count();
    let targets: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => {
            out.notes.push(format!(
                "cdp_json_err={e} body_len={} store_hits={raw_store_hits} app_hits={raw_app_hits} head={}",
                body.len(),
                body.chars().take(80).collect::<String>().replace('\n', " ")
            ));
            return out;
        }
    };
    let Some(arr) = targets.as_array() else {
        out.notes.push("cdp_json=not_array".into());
        return out;
    };

    // 不只信 url 字段, 对带 ws 的 page 都试.
    let mut candidates: Vec<(String, String)> = Vec::new();
    let mut sample_urls: Vec<String> = Vec::new();
    for t in arr {
        let typ = t.get("type").and_then(|v| v.as_str()).unwrap_or("page");
        if typ != "page" && typ != "iframe" {
            continue;
        }
        let url = t.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let title = t.get("title").and_then(|v| v.as_str()).unwrap_or("");
        if sample_urls.len() < 8 {
            sample_urls.push(format!(
                "{}||{}",
                title.chars().take(24).collect::<String>(),
                url.chars().take(80).collect::<String>()
            ));
        }
        // 跳过明显无用的菜单空白页, 减负.
        if url.starts_with("about:blank") && title.contains("Menu") {
            continue;
        }
        if url.starts_with("about:blank") && title.contains("Supernav") {
            continue;
        }
        let ws = t
            .get("webSocketDebuggerUrl")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                t.get("id")
                    .and_then(|v| v.as_str())
                    .map(|id| format!("ws://{host_port}/devtools/page/{id}"))
            });
        let Some(ws) = ws else { continue };
        let label = if !url.is_empty() {
            url.to_string()
        } else {
            title.to_string()
        };
        // 优先商店 url/title
        let priority = is_store_app_url(url)
            || title.contains("Steam 上购买")
            || title.contains("on Steam")
            || url.contains("store.steampowered.com");
        if priority {
            candidates.insert(0, (label, ws));
        } else {
            candidates.push((label, ws));
        }
    }
    // 去重 ws
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|(_, ws)| seen.insert(ws.clone()));
    // 最多试 6 个目标.
    candidates.truncate(6);

    out.store_pages = candidates
        .iter()
        .filter(|(u, _)| is_store_app_url(u) || u.contains("store.steampowered.com"))
        .count();
    if candidates.is_empty() {
        out.notes.push(format!(
            "cdp_store_pages=0 total={} raw_store_hits={raw_store_hits} raw_app_hits={raw_app_hits} body_len={} samples={}",
            arr.len(),
            body.len(),
            sample_urls.join(" | ")
        ));
        return out;
    }

    for (url, ws_url) in candidates {
        match session_inject_and_drain(&ws_url, inject_js) {
            Ok(res) => {
                out.store_pages = out.store_pages.max(1);
                // 只有真的挂上才算一次注入; 按钮已在时 (already) 不刷日志.
                if res.removed {
                    out.notes
                        .push(format!("cdp_teardown ok url={}", clip(&url, 96)));
                } else if res.mounted {
                    out.injected += 1;
                    out.notes
                        .push(format!("cdp_injected ok url={}", clip(&url, 96)));
                }
                // 已确认是商店 app 页: 记下 ws, 供入库结果回写按钮.
                if !out.store_targets.contains(&ws_url) {
                    out.store_targets.push(ws_url.clone());
                }
                for job in res.pending {
                    if !out.pending_jobs.iter().any(|j| {
                        j.app_id == job.app_id
                            && j.mode == job.mode
                            && j.stage == job.stage
                            && j.dlc_ids == job.dlc_ids
                            && j.dlc_only == job.dlc_only
                    }) {
                        out.pending_app_ids.push(job.app_id);
                        out.pending_jobs.push(job);
                    }
                }
            }
            Err(e) => {
                // no-appid 不刷屏, 连接错误记一条.
                let es = e.to_string();
                if !es.contains("no-appid") {
                    out.notes.push(format!(
                        "cdp_page_err url={} {es}",
                        url.chars().take(72).collect::<String>()
                    ));
                }
            }
        }
    }
    // 按钮已在 (already) 不算异常; 只有一个商店页都没摸到才记这条.
    if out.store_pages == 0 && out.injected == 0 && out.notes.is_empty() {
        out.notes.push(format!(
            "cdp_store_pages=0 total={} raw_store_hits={raw_store_hits} tried_candidates samples={}",
            arr.len(),
            sample_urls.join(" | ")
        ));
    }
    out
}

/// 默认脚本 + 默认端口的一次轮询.
pub fn poll_store_cdp_default() -> StoreCdpPoll {
    poll_store_cdp(&cdp_host_port(), STORE_INJECT_JS)
}

/// 解析 Chrome 主版本号.
pub fn parse_browser_major(version_json: &str) -> Option<u32> {
    let browser = serde_json::from_str::<Value>(version_json)
        .ok()
        .and_then(|v| v.get("Browser").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| version_json.to_string());
    let after = browser.split_once("Chrome/")?.1;
    let major: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if major.is_empty() {
        None
    } else {
        major.parse().ok()
    }
}

/// 是不是 steamui 页面.
pub fn looks_like_steamui_target(url: &str) -> bool {
    url.starts_with("about:blank?createflags=")
        || url.starts_with("data:text/html")
        || url.contains("steamloopback.host")
}

/// 回退端口校验, 不过就跳过本轮.
fn verify_cef_endpoint(host_port: &str) -> Result<(), String> {
    let version_body = http_get(
        &format!("http://{host_port}/json/version"),
        Duration::from_secs(2),
    )?;
    let ver: Value =
        serde_json::from_str(&version_body).map_err(|e| format!("version json: {e}"))?;
    let browser = ver.get("Browser").and_then(Value::as_str).unwrap_or("");
    let major = parse_browser_major(browser)
        .ok_or_else(|| format!("browser field not Chrome: {browser:?}"))?;
    if major < 111 {
        return Err(format!("chrome {major} < 111"));
    }
    let list_body = http_get(&format!("http://{host_port}/json"), Duration::from_secs(2))?;
    let targets: Value = serde_json::from_str(&list_body).map_err(|e| format!("list json: {e}"))?;
    let arr = targets
        .as_array()
        .ok_or_else(|| "list not array".to_string())?;
    let steamui = arr.iter().any(|t| {
        t.get("type").and_then(Value::as_str) == Some("page")
            && looks_like_steamui_target(t.get("url").and_then(Value::as_str).unwrap_or(""))
    });
    if !steamui {
        return Err("no steamui page target".into());
    }
    Ok(())
}

/// 后台循环: 注入按钮, 并把点击排下的 app_id 回调出去.
pub fn run_store_cdp_loop(
    poll_every: Duration,
    on_app: &mut dyn FnMut(StorePendingJob) -> Option<String>,
    on_log: &mut dyn FnMut(String),
) {
    run_store_cdp_loop_with_js(
        poll_every,
        &mut || STORE_INJECT_JS.to_string(),
        on_app,
        on_log,
        None,
    );
}

/// 后台循环, 可捎带配置页.
pub fn run_store_cdp_loop_with_js(
    poll_every: Duration,
    make_js: &mut dyn FnMut() -> String,
    on_app: &mut dyn FnMut(StorePendingJob) -> Option<String>,
    on_log: &mut dyn FnMut(String),
    mut panel: Option<&mut dyn PanelBridge>,
) {
    let mut panel_state = PanelState::default();
    let mut last_down_log = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .unwrap_or_else(Instant::now);
    // 回退校验失败只在原因变化时记一条, 不按轮询周期刷屏.
    let mut fallback_reason_logged: Option<String> = None;
    let mut last_up = false;
    let mut last_pages: usize = 0;
    // 没商店页是常态, 只记一次.
    let mut zero_logged = false;
    loop {
        let js = make_js();
        // 回退端口先验明身份再连.
        if !session_port_live() {
            if let Err(reason) = verify_cef_endpoint(&cdp_host_port()) {
                if fallback_reason_logged.as_deref() != Some(reason.as_str()) {
                    on_log(format!("store_cdp=fallback_8080 reason={reason}"));
                    fallback_reason_logged = Some(reason);
                }
                std::thread::sleep(poll_every);
                continue;
            }
            fallback_reason_logged = None;
        }
        // 单次 panic 不能弄死整条桥.
        let r = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            poll_store_cdp(&cdp_host_port(), &js)
        })) {
            Ok(r) => r,
            Err(_) => {
                on_log("catalog_add=store_cdp poll_panic (bridge kept alive)".into());
                std::thread::sleep(poll_every);
                continue;
            }
        };
        if !r.cdp_up {
            if last_down_log.elapsed() >= Duration::from_secs(15) {
                let detail = r
                    .notes
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "cdp unreachable".into());
                on_log(format!("catalog_add=store_cdp down {detail}"));
                last_down_log = Instant::now();
            }
            last_up = false;
        } else {
            if !last_up || r.store_pages != last_pages || r.injected > 0 {
                on_log(format!(
                    "catalog_add=store_cdp up store_pages={} injected={}",
                    r.store_pages, r.injected
                ));
                last_up = true;
                last_pages = r.store_pages;
            }
            if r.store_pages > 0 {
                zero_logged = false;
            }
            for note in &r.notes {
                if note.starts_with("cdp_page_err")
                    || note.starts_with("cdp_injected")
                    || note.starts_with("cdp_teardown")
                    || note.starts_with("cdp_json_err")
                    || note.starts_with("cdp_store_hit")
                {
                    on_log(format!("catalog_add={note}"));
                } else if note.starts_with("cdp_store_pages=0") && !zero_logged {
                    on_log(format!("catalog_add={note}"));
                    zero_logged = true;
                }
            }
            for job in r.pending_jobs {
                if let Some(js) = on_app(job) {
                    push_store_feedback_cdp(&r.store_targets, &js, on_log);
                }
            }
        }
        // 配置页搭同一趟车; 它出问题也不能连累入库那条路.
        if r.cdp_up {
            if let Some(p) = panel.as_mut() {
                let on = p.enabled();
                if panel_state.should_run(on) {
                    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        poll_panel_cdp(&cdp_host_port(), &mut **p, &mut panel_state, on, on_log);
                    }));
                    if ok.is_err() {
                        on_log("config_ui=poll_panic (bridge kept alive)".into());
                    }
                }
            }
        }
        std::thread::sleep(poll_every);
    }
}

/// 处理单个视图; 返回 (是否刚打开面板, 是否刚收到打开请求).
fn poll_panel_target(
    t: &PageTarget,
    bridge: &mut dyn PanelBridge,
    state: &mut PanelState,
    enabled: bool,
    on_log: &mut dyn FnMut(String),
) -> (bool, bool) {
    let mut ws = match WsClient::connect(&t.ws, Duration::from_millis(1500)) {
        Ok(w) => w,
        Err(_) => return (false, false),
    };
    let role = ViewRole {
        enabled,
        hosts_entry: hosts_nav_entry(&t.url, &t.title),
    };
    let mut page = WsEval {
        ws: &mut ws,
        target_id: &t.key,
        url: &t.url,
        on_log,
    };
    match panel_step(&t.key, &mut page, bridge, state, role) {
        Ok(out) => {
            let opened = out.opened;
            let asked = out.asked;
            log_panel_step(&out, &t.title, on_log);
            (opened, asked)
        }
        Err(e) => {
            on_log(format!(
                "config_ui=page_err title={} {e}",
                clip(&t.title, 32)
            ));
            (false, false)
        }
    }
}

/// 配置页一轮, 走端口通道.
pub(crate) fn poll_panel_cdp(
    host_port: &str,
    bridge: &mut dyn PanelBridge,
    state: &mut PanelState,
    enabled: bool,
    on_log: &mut dyn FnMut(String),
) {
    // 列不出来说明通道这轮不通; 商店那条路已经在报了, 这里不重复刷.
    let Ok(mut targets) = list_page_targets(host_port) else {
        return;
    };
    state.begin_round();
    state.owner_last(&mut targets, |t| &t.key);
    let mut opened = false;
    let mut asked = false;
    for t in &targets {
        if !wants_panel_tick(&t.url, &t.title) {
            continue;
        }
        let (o, a) = poll_panel_target(t, bridge, state, enabled, on_log);
        opened |= o;
        asked |= a;
    }
    // 入口和面板可能在不同视图: 本轮刚收到打开请求时, 立刻补一轮 owner, 不等下个 600ms.
    if asked && !opened && state.is_open() {
        if let Some(owner) = state.owner().map(str::to_owned) {
            if let Some(t) = targets.iter().find(|t| t.key == owner) {
                poll_panel_target(t, bridge, state, enabled, on_log);
            }
        }
    }
    // 右键后 Steam 才创建独立 popup; 重新取一次 target, 不必等下一轮.
    let refreshed = if state.pending_menu().is_some() {
        list_page_targets(host_port)
            .ok()
            .filter(|targets| !targets.is_empty())
    } else {
        None
    };
    let menu_targets = refreshed.as_deref().unwrap_or(&targets);
    poll_library_menu_cdp(menu_targets, bridge, state, on_log);
}

struct WsEval<'a> {
    ws: &'a mut WsClient,
    target_id: &'a str,
    url: &'a str,
    on_log: &'a mut dyn FnMut(String),
}

impl EvalTarget for WsEval<'_> {
    fn eval(&mut self, phase: &str, js: &str) -> Result<Value, String> {
        let started = Instant::now();
        let result = self.ws.eval_value(js);
        let id = self.ws.next_id;
        if let Err(error) = &result {
            (self.on_log)(format!(
                "config_ui=eval transport=ws target={} url={} phase={phase} id={id} elapsed_ms={} class={} error={error}",
                self.target_id,
                sanitize_panel_url(self.url),
                started.elapsed().as_millis(),
                ws_error_class(error),
            ));
        }
        result
    }
}

fn sanitize_panel_url(url: &str) -> &str {
    url.split_once('?').map_or(url, |(base, _)| base)
}

fn ws_error_class(error: &str) -> &'static str {
    if error.starts_with("cdp error") {
        "cdp_error"
    } else if error.starts_with("js error") {
        "js_exception"
    } else if error.contains("timed out") {
        "reply_timeout"
    } else {
        "ws_error"
    }
}

fn poll_library_menu_cdp(
    targets: &[PageTarget],
    bridge: &mut dyn PanelBridge,
    state: &mut PanelState,
    on_log: &mut dyn FnMut(String),
) {
    if let Some((key, app_id)) = state
        .active_menu()
        .map(|(key, app_id)| (key.to_owned(), app_id))
    {
        let Some(target) = targets.iter().find(|target| target.key == key) else {
            state.clear_active_menu();
            return;
        };
        match WsClient::connect(&target.ws, Duration::from_millis(1500)) {
            Ok(mut page) => match page.eval("library_menu_drain", LIBRARY_MENU_DRAIN_JS) {
                Ok(value) => {
                    let has_actions = value
                        .get("q")
                        .and_then(Value::as_array)
                        .is_some_and(|actions| !actions.is_empty());
                    let (alive, dropped) = apply_library_menu_drain(&value, app_id, bridge, state);
                    if dropped > 0 {
                        on_log(format!("config_ui=library_menu dropped_actions={dropped}"));
                    }
                    if has_actions {
                        if let Err(e) = dispatch_escape(&mut page) {
                            on_log(format!("config_ui=library_menu escape_err {e}"));
                        }
                    }
                    if !alive {
                        state.clear_active_menu();
                    }
                }
                Err(_) => state.clear_active_menu(),
            },
            Err(_) => state.clear_active_menu(),
        }
    }

    let Some((source_key, app_id, point)) = state
        .pending_menu()
        .map(|(key, app_id, point)| (key.to_owned(), app_id, point))
    else {
        return;
    };
    let dlc_only = bridge.dlc_only_apps().contains(&app_id);
    let managed = !dlc_only && bridge.managed_apps().contains(&app_id);
    let missing_dlc = if managed || dlc_only {
        bridge.missing_dlc(app_id)
    } else {
        None
    };
    if let Some(target) = targets.iter().find(|target| target.key == source_key) {
        let result =
            WsClient::connect(&target.ws, Duration::from_millis(1500)).and_then(|mut page| {
                page.eval(
                    "library_menu_install",
                    &library_menu_inject_js(app_id, managed, dlc_only, missing_dlc, point),
                )
            });
        match result {
            Ok(value) => {
                let status = value.get("s").and_then(Value::as_str).unwrap_or("invalid");
                if matches!(status, "injected" | "already") {
                    state.activate_menu(&target.key, app_id);
                    on_log(format!(
                        "config_ui=library_menu {status} app_id={app_id} target=source"
                    ));
                    return;
                }
                on_log(format!(
                    "config_ui=library_menu inject_miss source state={status} point={point:?}"
                ));
            }
            Err(e) => on_log(format!("config_ui=library_menu inject_err source {e}")),
        }
    } else {
        on_log(format!(
            "config_ui=library_menu inject_miss source_key_not_found key={source_key}"
        ));
    }
    for target in targets
        .iter()
        .filter(|target| is_popup_menu_target(&target.url, &target.title))
    {
        let result =
            WsClient::connect(&target.ws, Duration::from_millis(1500)).and_then(|mut page| {
                page.eval(
                    "library_menu_install",
                    &library_menu_inject_js(app_id, managed, dlc_only, missing_dlc, None),
                )
            });
        let value = match result {
            Ok(value) => value,
            Err(e) => {
                on_log(format!(
                    "config_ui=library_menu inject_err popup title={} {e}",
                    clip(&target.title, 32)
                ));
                continue;
            }
        };
        let status = value.get("s").and_then(Value::as_str).unwrap_or("invalid");
        if matches!(status, "injected" | "already") {
            state.activate_menu(&target.key, app_id);
            on_log(format!(
                "config_ui=library_menu {status} app_id={app_id} title={}",
                clip(&target.title, 32)
            ));
            return;
        }
        if status != "hidden" {
            on_log(format!(
                "config_ui=library_menu waiting state={status} title={}",
                clip(&target.title, 32)
            ));
        }
    }
}

/// 状态变了才写日志.
pub(crate) fn log_panel_step(
    out: &crate::config_panel::PanelStepOutcome,
    title: &str,
    on_log: &mut dyn FnMut(String),
) {
    if out.tick.just_mounted() || out.tick.state == "removed" {
        on_log(format!(
            "config_ui=entry {} title={}",
            out.tick.state,
            clip(title, 32)
        ));
    }
    if out.asked {
        on_log(format!(
            "config_ui=requested by={} via={}",
            clip(title, 32),
            clip_why(&out.asked_why)
        ));
    }
    if out.opened {
        on_log("config_ui=panel opened".into());
    }
    if let Some(app_id) = out.tick.menu_app_id {
        on_log(format!("config_ui=library_menu captured app_id={app_id}"));
    }
    if out.tick.dropped > 0 {
        on_log(format!("config_ui=dropped_intents n={}", out.tick.dropped));
    }
}

fn dispatch_escape(ws: &mut WsClient) -> Result<(), String> {
    for event_type in ["keyDown", "keyUp"] {
        ws.call("Input.dispatchKeyEvent", Some(escape_key_event(event_type)))?;
    }
    Ok(())
}

fn escape_key_event(event_type: &str) -> Value {
    json!({
        "type": event_type,
        "key": "Escape",
        "code": "Escape",
        "windowsVirtualKeyCode": 27,
        "nativeVirtualKeyCode": 27,
    })
}

/// 目标列表里的一页.
pub(crate) struct PageTarget {
    pub url: String,
    pub title: String,
    pub ws: String,
    /// 跨轮次认页面用的键.
    pub key: String,
}

fn list_page_targets(host_port: &str) -> Result<Vec<PageTarget>, String> {
    let body = http_get(&format!("http://{host_port}/json"), Duration::from_secs(2))?;
    let body = body.trim_start_matches('\u{feff}').trim();
    let targets: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let arr = targets
        .as_array()
        .ok_or_else(|| "cdp_json=not_array".to_string())?;
    Ok(arr
        .iter()
        .filter_map(|t| {
            let kind = t.get("type").and_then(Value::as_str).unwrap_or("page");
            if kind != "page" && kind != "iframe" {
                return None;
            }
            let id = t.get("id").and_then(Value::as_str).unwrap_or("");
            let ws = t
                .get("webSocketDebuggerUrl")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    (!id.is_empty()).then(|| format!("ws://{host_port}/devtools/page/{id}"))
                })?;
            Some(PageTarget {
                url: t
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                title: t
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                key: if id.is_empty() {
                    ws.clone()
                } else {
                    id.to_owned()
                },
                ws,
            })
        })
        .collect())
}

/// 按字符截断; 按字节切可能落在 UTF-8 中间.
pub(crate) fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// 剥控制字符再截 64 字符.
fn clip_why(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '\0' && *c != '\r' && *c != '\n')
        .take(64)
        .collect()
}

/// 一个调试目标该怎么处理.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetKind {
    /// 商店页: 挂入库按钮.
    Store,
    /// 客户端界面窗口: 挂配置入口.
    ClientUi,
    /// 不碰.
    Skip,
}

/// 按 url 和标题分流.
pub(crate) fn classify_target(url: &str, title: &str) -> TargetKind {
    if url.contains("store.steampowered.com") || url.contains("steamcommunity.com") {
        return if is_store_app_url(url) {
            TargetKind::Store
        } else {
            TargetKind::Skip
        };
    }
    // 共享 JS 上下文没有可见 DOM; 弹出菜单也不该挂东西.
    if title == "SharedJSContext" || title.contains("Menu") || title.contains("Supernav") {
        return TargetKind::Skip;
    }
    // 客户端窗口是空壳文档.
    if url.starts_with("about:blank")
        || url.starts_with("data:text/html")
        || url.contains("steamloopback.host")
    {
        return TargetKind::ClientUi;
    }
    TargetKind::Skip
}

/// Steam 的弹出菜单是独立 target. Supernav 菜单不是库右键菜单候选.
pub(crate) fn is_popup_menu_target(url: &str, title: &str) -> bool {
    title.contains("Menu")
        && !title.contains("Supernav")
        && (url.starts_with("about:blank") || url.starts_with("data:text/html"))
}

/// 这轮要问哪些文档.
pub(crate) fn wants_panel_tick(url: &str, title: &str) -> bool {
    if title == "SharedJSContext" || title.contains("Menu") || title.contains("Supernav") {
        return false;
    }
    classify_target(url, title) == TargetKind::ClientUi
        || url.contains("store.steampowered.com")
        || url.contains("steamcommunity.com")
}

/// 是否找导航行挂入口.
pub(crate) fn hosts_nav_entry(url: &str, title: &str) -> bool {
    classify_target(url, title) == TargetKind::ClientUi
}

pub(crate) fn is_store_app_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let Some((host, path)) = rest.split_once('/') else {
        return false;
    };
    host == "store.steampowered.com"
        && !path.starts_with("agecheck/")
        && app_id_from_store_path(&format!("/{path}")).is_some()
}

/// 一次页面注入的结果.
struct InjectOutcome {
    /// 本轮真的挂上/搬动了按钮 (脚本返回 already 时为 false).
    mounted: bool,
    /// 本轮是把按钮摘了 (工具被关掉).
    removed: bool,
    pending: Vec<StorePendingJob>,
}

fn session_inject_and_drain(ws_url: &str, inject_js: &str) -> Result<InjectOutcome, String> {
    // 单页超时, 避免 CEF 无响应卡死整条轮询线程.
    let mut ws = WsClient::connect(ws_url, Duration::from_millis(1500))?;
    // 先看是不是商店 app 页, 不是则秒退 (省时间).
    let probe = ws.eval_value(
        r#"(function(){var h=String(location.href||"");var p=String(location.pathname||"");return /store\.steampowered\.com/.test(h)&&/^\/app\/\d+(?:\/|$)/.test(p);})()"#,
    );
    match probe {
        Ok(v) if v.as_bool() == Some(true) => {}
        Ok(_) => return Err("no-appid".into()),
        Err(e) => return Err(format!("probe: {e}")),
    }
    let res = ws
        .eval_value(inject_js)
        .map_err(|e| format!("eval inject: {e}"))?;
    let mounted = is_mount_news(&res);
    let removed = res.as_str() == Some("removed");
    let pending = match ws.eval_value(DRAIN_JS) {
        Ok(pending) => parse_pending_jobs(&pending),
        Err(_) => Vec::new(),
    };
    Ok(InjectOutcome {
        mounted,
        removed,
        pending,
    })
}

/// 在已知商店页 ws 上跑一段短脚本 (入库结果回写按钮).
fn session_eval_js(ws_url: &str, js: &str) -> Result<(), String> {
    let mut ws = WsClient::connect(ws_url, Duration::from_millis(1500))?;
    ws.eval_value(js)
        .map_err(|e| format!("eval feedback: {e}"))?;
    Ok(())
}

/// 推反馈脚本到商店页.
pub fn push_store_feedback_cdp(targets: &[String], js: &str, on_log: &mut dyn FnMut(String)) {
    if js.is_empty() || targets.is_empty() {
        return;
    }
    for ws_url in targets {
        if !ws_url.starts_with("ws://") {
            continue;
        }
        if let Err(e) = session_eval_js(ws_url, js) {
            on_log(format!("catalog_add=feedback_err {e}"));
        }
    }
}

/// 哪些返回值算真动了页面.
pub(crate) fn is_mount_news(res: &Value) -> bool {
    res.as_str().is_none_or(|s| {
        !(s.starts_with("already") || s.starts_with("off") || s.starts_with("no-appid"))
    })
}

/// 解析 `__SteamToolsPending` 队列: mode / stage / dlc_ids.
pub fn parse_pending_jobs(v: &Value) -> Vec<StorePendingJob> {
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(app_id) = item
            .get("app_id")
            .and_then(Value::as_u64)
            .and_then(|id| u32::try_from(id).ok())
            .filter(|&id| id > 0)
        else {
            continue;
        };
        let mode = item
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("full")
            .to_owned();
        let mode = match mode.as_str() {
            "game_only" | "select_dlc" | "full" => mode,
            _ => "full".to_owned(),
        };
        let stage = item.get("stage").and_then(Value::as_str).map(str::to_owned);
        let dlc_ids = item
            .get("dlc_ids")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_u64())
                    .filter_map(|id| u32::try_from(id).ok())
                    .filter(|&id| id > 0)
                    .collect()
            })
            .unwrap_or_default();
        let reason = item
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("store_btn")
            .to_owned();
        let dlc_only = item
            .get("dlc_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        out.push(StorePendingJob {
            app_id,
            mode,
            stage,
            dlc_ids,
            reason,
            dlc_only,
        });
    }
    out
}

fn http_get(url: &str, timeout: Duration) -> Result<String, String> {
    // 仅支持 http://host:port/path
    // 有长度按长度收, 没有就读到 JSON 收全.
    let url = url
        .strip_prefix("http://")
        .ok_or_else(|| "only http".to_string())?;
    let (hostport, path) = url
        .split_once('/')
        .map(|(h, p)| (h, format!("/{p}")))
        .unwrap_or((url, "/".into()));
    let mut stream =
        TcpStream::connect(hostport).map_err(|e| format!("connect {hostport}: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_millis(400)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {hostport}\r\nConnection: close\r\nAccept: */*\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;

    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let deadline = Instant::now() + timeout;
    let mut header_end: Option<usize> = None;
    let mut content_len: Option<usize> = None;

    loop {
        if Instant::now() >= deadline {
            break;
        }
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    if let Some(pos) = find_header_end(&buf) {
                        header_end = Some(pos);
                        let head = String::from_utf8_lossy(&buf[..pos]);
                        content_len = parse_content_length(&head);
                    }
                }
                if let (Some(he), Some(cl)) = (header_end, content_len) {
                    if buf.len().saturating_sub(he) >= cl {
                        break;
                    }
                }
                // 无 CL: 尝试把 body 当 JSON 数组解析, 成功即停.
                if let Some(he) = header_end {
                    if content_len.is_none() {
                        let body = &buf[he..];
                        if json_array_complete(body) {
                            break;
                        }
                    }
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                // 短读超时: 若 body 已是完整 JSON 则结束, 否则继续直到总 deadline.
                if let Some(he) = header_end {
                    let body = &buf[he..];
                    if json_array_complete(body) {
                        break;
                    }
                    if let Some(cl) = content_len {
                        if body.len() >= cl {
                            break;
                        }
                    }
                }
                continue;
            }
            Err(e) => return Err(format!("http read: {e}")),
        }
    }

    let he = header_end.ok_or_else(|| format!("no http headers ({} bytes)", buf.len()))?;
    let mut body = buf[he..].to_vec();
    if let Some(cl) = content_len {
        if body.len() > cl {
            body.truncate(cl);
        } else if body.len() < cl {
            return Err(format!(
                "short body got={} want={cl} total_buf={}",
                body.len(),
                buf.len()
            ));
        }
    }
    let body = String::from_utf8_lossy(&body);
    let body = body.trim_start_matches('\u{feff}').trim();
    if body.is_empty() {
        return Err("empty http body".into());
    }
    Ok(body.to_string())
}

/// 粗判 JSON 数组是否收全 (括号平衡且以 ] 结束).
fn json_array_complete(body: &[u8]) -> bool {
    let b = trim_ascii(body);
    if b.first() != Some(&b'[') || b.last() != Some(&b']') {
        return false;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for &c in b {
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0 && serde_json::from_slice::<Value>(b).is_ok()
}

fn trim_ascii(mut b: &[u8]) -> &[u8] {
    while b.first().is_some_and(u8::is_ascii_whitespace) {
        b = &b[1..];
    }
    while b.last().is_some_and(u8::is_ascii_whitespace) {
        b = &b[..b.len() - 1];
    }
    b
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

fn parse_content_length(head: &str) -> Option<usize> {
    for line in head.lines() {
        let line = line.trim();
        if let Some(rest) = line
            .strip_prefix("Content-Length:")
            .or_else(|| line.strip_prefix("content-length:"))
        {
            return rest.trim().parse().ok();
        }
    }
    None
}

struct WsClient {
    stream: TcpStream,
    buf: Vec<u8>,
    next_id: u64,
}

/// 单次 CDP 调用的总时限, 与 pipe 路径的 evaluate 上限一致.
const WS_CALL_TIMEOUT: Duration = Duration::from_millis(2500);

impl WsClient {
    fn connect(url: &str, timeout: Duration) -> Result<Self, String> {
        let url = url
            .strip_prefix("ws://")
            .ok_or_else(|| "only ws://".to_string())?;
        let (hostport, path) = url
            .split_once('/')
            .map(|(h, p)| (h, format!("/{p}")))
            .unwrap_or((url, "/".into()));
        let mut stream = TcpStream::connect(hostport).map_err(|e| format!("ws connect: {e}"))?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| e.to_string())?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|e| e.to_string())?;
        let key = base64_16_rand();
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {hostport}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\
             \r\n"
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| e.to_string())?;
        let mut header = Vec::new();
        let mut tmp = [0u8; 1];
        loop {
            let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("ws handshake eof".into());
            }
            header.push(tmp[0]);
            if header.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
            if header.len() > 8192 {
                return Err("ws handshake too large".into());
            }
        }
        let hs = String::from_utf8_lossy(&header);
        if !hs.contains("101") {
            // 按字符截断: 按字节切可能落在 UTF-8 中间直接 panic.
            let head: String = hs.chars().take(200).collect();
            return Err(format!("ws handshake fail: {head}"));
        }
        Ok(Self {
            stream,
            buf: Vec::new(),
            next_id: 0,
        })
    }

    fn call(&mut self, method: &str, params: Option<Value>) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({"id": id, "method": method});
        if let Some(p) = params {
            msg["params"] = p;
        }
        self.send_text(&msg.to_string())?;
        // 总时限兜底, 别把轮询线程挂死.
        let deadline = std::time::Instant::now() + WS_CALL_TIMEOUT;
        self.stream
            .set_read_timeout(Some(WS_CALL_TIMEOUT))
            .map_err(|e| e.to_string())?;
        loop {
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "reply timeout after {}ms for {method}",
                    WS_CALL_TIMEOUT.as_millis()
                ));
            }
            let raw = match self.recv_text() {
                Ok(raw) => raw,
                Err(e) => {
                    // 归为总时限超时.
                    if std::time::Instant::now() >= deadline {
                        return Err(format!(
                            "reply timeout after {}ms for {method}",
                            WS_CALL_TIMEOUT.as_millis()
                        ));
                    }
                    return Err(e);
                }
            };
            let v: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                if let Some(err) = v.get("error") {
                    return Err(format!("cdp error: {err}"));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    fn eval_value(&mut self, expression: &str) -> Result<Value, String> {
        // awaitPromise 要 false, userGesture 要 true.
        let result = self.call(
            "Runtime.evaluate",
            Some(json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": false,
                "userGesture": true,
            })),
        )?;
        let r = result.get("result").cloned().unwrap_or(Value::Null);
        if r.get("subtype").and_then(|x| x.as_str()) == Some("error") {
            return Err(format!("js error: {r}"));
        }
        Ok(r.get("value").cloned().unwrap_or(Value::Null))
    }

    fn send_text(&mut self, text: &str) -> Result<(), String> {
        let payload = text.as_bytes();
        // 每帧换一个即可.
        let t = WS_KEY_SEQ.fetch_add(1, Ordering::Relaxed) as u32 ^ 0x5a5a_1234;
        let mask = t.to_le_bytes();
        let mut frame = Vec::with_capacity(2 + 8 + 4 + payload.len());
        frame.push(0x81); // 末帧文本
        let n = payload.len();
        if n < 126 {
            frame.push(0x80 | (n as u8));
        } else if n < 65536 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(n as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        self.stream.write_all(&frame).map_err(|e| e.to_string())
    }

    fn recv_text(&mut self) -> Result<String, String> {
        loop {
            while self.buf.len() < 2 {
                self.read_more()?;
            }
            let b1 = self.buf[0];
            let b2 = self.buf[1];
            let opcode = b1 & 0x0f;
            let masked = (b2 & 0x80) != 0;
            let mut len = (b2 & 0x7f) as usize;
            let mut off = 2;
            if len == 126 {
                while self.buf.len() < 4 {
                    self.read_more()?;
                }
                len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
                off = 4;
            } else if len == 127 {
                while self.buf.len() < 10 {
                    self.read_more()?;
                }
                len = u64::from_be_bytes(self.buf[2..10].try_into().unwrap()) as usize;
                off = 10;
            }
            let mask_len = if masked { 4 } else { 0 };
            while self.buf.len() < off + mask_len + len {
                self.read_more()?;
            }
            let mask = if masked {
                let m = [
                    self.buf[off],
                    self.buf[off + 1],
                    self.buf[off + 2],
                    self.buf[off + 3],
                ];
                off += 4;
                m
            } else {
                [0u8; 4]
            };
            let mut payload = self.buf[off..off + len].to_vec();
            self.buf.drain(..off + len);
            if masked {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            match opcode {
                0x1 => return String::from_utf8(payload).map_err(|e| e.to_string()),
                0x8 => return Err("ws closed".into()),
                0x9 => {
                    // 回 pong.
                    let mut frame = vec![0x8a];
                    if payload.len() < 126 {
                        frame.push(0x80 | payload.len() as u8);
                    } else {
                        return Err("ping too large".into());
                    }
                    let mask = [1u8, 2, 3, 4];
                    frame.extend_from_slice(&mask);
                    for (i, b) in payload.iter().enumerate() {
                        frame.push(b ^ mask[i % 4]);
                    }
                    self.stream.write_all(&frame).map_err(|e| e.to_string())?;
                }
                _ => {}
            }
        }
    }

    fn read_more(&mut self) -> Result<(), String> {
        let mut tmp = [0u8; 4096];
        let n = self.stream.read(&mut tmp).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("ws eof".into());
        }
        self.buf.extend_from_slice(&tmp[..n]);
        Ok(())
    }
}

impl EvalTarget for WsClient {
    fn eval(&mut self, _phase: &str, js: &str) -> Result<Value, String> {
        self.eval_value(js)
    }
}

/// ws key 计数器: 同一秒内多次握手也不重复.
static WS_KEY_SEQ: AtomicU64 = AtomicU64::new(0);

/// Sec-WebSocket-Key 用的 16 字节. 非密码学, CEF 只看长度与 base64.
fn base64_16_rand() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = WS_KEY_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut raw = [0u8; 16];
    raw[..8].copy_from_slice(&nanos.to_le_bytes());
    raw[8..].copy_from_slice(&seq.to_le_bytes());
    base64_encode(&raw)
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i < data.len() {
        let b0 = data[i];
        let b1 = if i + 1 < data.len() { data[i + 1] } else { 0 };
        let b2 = if i + 2 < data.len() { data[i + 2] } else { 0 };
        out.push(T[(b0 >> 2) as usize] as char);
        out.push(T[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < data.len() {
            out.push(T[(((b1 & 0xf) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < data.len() {
            out.push(T[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 客户端窗口的 url 就是这几种空壳; 认错了配置页就没地方挂.
    #[test]
    fn client_windows_are_told_apart_from_web_pages() {
        assert_eq!(
            classify_target("about:blank?createflags=274&minwidth=1010", "Steam"),
            TargetKind::ClientUi
        );
        assert_eq!(
            classify_target(
                "data:text/html,<body></body><!--tracking:x:/library/home-->",
                ""
            ),
            TargetKind::ClientUi
        );
        assert_eq!(
            classify_target("https://store.steampowered.com/app/570/", "Dota"),
            TargetKind::Store
        );
    }

    /// 共享上下文没有可见 DOM, 弹出菜单也不该挂东西.
    #[test]
    fn shared_context_and_popups_are_skipped() {
        assert_eq!(
            classify_target("https://steamloopback.host/index.html", "SharedJSContext"),
            TargetKind::Skip
        );
        assert_eq!(
            classify_target("about:blank", "Supernav Menu"),
            TargetKind::Skip
        );
        assert_eq!(
            classify_target("https://steamcommunity.com/app/570", "Community"),
            TargetKind::Skip
        );
    }

    #[test]
    fn library_popup_target_is_narrower_than_the_general_menu_skip() {
        assert!(is_popup_menu_target("about:blank", "Library Context Menu"));
        assert!(!is_popup_menu_target("about:blank", "Supernav Menu"));
        assert!(!is_popup_menu_target(
            "https://store.steampowered.com/app/570",
            "Library Context Menu"
        ));
    }

    /// 没有 userGesture 会被当弹窗拦掉.
    #[test]
    fn evaluate_carries_a_user_gesture() {
        let js = include_str!("cdp_bridge.rs");
        assert_eq!(js.matches("\"userGesture\": true").count(), 1);
    }

    #[test]
    fn escape_key_events_use_cdp_input_fields() {
        let down = escape_key_event("keyDown");
        let up = escape_key_event("keyUp");
        for event in [&down, &up] {
            assert_eq!(event["key"], "Escape");
            assert_eq!(event["code"], "Escape");
            assert_eq!(event["windowsVirtualKeyCode"], 27);
            assert_eq!(event["nativeVirtualKeyCode"], 27);
        }
        assert_eq!(down["type"], "keyDown");
        assert_eq!(up["type"], "keyUp");
    }

    /// already/off 是常态, 记进日志就是每 600ms 刷一行.
    #[test]
    fn only_real_changes_count_as_news() {
        assert!(is_mount_news(&json!("near-cart 570")));
        assert!(is_mount_news(&json!("moved 570")));
        assert!(is_mount_news(&json!("removed")));
        assert!(is_mount_news(&Value::Null));
        assert!(!is_mount_news(&json!("already")));
        assert!(!is_mount_news(&json!("off")));
        assert!(!is_mount_news(&json!("no-appid")));
    }

    #[test]
    fn teardown_script_targets_our_button_only() {
        assert!(STORE_TEARDOWN_JS.contains("data-stt-store-btn"));
        assert!(STORE_TEARDOWN_JS.contains("\"off\""));
    }

    #[test]
    fn store_url_filter() {
        assert!(is_store_app_url(
            "https://store.steampowered.com/app/3240220/GTA/"
        ));
        assert!(!is_store_app_url("https://store.steampowered.com/"));
        assert!(!is_store_app_url(
            "https://store.steampowered.com/news/app/593110/"
        ));
        assert!(!is_store_app_url(
            "https://store.steampowered.com/agecheck/app/3240220/"
        ));
        assert!(!is_store_app_url("https://steamloopback.host/index.html"));
    }

    #[test]
    fn cdp_js_renders_the_store_button() {
        let s = cdp_store_inject_js();
        assert!(s.contains("data-stt-store-btn"));
        // 结果回写靠 data-stt-app 对号入座.
        assert!(s.contains("data-stt-app"));
        // 兜底按钮要能在购买区渲染好之后搬回购物车旁.
        assert!(s.contains("data-stt-fallback"));
        assert!(s.contains("\"moved \""));
        assert!(s.contains("game_purchase_action_bg"));
        // 和购物车同一套按钮类.
        assert!(s.contains("btn_blue_steamui btn_medium"));
        assert!(s.contains("btn_grey_steamui btn_medium"));
        // 锚点不能被试玩版抢.
        assert!(s.contains("demo_above_purchase"));
        assert!(s.contains("data-ds-bundleid"));
        assert!(s.contains("margin-left:2px"));
        // 已添加入库, 分体按钮, 年龄确认和 DLC 菜单都要有.
        assert!(s.contains("__SteamToolsManaged"));
        assert!(s.contains("data-stt-chev"));
        assert!(s.contains("select_dlc"));
        assert!(s.contains("agecheck"));
        assert!(s.contains("已添加入库"));
        assert!(s.contains("添加入库"));
        // 真拥有 / 只解锁 DLC 的第三态.
        assert!(s.contains("__SteamToolsDlcOnly"));
        assert!(s.contains("isDlcOnly"));
        assert!(s.contains("解锁 DLC"));
        assert!(s.contains("已解锁 DLC"));
        assert!(s.contains("dlc_only=true"));
        // 点击后立刻弹信息条, 结果由宿主回写同 id.
        assert!(s.contains("jobBar"));
        assert!(s.contains("__STTUI"));
        assert!(s.contains("正在解锁 DLC"));
        assert!(s.contains("正在添加入库"));
        // 下拉菜单走套件样式, 右缘对齐按钮.
        assert!(s.contains("stt-ui-menu"));
        assert!(s.contains("stt-ui-menu-item"));
        assert!(s.contains("stt-ui-menu-sep"));
        assert!(s.contains("rect.right-mw"));
    }

    #[test]
    fn dlc_picker_texts_follow_dlc_only() {
        let normal = store_dlc_picker_js(730, "[]", false, false);
        assert!(normal.contains("选择要添加的 DLC"));
        assert!(normal.contains("确认添加"));
        assert!(!normal.contains("dlc_only:true"));
        assert!(!normal.contains("if(!ids.length)"));
        // 走统一弹窗套件.
        assert!(normal.contains("window.__STTUI.modal("));
        assert!(normal.contains("stt-ui-picker-list"));
        assert!(normal.contains("stt-ui-picker-filter-wrap"));
        assert!(normal.contains("stt-ui-picker-bar"));
        assert!(normal.contains("stt-ui-picker-link"));
        assert!(normal.contains("stt-ui-picker-name"));
        assert!(normal.contains("stt-ui-picker-id"));
        assert!(normal.contains("stt-ui-foot-note"));
        assert!(normal.contains("icon:\"list\""));
        // 筛选不丢已选项, 已选计数跟着更新.
        assert!(normal.contains("selected[itemId]=box.checked"));
        assert!(normal.contains("已选 "));
        let owned = store_dlc_picker_js(730, "[]", false, true);
        assert!(owned.contains("选择要解锁的 DLC"));
        assert!(owned.contains("确认解锁"));
        assert!(owned.contains("未找到可解锁的 DLC"));
        assert!(owned.contains("dlc_only:true"));
        // 空选直接取消, 不入队.
        assert!(owned.contains("if(!ids.length){ api.close(); return; }"));
        assert!(owned.contains("正在解锁 DLC"));
    }

    #[test]
    fn feedback_js_targets_our_button_and_escapes_label() {
        let js = store_button_result_js(570, true, "已添加入库 570");
        assert!(js.contains("data-stt-store-btn"));
        assert!(js.contains("data-stt-app"));
        assert!(js.contains("570"));
        assert!(js.contains("已添加入库 570"));
        // 最终文案以已添加开头就清 busy (含缺数据/未同步).
        assert!(js.contains("indexOf('已添加')===0"));
        // 已解锁文案同样清 busy.
        assert!(js.contains("indexOf('已解锁')===0"));
        // 危险字符不能原样进脚本.
        let bad = store_button_result_js(1, false, "失败: \"x\ny';pwn");
        assert!(bad.contains("失败:  x y  pwn"));
        assert!(!bad.contains("\"x"));
        assert!(!bad.contains("x\ny"));
        // 标签引号不能漏进字面量.
        assert!(bad.contains("btn_grey_steamui"));
        assert_eq!(
            bad.matches('\'').count(),
            store_button_result_js(1, false, "safe")
                .matches('\'')
                .count()
        );
    }

    #[test]
    fn missing_key_warn_js_lists_depots_and_is_idempotent() {
        let js = store_missing_key_warn_js(570, "下载密钥 (Depot 43, 7)");
        assert!(js.contains("AppID 570"));
        assert!(js.contains("Depot 43, 7"));
        assert!(js.contains("stt-missing-key"));
        assert!(js.contains("刷新清单"));
        // 走统一弹窗套件, 同 id 重开会替换旧弹窗.
        assert!(js.contains("window.__STTUI.modal("));
        assert!(js.contains(r#""tone":"warning""#));
        assert!(js.contains("知道了"));
    }

    #[test]
    fn missing_key_warn_js_renders_token_text() {
        let js = store_missing_key_warn_js(570, "访问令牌");
        assert!(js.contains("缺少访问令牌"));
        assert!(js.contains("stt-missing-key"));
        // 标题是通用文案.
        assert!(js.contains("缺少下载数据"));
    }

    #[test]
    fn missing_key_warn_js_escapes_hostile_text() {
        // 混入的脚本字符要剥掉.
        let js = store_missing_key_warn_js(1, "下载密钥\"; alert(1); //");
        assert!(!js.contains("; //"));
        assert!(!js.contains("alert(1);"));
        assert!(js.contains("stt-missing-key"));
    }

    #[test]
    fn why_clips_control_chars_and_length() {
        // 控制字符剥掉并截断.
        let long = format!("a\u{0}\r\n{}", "x".repeat(200));
        let clipped = clip_why(&long);
        assert_eq!(clipped.len(), 64);
        assert!(!clipped.contains('\0'));
        assert!(!clipped.contains('\r'));
        assert!(!clipped.contains('\n'));
        assert!(clipped.starts_with('a'));
        assert_eq!(clip_why("正常原因"), "正常原因");
    }

    /// 页面发不出到本机端口, 不留回传调用.
    #[test]
    fn cdp_js_does_not_call_out_to_a_local_port() {
        let s = cdp_store_inject_js();
        assert!(!s.contains("fetch("), "{s}");
    }

    #[test]
    fn ws_key_is_16_bytes_and_varies() {
        // 两次 key 不能相同.
        let a = base64_16_rand();
        let b = base64_16_rand();
        assert_eq!(a.len(), 24, "16 字节 base64 应为 24 字符");
        assert!(a.ends_with('='));
        assert_ne!(a, b);
    }

    #[test]
    fn parse_pending() {
        let v = json!([{"app_id": 570, "reason": "store_btn"}, {"app_id": 0}]);
        let simple = parse_pending_jobs(&v);
        assert_eq!(simple.len(), 1);
        assert_eq!(simple[0].app_id, 570);
        let jobs = parse_pending_jobs(&json!([{
            "app_id": 730,
            "mode": "select_dlc",
            "stage": "commit",
            "dlc_ids": [1, 2, 0],
            "reason": "store_dlc"
        }]));
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].app_id, 730);
        assert_eq!(jobs[0].mode, "select_dlc");
        assert_eq!(jobs[0].stage.as_deref(), Some("commit"));
        assert_eq!(jobs[0].dlc_ids, vec![1, 2]);
        assert!(!jobs[0].dlc_only);
        assert!(jobs[0].is_dlc_commit());
        let owned = parse_pending_jobs(&json!([{
            "app_id": 730,
            "mode": "full",
            "dlc_only": true
        }]));
        assert!(owned[0].dlc_only);
    }

    /// 整个 /json/version 响应和 Browser 字段值两种输入都要能解析.
    #[test]
    fn browser_major_parses_from_version_json() {
        let full = r#"{"Browser": "Chrome/126.0.0.0", "Protocol-Version": "1.3"}"#;
        assert_eq!(parse_browser_major(full), Some(126));
        assert_eq!(parse_browser_major("Chrome/126.0.0.0"), Some(126));
        assert_eq!(parse_browser_major("Chrome/100"), Some(100));
        assert_eq!(parse_browser_major("Chrome/111"), Some(111));
    }

    #[test]
    fn browser_major_rejects_garbage() {
        assert_eq!(parse_browser_major("garbage"), None);
        assert_eq!(parse_browser_major(""), None);
        assert_eq!(parse_browser_major(r#"{"Browser": "Safari/17.4"}"#), None);
        assert_eq!(parse_browser_major("Chrome/"), None);
        assert_eq!(parse_browser_major("Chrome/abc"), None);
    }

    /// 回退校验只认 steamui 文档特征, 普通站点不算.
    #[test]
    fn steamui_target_signatures() {
        assert!(looks_like_steamui_target(
            "about:blank?createflags=274&minwidth=1010"
        ));
        assert!(looks_like_steamui_target(
            "data:text/html,<body></body><!--tracking:x:/library/home-->"
        ));
        assert!(looks_like_steamui_target(
            "https://steamloopback.host/index.html"
        ));
        assert!(!looks_like_steamui_target("https://evil.example/"));
        assert!(!looks_like_steamui_target("about:blank"));
        assert!(!looks_like_steamui_target(
            "https://store.steampowered.com/app/570/"
        ));
    }

    /// 不回复时必须在总时限内失败.
    #[test]
    fn ws_call_bounds_reply_wait_with_deadline() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut tmp = [0u8; 1];
            while req.len() < 8192 && !req.windows(4).any(|w| w == b"\r\n\r\n") {
                if sock.read(&mut tmp).unwrap() == 0 {
                    break;
                }
                req.push(tmp[0]);
            }
            // 101 握手完成, 之后保持连接但永不回复.
            sock.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\n\
                  Upgrade: websocket\r\n\
                  Connection: Upgrade\r\n\
                  Sec-WebSocket-Accept: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\r\n\
                  \r\n",
            )
            .unwrap();
            std::thread::sleep(std::time::Duration::from_secs(4));
        });

        let ws_url = format!("ws://{addr}/devtools/page/probe");
        // 读超时比总时限长, 靠 deadline 拦.
        let mut client = WsClient::connect(&ws_url, Duration::from_secs(10)).unwrap();
        let start = std::time::Instant::now();
        let err = client.call("Runtime.evaluate", None).unwrap_err();
        let elapsed = start.elapsed();
        assert!(err.contains("reply timeout"), "预期超时分类, 实际: {err}");
        assert!(
            elapsed >= Duration::from_millis(2500) && elapsed < Duration::from_secs(6),
            "超时边界不对: {elapsed:?}"
        );
        server.join().unwrap();
    }
}
