//! 商店页 DOM 注入脚本, 点击只入队 app_id.

/// 写入 store_inject.js 的脚本正文, 用 r## 避免提前结束.
/// 同一窗口会先空白再导航, 脚本必须可重复执行, 不能跑过一次就永久 return.
pub const STORE_INJECT_JS: &str = r##"
(function () {
  window.__SteamToolsPending = window.__SteamToolsPending || [];

  function appIdFromLocation() {
    var path = String(location.pathname || "");
    var m = path.match(/^\/(?:agecheck\/)?app\/(\d+)(?:\/|$)/);
    return m ? m[1] : null;
  }

  function isOwnedUi() {
    return !!document.querySelector(
      ".game_area_already_owned, .game_area_already_owned_ctn, .already_in_library"
    );
  }

  function enqueue(appId, reason, dlcOnly) {
    if (!appId) return;
    var id = String(appId);
    var item = {
      app_id: Number(id),
      mode: "full",
      reason: reason || "click",
      href: String(location.href || ""),
      ts: Date.now(),
    };
    if (dlcOnly) item.dlc_only = true;
    window.__SteamToolsPending.push(item);
    try {
      console.log("[SteamTools] queued app_id=" + id + " reason=" + (reason || "click"));
    } catch (e) {}
  }

  // 借 Steam 自己的按钮类 (btn_blue_steamui + btn_medium),
  // 渐变/字号/圆角/高度与「添加至购物车」完全一致; 返回文字所在的 span.
  // 已拥有时文案是「解锁 DLC」, 走只写 DLC 的入库.
  function styleBtn(el, owned) {
    el.className = "btn_blue_steamui btn_medium";
    el.setAttribute("role", "button");
    el.setAttribute("data-stt-store-btn", "1");
    el.style.cssText = "cursor:pointer;margin-left:2px;";
    var label = document.createElement("span");
    label.textContent = owned ? "解锁 DLC" : "添加入库";
    el.appendChild(label);
    return label;
  }

  function findAnchor() {
    // 本体购买行的 .game_purchase_action_bg; 跳过试玩版与捆绑包区块.
    var games = document.querySelectorAll(".game_area_purchase_game");
    for (var i = 0; i < games.length; i++) {
      var g = games[i];
      if (String(g.className).indexOf("demo_above_purchase") >= 0) continue;
      if (g.closest && (g.closest(".demo_above_purchase") || g.closest("[data-ds-bundleid]")))
        continue;
      var c = g.querySelector(".btn_addtocart");
      if (c && c.parentElement) return c.parentElement;
      var b = g.querySelector(".game_purchase_action_bg");
      if (b) return b;
    }
    var cart = document.querySelector(".btn_addtocart");
    return (
      (cart && cart.parentElement) ||
      document.querySelector(".game_purchase_action_bg") ||
      document.querySelector(".game_purchase_action") ||
      document.querySelector("#game_area_purchase") ||
      document.querySelector(".game_area_purchase_game") ||
      document.querySelector(".game_area_already_owned")
    );
  }

  function mountOnce() {
    if (document.querySelector("[data-stt-store-btn]")) return true;
    if (/agecheck/i.test(location.pathname || "")) return false;
    var appId = appIdFromLocation();
    if (!appId) return false;

    var owned = isOwnedUi();
    var btn = document.createElement("a");
    var label = styleBtn(btn, owned);
    btn.addEventListener("click", function (ev) {
      try {
        ev.preventDefault();
        ev.stopPropagation();
      } catch (e) {}
      enqueue(appId, owned ? "store_dlc" : "store_btn", owned);
      label.textContent = "已排队";
      btn.className = "btn_grey_steamui btn_medium";
      btn.style.cursor = "default";
      try {
        if (window.__STTUI && window.__STTUI.infobar) {
          window.__STTUI.infobar({
            id: "stt-job-" + appId,
            tone: "progress",
            title: owned ? "正在解锁 DLC" : "正在添加入库",
            message: "AppID " + appId + " · 已加入队列",
            duration: 0,
          });
        }
      } catch (e) {}
    });

    var anchor = findAnchor();
    if (anchor) {
      anchor.appendChild(btn);
    } else {
      // 锚点未就绪时仍挂固定按钮, 保证狗粮可见.
      btn.style.position = "fixed";
      btn.style.right = "24px";
      btn.style.bottom = "88px";
      btn.style.marginLeft = "0";
      btn.style.boxShadow = "0 2px 8px rgba(0,0,0,.4)";
      (document.body || document.documentElement).appendChild(btn);
    }
    try {
      console.log(
        "[SteamTools] store button mounted app_id=" +
          appId +
          " owned=" +
          owned +
          " anchor=" +
          !!anchor +
          " href=" +
          location.href
      );
    } catch (e) {}
    return true;
  }

  function tick() {
    try {
      mountOnce();
    } catch (e) {
      try {
        console.warn("[SteamTools] mount error", e);
      } catch (e2) {}
    }
  }

  // 每次注入都 tick; 观察器/定时器只装一次.
  tick();
  if (!window.__SteamToolsStoreInjected) {
    window.__SteamToolsStoreInjected = true;
    var n = 0;
    window.__SteamToolsStoreTimer = setInterval(function () {
      tick();
      n += 1;
      if (n > 120) clearInterval(window.__SteamToolsStoreTimer);
    }, 500);
    try {
      var mo = new MutationObserver(function () {
        tick();
      });
      mo.observe(document.documentElement || document.body, {
        childList: true,
        subtree: true,
      });
      window.__SteamToolsStoreMo = mo;
    } catch (e) {}
  }
})();
"##;

