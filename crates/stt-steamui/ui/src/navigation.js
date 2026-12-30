window.__SteamToolsReadNav=function(){
  var d=document,b=d.body;
  var out={s:"empty",want:false,has:false,q:[],menu_app:0};
  // 状态先报完再谈别的: 空文档也要报出尺寸与可见性, 否则宿主挑不出该画在哪个视图.
  var q=window.__SteamToolsIntents||[];
  window.__SteamToolsIntents=[];
  out.q=q;
  var panel=d.getElementById("stt-panel");
  out.has=!!panel&&!panel.classList.contains("stt-panel-closing");
  out.fresh=!!window.__SteamToolsLocalOpen;
  window.__SteamToolsLocalOpen=false;
  // 打开和关闭事件只消费一次. 面板所属的视图由宿主决定.
  out.want=!!window.__SteamToolsWant;
  window.__SteamToolsWant=false;
  out.want_page=window.__SteamToolsWantPage||"";
  window.__SteamToolsWantPage="";
  out.why=window.__SteamToolsWantWhy||"";
  window.__SteamToolsWantWhy="";
  out.closed=!!window.__SteamToolsClosed;
  window.__SteamToolsClosed=false;
  // 共享上下文有时只有 1x1, 宿主需要同时判断尺寸和可见性.
  out.vis=(d.visibilityState!=="hidden");
  out.w=window.innerWidth; out.h=window.innerHeight;
  out.menu=!!window.__SteamToolsMenuHandler;
  var mc=window.__SteamToolsMenuContext;
  if(mc&&mc.seq!==window.__SteamToolsMenuReported){
    out.menu_app=Number(mc.app_id)||0;
    out.menu_x=Number(mc.x);
    out.menu_y=Number(mc.y);
    window.__SteamToolsMenuReported=mc.seq;
  }
  if(!b||!b.children.length) return out;

  function openFor(e,page){
    try{e.preventDefault();e.stopPropagation();}catch(x){}
    // 面板和导航同窗时直接响应. 数据仍由宿主在下一轮确认.
    if(window.__SteamToolsLocalAllowed){
      var live=window.__SteamToolsPanel;
      if(live&&typeof live.go==="function"&&d.getElementById("stt-panel")){
        if(page)live.go(page);
        if(window.__SteamToolsWant)window.__SteamToolsWantPage=page;
        return;
      }
      if(typeof window.__SteamToolsOpenLocal==="function"){
        try{
          window.__SteamToolsOpenLocal(page);
          window.__SteamToolsLocalOpen=!!window.__SteamToolsPanel;
        }catch(err){window.__SteamToolsOpenLocal=null;}
      }
    }
    window.__SteamToolsClosed=false;
    // 记下这一下是谁点的: 真实点击 isTrusted 为真, 脚本合成的为假.
    try{
      window.__SteamToolsWantWhy=(e&&e.type?e.type:"?")
        +(e&&e.isTrusted?":user":":synthetic");
    }catch(x2){}
    window.__SteamToolsWantPage=page||"";
    window.__SteamToolsWant=true;
  }
  function open(e){ openFor(e,""); }
  // 顶部一行等高、文字都很短的兄弟节点 = 导航 tab 行.
  // 不认类名也不认文案 (要考虑多语言); 允许夹着没文字的图标 (前进/后退箭头).
  //
  // 菜单栏和标签行很相似. 标签行字更大, 位置更靠下.
  // 设置弹窗里也有横排的短标签 (自动/小/中/大), 它们离顶边远, 只认贴顶那一行.
  function findTabs(){
    var els=d.querySelectorAll("div,nav,ul"),lim=Math.min(els.length,4000);
    var best=null,bestScore=-1;
    for(var i=0;i<lim;i++){
      var e=els[i],kids=e.children;
      if(kids.length<3||kids.length>10) continue;
      var r=e.getBoundingClientRect();
      if(r.top>110||r.height<16||r.height>72||r.width<160) continue;
      var top=null,ok=true,n=0,h=0;
      for(var j=0;j<kids.length;j++){
        var kr=kids[j].getBoundingClientRect(),t=(kids[j].textContent||"").trim();
        if(kr.width<1||kr.height<1) continue;
        if(t.length>28){ok=false;break;}
        if(kr.height<12){ok=false;break;}
        if(top===null)top=kr.top; else if(Math.abs(kr.top-top)>8){ok=false;break;}
        if(t){ n++; if(kr.height>h) h=kr.height; }
      }
      if(!ok||n<3) continue;
      var score=h*4+r.top;
      if(score>bestScore){ bestScore=score; best=e; }
    }
    return best;
  }
  // 克隆最后一个有文字的 tab, 紧挨着用户名排列.
  function mountTab(tabs){
    var src=null;
    for(var i=tabs.children.length-1;i>=0;i--){
      if((tabs.children[i].textContent||"").trim()){ src=tabs.children[i]; break; }
    }
    if(!src) return false;
    var mine=src.cloneNode(false);
    mine.className=String(src.className||"").split(/\s+/).filter(function(c){
      return c && !/active|select|current|highlight/i.test(c);
    }).join(" ");
    if(mine.removeAttribute) mine.removeAttribute("id");
    mine.textContent="SteamTools";
    mine.setAttribute("data-stt-nav","1");
    mine.style.cursor="pointer";
    mine.addEventListener("click",open,true);
    tabs.appendChild(mine);
    var link=mine.cloneNode(false);
    link.textContent="联机";
    link.setAttribute("data-stt-nav","connect");
    link.addEventListener("click",function(e){ openFor(e,"connect"); },true);
    tabs.appendChild(link);
    window.__SteamToolsNavRow=tabs;
    window.__SteamToolsNavNodes=[mine,link];
    return true;
  }
  function recon(){
    var els=d.querySelectorAll("div,nav,ul"),a=[];
    for(var i=0;i<els.length&&a.length<24;i++){
      var e=els[i],r=e.getBoundingClientRect();
      if(r.top>180||r.height<12||r.width<60) continue;
      var kt=[];
      for(var j=0;j<e.children.length&&j<6;j++){
        var kr=e.children[j].getBoundingClientRect();
        kt.push(((e.children[j].textContent||"").trim().slice(0,12)||"-")
          +"@"+Math.round(kr.top)+"h"+Math.round(kr.height));
      }
      a.push(e.tagName+"."+String(e.className||"").slice(0,44)
        +" kids="+e.children.length
        +" box="+Math.round(r.left)+","+Math.round(r.top)+","+Math.round(r.width)+"x"+Math.round(r.height)
        +" ["+kt.join(",")+"]");
    }
    return a.join(" | ");
  }

  // 入口只认用户名旁那两个真 tab: 同一文档多重复制时每类只留第一个.
  // 导航行认不出来宁可没有入口, 不再挂右下角悬浮按钮 (多个窗口各挂一个就是无处不在的来源).
  var refs=window.__SteamToolsNavNodes,row=window.__SteamToolsNavRow;
  if(!window.__SteamToolsMountEntry&&!refs&&!row){ out.s="guest"; return out; }
  // 绝大多数轮次只查节点引用. 偶尔完整检查一次, 清掉宿主复制的入口.
  if(window.__SteamToolsMountEntry&&refs&&row&&row.isConnected&&
      refs[0].parentNode===row&&refs[1].parentNode===row&&
      refs[0].getAttribute("data-stt-nav")==="1"&&refs[1].getAttribute("data-stt-nav")==="connect"){
    window.__SteamToolsNavChecks=(window.__SteamToolsNavChecks||0)+1;
    if(window.__SteamToolsNavChecks%24){ out.s="already"; return out; }
  }
  var mines=d.querySelectorAll("[data-stt-nav]");
  var mine=null,link=null;
  for(var k=0;k<mines.length;k++){
    var kind=mines[k].getAttribute("data-stt-nav");
    if(kind==="connect"){ if(link){ if(mines[k].remove) mines[k].remove(); } else link=mines[k]; }
    else { if(mine){ if(mines[k].remove) mines[k].remove(); } else mine=mines[k]; }
  }
  if(!window.__SteamToolsMountEntry){
    if(mine && mine.remove) mine.remove();
    if(link && link.remove) link.remove();
    window.__SteamToolsNavNodes=window.__SteamToolsNavRow=null;
    out.s="guest";
    return out;
  }
  if(refs&&mine===refs[0]&&link===refs[1]&&mine.parentNode===row&&link.parentNode===row){
    out.s="already"; return out;
  }
  window.__SteamToolsNavNodes=window.__SteamToolsNavRow=null;
  if(mine && mine.remove) mine.remove();
  if(link && link.remove) link.remove();
  // 隐藏窗口和小弹窗不需要逐个检查布局.
  if(!out.vis||out.w<400||out.h<400){ out.s="small"; return out; }
  if(d.getElementsByTagName("*").length<30){ out.s="sparse"; return out; }
  var tabs=findTabs();
  if(tabs && mountTab(tabs)){
    out.s="nav";
    return out;
  }
  // 找不到就只回报勘察样本, 不显示兜底入口; 界面稳定后再给一次样本供排查.
  if(window.__SteamToolsRescan===undefined) window.__SteamToolsRescan=0;
  window.__SteamToolsRescan++;
  if(window.__SteamToolsRescan>=24 && window.__SteamToolsRecon!==2){
    window.__SteamToolsRecon=2; out.recon=recon();
  }
  out.s="norow";
  return out;
};
window.__SteamToolsReadNav()
