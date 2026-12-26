//! Steam 内 UI 提示: 导出完成等需要用户确认的弹窗.

/// 由宿主投递到 Steam 界面的一次性提示.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiNotice {
    pub app_id: u32,
    pub title: String,
    /// 正文主标题, 例如游戏名.
    pub headline: String,
    /// 补充说明, 例如来源与保存结果.
    pub subtitle: String,
    /// 导出文件路径.
    pub path: String,
    /// 统计标签.
    pub meta: Vec<String>,
    /// 缺少密钥 / manifest 等提示; 为空不显示.
    pub warning: String,
}

const EXPORT_NOTICE_CSS: &str = r##"
#stt-export-notice {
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
#stt-export-notice *, #stt-export-notice *::before, #stt-export-notice *::after { box-sizing: border-box; }
#stt-export-notice .stt-export-card {
  width: 480px;
  max-width: 100%;
  overflow: hidden;
  border: 1px solid #0f0f0f;
  border-radius: 3px;
  background: #1a1a1a;
  box-shadow: 0 18px 60px rgba(0, 0, 0, .65);
}
#stt-export-notice .stt-export-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 16px 20px 14px 24px;
  border-bottom: 1px solid rgba(255, 255, 255, .07);
  background: #1e1e1e;
}
#stt-export-notice .stt-export-title {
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
#stt-export-notice .stt-export-mark {
  display: inline-flex;
  width: 20px;
  height: 20px;
  flex: none;
  color: #66c0f4;
}
#stt-export-notice.is-warning .stt-export-mark { color: #e8c87e; }
#stt-export-notice .stt-export-mark svg { width: 20px; height: 20px; display: block; }
#stt-export-notice .stt-export-close {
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
#stt-export-notice .stt-export-close:hover { background: rgba(255, 255, 255, .1); color: #fff; }
#stt-export-notice .stt-export-close:focus-visible,
#stt-export-notice .stt-export-btn:focus-visible {
  outline: 2px solid #66c0f4;
  outline-offset: 2px;
}
#stt-export-notice .stt-export-body { padding: 20px 24px 22px; }
#stt-export-notice .stt-export-headline {
  color: rgba(255, 255, 255, .92);
  font-size: 15px;
  font-weight: 600;
  line-height: 21px;
  overflow-wrap: anywhere;
}
#stt-export-notice .stt-export-sub {
  margin-top: 4px;
  color: rgba(255, 255, 255, .46);
  font-size: 12px;
  line-height: 17px;
  overflow-wrap: anywhere;
}
#stt-export-notice .stt-export-path-label {
  margin-top: 16px;
  color: rgba(255, 255, 255, .42);
  font-size: 11px;
  font-weight: 600;
  line-height: 16px;
  letter-spacing: .2px;
}
#stt-export-notice .stt-export-path {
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
#stt-export-notice .stt-export-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 12px;
}
#stt-export-notice .stt-export-chip {
  padding: 2px 7px;
  border: 1px solid rgba(255, 255, 255, .16);
  border-radius: 2px;
  color: rgba(255, 255, 255, .62);
  font-size: 11px;
  line-height: 16px;
}
#stt-export-notice .stt-export-warning {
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
#stt-export-notice .stt-export-foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  padding: 14px 24px 16px;
  border-top: 1px solid rgba(255, 255, 255, .07);
  background: #1e1e1e;
}
#stt-export-notice .stt-export-btn {
  padding: 6px 13px;
  border: 0;
  border-radius: 2px;
  font: inherit;
  font-size: 12.5px;
  line-height: 17px;
  cursor: pointer;
}
#stt-export-notice .stt-export-btn-secondary {
  background: rgba(255, 255, 255, .1);
  color: rgba(255, 255, 255, .86);
}
#stt-export-notice .stt-export-btn-secondary:hover {
  background: rgba(255, 255, 255, .18);
  color: #fff;
}
#stt-export-notice .stt-export-btn-primary {
  background: #0072c6;
  color: #fff;
  font-weight: 600;
}
#stt-export-notice .stt-export-btn-primary:hover { background: #1480d2; }
"##;