pub fn app_id_from_store_path(path_or_url: &str) -> Option<u32> {
    let s = path_or_url.trim();
    let path = if let Some(rest) = s.strip_prefix("https://") {
        rest.find('/').map(|i| &rest[i..]).unwrap_or("/")
    } else if let Some(rest) = s.strip_prefix("http://") {
        rest.find('/').map(|i| &rest[i..]).unwrap_or("/")
    } else {
        s
    };
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let path = path.strip_prefix("/agecheck").unwrap_or(path);
    let rest = path.strip_prefix("/app/")?;
    let bytes = rest.as_bytes();
    let end = bytes
        .iter()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(bytes.len());
    if end == 0 || (end < bytes.len() && bytes[end] != b'/') {
        return None;
    }
    rest[..end].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_app_urls() {
        assert_eq!(
            app_id_from_store_path(
                "https://store.steampowered.com/app/3240220/Grand_Theft_Auto_V/"
            ),
            Some(3240220)
        );
        assert_eq!(
            app_id_from_store_path("https://store.steampowered.com/agecheck/app/3240220/"),
            Some(3240220)
        );
        assert_eq!(app_id_from_store_path("/app/570"), Some(570));
        assert_eq!(
            app_id_from_store_path("https://store.steampowered.com/news/app/593110/"),
            None
        );
        assert_eq!(
            app_id_from_store_path("https://steamloopback.host/index.html"),
            None
        );
    }

    #[test]
    fn inject_js_has_markers() {
        assert!(STORE_INJECT_JS.contains("data-stt-store-btn"));
        assert!(STORE_INJECT_JS.contains("__SteamToolsPending"));
        assert!(STORE_INJECT_JS.contains("btn_addtocart"));
        assert!(STORE_INJECT_JS.contains("game_area_already_owned"));
        // 可重复注入: 不能在文件头就永久 return.
        assert!(!STORE_INJECT_JS
            .trim_start()
            .starts_with("(function () {\n  if (window.__SteamToolsStoreInjected) return;"));
        assert!(STORE_INJECT_JS.contains("findAnchor"));
        // 外观借 Steam 自己的按钮类, 不再手写像素.
        assert!(STORE_INJECT_JS.contains("btn_blue_steamui"));
        assert!(STORE_INJECT_JS.contains("btn_medium"));
        // 已拥有时不再是死按钮, 改成解锁 DLC.
        assert!(STORE_INJECT_JS.contains("解锁 DLC"));
        assert!(STORE_INJECT_JS.contains("dlc_only"));
        // 点击后弹信息条 (套件在时).
        assert!(STORE_INJECT_JS.contains("__STTUI"));
        assert!(STORE_INJECT_JS.contains("正在解锁 DLC"));
    }
}