const EXPORT_NOTICE_JS: &str = r##"
(function(){
  if(document.visibilityState==="hidden"||window.innerWidth<400||window.innerHeight<400) return "skip";
  var data=__STT_NOTICE_DATA__;
  var d=document;
  var old=d.getElementById("stt-export-notice");
  if(old&&old.parentNode) old.parentNode.removeChild(old);
  var style=d.getElementById("stt-export-notice-style");
  if(!style){
    style=d.createElement("style");
    style.id="stt-export-notice-style";
    style.textContent=__STT_NOTICE_CSS__;
    (d.head||d.documentElement).appendChild(style);
  }
  function el(tag,cls,text){
    var node=d.createElement(tag);
    if(cls) node.className=cls;
    if(text!==undefined) node.textContent=text;
    return node;
  }
  var wrap=el("div","stt-export-notice");
  wrap.id="stt-export-notice";
  wrap.setAttribute("role","dialog");
  wrap.setAttribute("aria-modal","true");
  wrap.setAttribute("aria-labelledby","stt-export-notice-title");
  if(data.warning) wrap.className+=" is-warning";

  var card=el("div","stt-export-card");
  var head=el("div","stt-export-head");
  var title=el("div","stt-export-title");
  title.id="stt-export-notice-title";
  var mark=el("span","stt-export-mark");
  mark.innerHTML=data.warning
    ? '<svg viewBox="0 0 20 20" aria-hidden="true" focusable="false"><circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M10 6.4v4.6" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><circle cx="10" cy="13.8" r="1" fill="currentColor"/></svg>'
    : '<svg viewBox="0 0 20 20" aria-hidden="true" focusable="false"><circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M6.4 10.2l2.3 2.3 4.9-5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>';
  title.appendChild(mark);
  title.appendChild(el("span","",data.title));
  var closeX=el("button","stt-export-close","×");
  closeX.type="button";
  closeX.setAttribute("aria-label","关闭");
  head.appendChild(title);
  head.appendChild(closeX);

  var body=el("div","stt-export-body");
  body.appendChild(el("div","stt-export-headline",data.headline));
  if(data.subtitle) body.appendChild(el("div","stt-export-sub",data.subtitle));
  if(data.path){
    body.appendChild(el("div","stt-export-path-label","导出位置"));
    body.appendChild(el("div","stt-export-path",data.path));
  }
  if(data.meta&&data.meta.length){
    var meta=el("div","stt-export-meta");
    for(var i=0;i<data.meta.length;i++){
      meta.appendChild(el("span","stt-export-chip",data.meta[i]));
    }
    body.appendChild(meta);
  }
  if(data.warning) body.appendChild(el("div","stt-export-warning",data.warning));

  var foot=el("div","stt-export-foot");
  var closeBtn=el("button","stt-export-btn stt-export-btn-secondary","关闭");
  closeBtn.type="button";
  var openBtn=el("button","stt-export-btn stt-export-btn-primary","打开文件夹");
  openBtn.type="button";
  foot.appendChild(closeBtn);
  foot.appendChild(openBtn);

  card.appendChild(head);
  card.appendChild(body);
  card.appendChild(foot);
  wrap.appendChild(card);

  var focusables=[closeX,closeBtn,openBtn];
  function close(){
    if(wrap.parentNode) wrap.parentNode.removeChild(wrap);
    d.removeEventListener("keydown",onKey,true);
    var s=d.getElementById("stt-export-notice-style");
    if(s&&s.parentNode) s.parentNode.removeChild(s);
  }
  function onKey(ev){
    if(ev.key==="Escape"){
      ev.preventDefault();
      ev.stopPropagation();
      close();
      return;
    }
    if(ev.key==="Tab"){
      ev.preventDefault();
      ev.stopPropagation();
      var current=focusables.indexOf(d.activeElement);
      var step=ev.shiftKey?-1:1;
      var next=(current+step+focusables.length)%focusables.length;
      try{ focusables[next].focus(); }catch(e){}
    }
  }
  closeX.addEventListener("click",close);
  closeBtn.addEventListener("click",close);
  openBtn.addEventListener("click",function(){
    try{
      (window.__SteamToolsIntents=window.__SteamToolsIntents||[]).push({
        kind:"open_export_folder",
        app_id:data.appId
      });
    }catch(e){}
    close();
  });
  wrap.addEventListener("click",function(ev){ if(ev.target===wrap) close(); });
  d.addEventListener("keydown",onKey,true);
  (d.body||d.documentElement).appendChild(wrap);
  try{ openBtn.focus(); }catch(e){}
  return "shown";
})()
"##;

/// 在可见的 Steam 窗口里显示导出完成弹窗.
///
/// 点「打开文件夹」会向宿主发 `open_export_folder` 意图; 点「关闭」/Esc/遮罩只关弹窗.
pub fn export_done_notice_js(notice: &UiNotice) -> String {
    let data = serde_json::json!({
        "appId": notice.app_id,
        "title": notice.title,
        "headline": notice.headline,
        "subtitle": notice.subtitle,
        "path": notice.path,
        "meta": notice.meta,
        "warning": notice.warning,
    });
    let data_json = serde_json::to_string(&data).unwrap_or_else(|_| "{}".to_owned());
    let css_json = serde_json::to_string(EXPORT_NOTICE_CSS).unwrap_or_else(|_| "\"\"".to_owned());
    EXPORT_NOTICE_JS
        .replacen("__STT_NOTICE_CSS__", &css_json, 1)
        .replacen("__STT_NOTICE_DATA__", &data_json, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_notice() -> UiNotice {
        UiNotice {
            app_id: 730,
            title: "导出完成".into(),
            headline: "Counter-Strike 2".into(),
            subtitle: "清单包已保存 · 本机 Steam 数据".into(),
            path: r#"E:\Steam\x.zip"#.into(),
            meta: vec!["2 个 manifest".into(), "2 个本机密钥".into()],
            warning: "缺少密钥: 999".into(),
        }
    }

    #[test]
    fn export_notice_escapes_text_and_reports_action() {
        let js = export_done_notice_js(&sample_notice());
        assert!(js.contains("导出完成"));
        assert!(js.contains(r#"path":"E:\\Steam\\x.zip""#));
        assert!(js.contains(r#"warning":"缺少密钥: 999""#));
        assert!(js.contains(r#"kind:"open_export_folder""#));
        assert!(js.contains("app_id:data.appId"));
        assert!(js.contains("打开文件夹"));
        assert!(js.contains("关闭"));
        assert!(js.contains("#0072c6"));
        assert!(js.contains("#1a1a1a"));
    }
}
