// 按需加载到发起操作的库窗口. 游戏提供的文本只通过 textContent 展示.
(appId, t) => {
  if (!document.body) return false;
  window.__sttAchievements?.close();
  const host = document.createElement("div");
  const root = host.attachShadow({ mode: "closed" });
  root.innerHTML = `
    <style>
      :host { all: initial; color-scheme: dark }
      * { box-sizing: border-box }
      [hidden] { display: none !important }
      dialog {
        --line: #314151; --muted: #a6bbcf; --sky: #75caff; --gold: #ffcf72;
        margin: auto; padding: 0; overflow: hidden; color: #edf5fc; background: #16212e;
        border: 1px solid #496177; border-radius: 10px; box-shadow: 0 22px 90px #03070fc9;
        width: min(832px, 96vw); height: min(700px, 94vh); max-width: none; max-height: none;
        font: 14px/1.45 "Motiva Sans", "Segoe UI", "Microsoft YaHei UI", sans-serif;
        font-variant-numeric: tabular-nums; user-select: none;
      }
      dialog[open] { display: flex; flex-direction: column }
      dialog::backdrop { background: #060c17ab }
      header, nav, .row, footer, .group, .stat, #tabs, .actions, .field, .state {
        display: flex; align-items: center; gap: 10px
      }
      header, nav, .tools, footer { flex: none; padding-inline: 24px }
      header {
        position: relative; isolation: isolate; padding-block: 18px; gap: 18px;
        background: linear-gradient(115deg, #304d69, #1e3750 48%, #182c41);
        border-bottom: 1px solid #405970;
      }
      .landscape { position: absolute; inset: 0; width: 100%; height: 100%; z-index: -1; pointer-events: none }
      .cup { width: 70px; height: 60px; flex: none; filter: drop-shadow(0 3px 0 #10263c99) }
      h2 { font-size: 21px; font-weight: 650; line-height: 1.25; margin: 0 0 5px }
      .grow { min-width: 0; flex: 1 }
      #game { color: #c1d5e8; font-size: 13px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap }
      #total { width: min(32%, 226px); font-size: 13px; color: #c4d9ed }
      .stat { gap: 6px; align-items: baseline }
      #score { color: #f6fbff; font-weight: 600; font-size: 15px; white-space: nowrap }
      #percent { margin-left: auto; color: var(--gold); font-size: 17px; font-weight: 650 }
      progress { display: block; width: 100%; height: 6px; border: 0; margin-top: 7px }
      progress::-webkit-progress-bar { border-radius: 3px; background: #0e1d2d }
      progress::-webkit-progress-value { border-radius: 3px; background: linear-gradient(90deg,#e6a84e,#ffda82) }
      input, button, select { font: inherit; color: inherit; margin: 0 }
      button, select { cursor: pointer; background: #2e4154; border: 1px solid transparent; border-radius: 5px;
        padding: 8px 14px; line-height: 1.3; min-height: 36px }
      button:enabled:hover, select:enabled:hover { background: #40576c }
      button:disabled, select:disabled, label:has(input:disabled):not(.row) { opacity: .48; cursor: default }
      :focus-visible { outline: 2px solid var(--sky); outline-offset: 2px }
      #close { display: grid; place-items: center; padding: 0; min-height: 32px; width: 32px;
        background: transparent; color: #c7d8e9; flex: none; margin-right: -8px }
      #close:hover { background: #ffffff19 }
      .icon { width: 18px; height: 18px; flex: none; fill: none; stroke: currentColor;
        stroke-width: 1.8; stroke-linecap: round; stroke-linejoin: round }
      nav { padding-block: 16px 12px; gap: 16px }
      .field { gap: 8px; background: #101a25; border: 1px solid #394c5e; border-radius: 5px;
        padding-inline: 11px; color: var(--muted); min-width: 0; flex: 1 }
      .field:focus-within { border-color: var(--sky); box-shadow: 0 0 0 1px #75caff26 }
      #search { height: 36px; min-width: 0; width: 100%; padding: 0; outline: 0; border: none;
        background: transparent; color: #f1f7ff; font-size: 13px }
      #search::placeholder { color: #98aec4 }
      #tabs { gap: 3px; flex: none }
      #tabs button { font-size: 13px; color: #b6c9db; padding-inline: 10px; background: transparent }
      #tabs button:hover { background: #233445 }
      #tabs button[aria-pressed=true] { background: #254561; color: #a4ddff; border-color: #386585 }
      #tabs span { margin-left: 6px; font-size: 12px; opacity: .85 }
      #tabs .pending span { color: var(--gold); opacity: 1 }
      #filter { display: none; max-width: 44%; min-width: 0; padding-inline: 8px; font-size: 13px }
      .tools { color: var(--muted); font-size: 12px;
        padding-block: 1px 11px; border-bottom: 1px solid var(--line) }
      .group { width: fit-content; gap: 8px; cursor: pointer }
      .group:hover { color: #f2f8ff }
      input[type=checkbox] { appearance: none; border: 1.5px solid #758da4; border-radius: 4px; flex: none;
        width: 17px; height: 17px; display: grid; place-items: center; background: #101a25; cursor: inherit }
      input[type=checkbox]:is(:checked,:indeterminate) { background: var(--sky); border-color: var(--sky) }
      input[type=checkbox]:checked::after { content: ""; width: 4px; height: 8px; border: solid #0b243c;
        border-width: 0 2px 2px 0; transform: translateY(-1px) rotate(45deg) }
      input[type=checkbox]:indeterminate::after { content: ""; background: #0b243c; width: 9px; height: 2px }
      input[type=checkbox]:disabled { opacity: .48 }
      #list { overflow-y: auto; overscroll-behavior: contain; flex: 1; min-height: 0;
        scrollbar-width: thin; scrollbar-color: #50677c transparent }
      .row { position: relative; gap: 16px; cursor: pointer; padding: 13px 24px;
        min-height: 72px; overflow-wrap: anywhere; border-bottom: 1px solid #2a3949 }
      .row:hover { background: #1e3041 }
      .row:focus-within { outline: 1px solid var(--sky); outline-offset: -2px }
      .row strong { font-size: 15px; font-weight: 600; color: #edf5fc }
      .row small { display: block; font-size: 13px; color: var(--muted); margin-top: 3px }
      .row.locked { cursor: default }
      .row.locked strong { color: #c1cfdb }
      .row.changed { background: #1c384e; box-shadow: inset 3px 0 var(--sky) }
      .row.relock { background: #392f2c; box-shadow: inset 3px 0 #f7b277 }
      .status { flex: none; text-align: right; color: var(--muted); font-size: 13px; max-width: 33% }
      .state { gap: 6px; justify-content: flex-end }
      .state::before { content: ""; width: 7px; height: 7px; border: 1px solid currentColor; border-radius: 50%; flex: none }
      .yes .state { color: #9adbaf }
      .yes .state::before, .changed .state::before { background: currentColor }
      .changed .state { color: #90d7ff; font-weight: 600 }
      .relock .state { color: #ffc28d }
      .status small { font-size: 12px }
      #empty { color: var(--muted); margin: auto; padding: 16px; overflow: auto; text-align: center; overflow-wrap: anywhere }
      #clear { margin-top: 12px }
      footer { background: #111b27; border-top: 1px solid var(--line); padding-block: 14px; gap: 14px }
      #hint { font-size: 13px; color: #b6c8da; overflow-wrap: anywhere; max-height: 5.8em; overflow: auto }
      #hint.warn { color: #ffd091 }
      #hint.ok { color: #a0e1b6 }
      #reload { background: transparent; color: #b7ccdf; padding-inline: 8px }
      #reload:hover { color: #fbfdff }
      #save { min-width: 100px; background: #79ccff; color: #0c263c; font-weight: 600 }
      #save:enabled:hover { background: #9bd9ff }
      .actions { max-width: 100%; gap: 8px; justify-content: flex-end }
      .actions button { min-width: 0; overflow-wrap: anywhere }
      .discard #undo { color: #ffd1af; background: #633e30 }
      @media (max-width: 735px) {
        header, nav, .tools, footer, .row { padding-inline: 16px }
        header, nav, footer { gap: 10px }
        .cup { width: 52px; height: 46px }
        #total { width: 34% }
        #tabs { display: none }
        #filter { display: block }
        footer { flex-wrap: wrap; justify-content: flex-end; gap: 8px }
        #hint { flex-basis: 100% }
        button { padding: 7px 10px }
        .row { gap: 12px }
      }
      @media (max-width: 540px), (max-height: 525px) {
        header, nav, .tools, .row, footer { padding-inline: 12px }
        header, nav, footer { padding-block: 9px; gap: 8px }
        .tools { padding-block: 0 8px }
        h2 { font-size: 17px; margin-bottom: 2px }
        .cup { width: 39px; height: 36px }
        .stat { gap: 4px }
        #total { width: 30% }
        #percent, #score { font-size: 13px }
        #game, #hint, .status, .row small { font-size: 12px }
        .row { padding-block: 10px; gap: 10px; min-height: 60px }
        .row strong { font-size: 14px }
        .actions { gap: 6px }
        button, #save { min-width: 0; min-height: 32px; padding: 6px 9px; font-size: 13px }
        #search { height: 32px }
      }
      @media (max-width: 540px) {
        #metric { display: none }
        #total { width: auto; min-width: 70px }
        .stat { flex-wrap: wrap; justify-content: flex-end }
        #score { font-size: 12px }
        .row { display: grid; grid-template-columns: 17px minmax(0,1fr); gap: 4px 10px; align-items: start }
        .row input { grid-row: 1/3; margin-top: 2px }
        .status { display: flex; gap: 8px; align-items: center; max-width: none; flex-wrap: wrap; text-align: left }
        .status small { margin: 0; font-size: 11px }
        .state { justify-content: flex-start }
        .state::before { width: 5px; height: 5px }
      }
      @media (max-width: 440px) {
        #percent { display: none }
        .field { padding-inline: 7px; gap: 5px }
        .actions { gap: 4px; width: 100% }
        .actions button { padding-inline: 7px }
        #hint { max-height: 3em }
      }
      @media (max-height: 400px) {
        .cup, #game, #hint:empty { display: none }
        header, nav, footer { padding-block: 5px }
        #hint { max-height: 2.9em }
      }
      @media (prefers-reduced-motion: no-preference) {
        progress::-webkit-progress-value { transition: width .18s ease }
        .row { transition: background .12s ease }
      }
    </style>
    <dialog aria-labelledby="title">
      <header>
        <svg class="landscape" viewBox="0 0 416 48" preserveAspectRatio="none" shape-rendering="crispEdges" aria-hidden="true">
          <path fill="#5882a5" opacity=".22" d="M0 24h8v4h7v3h9v4h12v-3h8v-4h5v-4h5v5h5v3h8v5h19v4h27v-4h8v-3h8v-4h5v-3h8v-4h7v5h7v4h4v4h13v-4h6v-5h7v-5h5v-4h6v5h5v5h6v4h8v3h14v-3h9v-5h7v-5h6v5h7v4h8v4h13v5h46v7H0Z"/>
          <path fill="#11263d" opacity=".5" d="M0 32h7v3h8v5h8v3h17v-4h8v-2h12v4h12v3h27v-2h14v-2h16v-2h6v-3h6v3h5v3h18v2h8v-3h9v-4h6v-3h5v-3h4v4h6v3h5v4h10v2h12v-3h8v-2h21v4h14v2h66v4H0Z"/>
          <path fill="#9aceec" opacity=".55" d="M4 13h1v1H4zM17 4h1v1h-1zM50 9h1v1h-1zM46 21h1v1h-1zM119 14h1v1h-1zM159 7h1v1h-1zM181 14h1v1h-1zM211 9h1v1h-1zM238 18h1v1h-1zM262 6h1v1h-1zM389 39h1v1h-1z"/>
        </svg>
        <svg class="cup" viewBox="0 0 36 31" shape-rendering="crispEdges" aria-hidden="true">
          <path fill="#ffdc81" d="M2 8h2v2H2zM6 1h1v2h2v1H7v2H6V4H4V3h2zM30 2h2v2h-2zM31 17h1v2h2v1h-2v2h-1v-2h-2v-1h2zM5 18h2v2H5z"/>
          <path fill="#c87826" d="M9 4h18v2h4v8h-2v2h-5v2h-2v2h-2v4h5v2h2v4H9v-4h2v-2h5v-4h-2v-2h-2v-2H7v-2H5V6h4Z"/>
          <path fill="#233e58" d="M7 8h3v5H8v-1H7zm19 0h3v4h-1v1h-2z"/>
          <path fill="#ffb535" d="M10 5h16v9h-2v2h-2v2h-8v-2h-2v-2h-2zM17 19h2v5h-2zM12 24h12v2H12z"/>
          <path fill="#ffdb62" d="M11 5h12v8h-2v3h-7v-2h-2v-2h-1zM5 6h5v2H7v4H5zm21 0h5v6h-2V8h-3z"/>
          <path fill="#fff1ac" d="M9 3h18v2H9zM12 6h2v6h-2zM12 24h8v1h-8z"/>
          <path fill="#e18a24" d="M17 7h2v2h2v2h-1v3h-1v-1h-2v1h-1v-3h-1V9h2z"/>
          <path fill="#172b43" d="M10 26h16v3H10z"/>
          <path fill="#ffde80" d="M15 26h6v2h-6z"/>
        </svg>
        <div class="grow"><h2 id="title"></h2><div id="game"></div></div>
        <div id="total">
          <div class="stat"><span id="metric"></span><span id="score"></span><span id="percent"></span></div>
          <progress max="1" value="0"></progress>
        </div>
        <button id="close">
          <svg class="icon" viewBox="0 0 20 20" aria-hidden="true"><path d="m5 5 10 10M15 5 5 15"/></svg>
        </button>
      </header>
      <nav>
        <label class="field">
          <svg class="icon" viewBox="0 0 20 20" aria-hidden="true"><circle cx="8.5" cy="8.5" r="5.8"/><path d="m13 13 4.5 4.5"/></svg>
          <input id="search" type="search" autocomplete="off">
        </label>
        <div id="tabs" role="group"></div>
        <select id="filter"></select>
      </nav>
      <div class="tools" id="tools">
        <label class="group" id="select"><input type="checkbox" id="all"><span></span></label>
      </div>
      <div id="list"></div>
      <div id="empty"><div role="status"></div><button id="clear"></button></div>
      <footer>
        <div id="hint" role="status" class="grow"></div>
        <div class="actions">
          <button id="reload"></button><button id="undo"></button>
          <button id="save"></button><button id="back" hidden></button>
        </div>
      </footer>
    </dialog>`;

  const el = id => root.getElementById(id);
  const dialog = root.querySelector("dialog"), bar = root.querySelector("progress");
  const list = el("list"), search = el("search"), filter = el("filter"), all = el("all");
  const hint = el("hint"), save = el("save"), undo = el("undo"), reload = el("reload");
  const tabs = el("tabs"), clear = el("clear"), back = el("back");
  const changed = new Set();
  let rows = [], visible = [], initial = 0;
  let busy = "load", command = null, error = "", discarding = false, offline = false;
  // 某些 Windows 语言标签不被当前 Chromium 识别.
  let locale;
  try { locale = Intl.DateTimeFormat.supportedLocalesOf(t.locale ? [t.locale] : [])[0]; }
  catch { locale = undefined; }
  const date = new Intl.DateTimeFormat(locale, { dateStyle: "short", timeStyle: "medium" });
  const percent = new Intl.NumberFormat(locale, { style: "percent" });
  const number = new Intl.NumberFormat(locale);
  const countText = (pattern, n) => pattern.replace("{n}", number.format(n));
  dialog.lang = locale || navigator.language;
  for (const key of ["title", "reload", "clear", "back"]) el(key).textContent = t[key];
  search.placeholder = t.search;
  search.setAttribute("aria-label", t.search);
  el("close").setAttribute("aria-label", t.close);
  el("select").title = t.selectHint;
  tabs.setAttribute("aria-label", t.filter);
  filter.setAttribute("aria-label", t.filter);
  const modes = ["all", "no", "yes", "changed"].map(key => {
    const button = text(tabs, "button", t[key]);
    const count = text(button, "span", "");
    const option = new Option(t[key], key);
    filter.add(option);
    button.onclick = () => {
      filter.value = key;
      render(true);
    };
    return { key, button, count, option };
  });

  function text(parent, tag, content, cls = "") {
    const element = document.createElement(tag);
    element.className = cls;
    element.textContent = content;
    parent.append(element);
    return element;
  }
  function status(value, tone = "") {
    hint.className = "grow " + tone;
    hint.textContent = value;
  }
  function selected(i) { return rows[i].unlocked !== changed.has(i); }
  function matches(row, i, query) {
    const mode = filter.value;
    return (mode === "all" || (mode === "changed" ? changed.has(i) : row.unlocked === (mode === "yes")))
      && (!query || row.search.includes(query));
  }
  function summary() {
    let add = 0;
    for (const i of changed) if (selected(i)) add++;
    const remove = changed.size - add;
    const count = initial + add - remove;
    const metric = changed.size ? t.next : t.yes;
    el("total").hidden = !rows.length;
    el("metric").textContent = metric;
    el("score").textContent = number.format(count) + " / " + number.format(rows.length);
    el("percent").textContent = percent.format(count / (rows.length || 1));
    bar.setAttribute("aria-label", metric);
    bar.max = rows.length || 1;
    bar.value = count;
    const counts = { all: rows.length, no: rows.length - initial, yes: initial, changed: changed.size };
    for (const item of modes) {
      const n = number.format(counts[item.key]);
      item.button.setAttribute("aria-pressed", String(item.key === filter.value));
      item.button.disabled = !!busy || !rows.length;
      item.button.classList.toggle("pending", item.key === "changed" && changed.size > 0);
      item.count.textContent = n;
      item.option.textContent = t[item.key] + " (" + n + ")";
    }
    let checked = 0, editable = 0;
    for (const i of visible) {
      if (rows[i].restricted) continue;
      editable++;
      if (selected(i)) checked++;
    }
    all.nextElementSibling.textContent = t.select + " (" + number.format(editable) + ")";
    all.checked = checked > 0 && checked === editable;
    all.indeterminate = checked > 0 && checked < editable;
    el("tools").hidden = offline;
    all.disabled = offline || !!busy || !editable;
    save.disabled = undo.disabled = offline || !!busy || !changed.size;
    save.textContent = changed.size ? countText(t.saveCount, changed.size) : t.save;
    reload.disabled = !!busy || !!changed.size;
    reload.hidden = discarding;
    save.hidden = offline || discarding;
    undo.hidden = offline;
    back.hidden = !discarding;
    undo.textContent = discarding ? t.discard : t.undo;
    dialog.classList.toggle("discard", discarding);
    search.disabled = filter.disabled = !!busy || !rows.length;
    el("close").disabled = busy === "save";
    list.inert = !!busy;
    list.setAttribute("aria-busy", String(!!busy));
    if (busy) status(busy === "save" ? t.saving : t.loading);
    else if (offline) status(t.offline, "warn");
    else if (discarding) status(t.unsaved, "warn");
    else if (changed.size) {
      const changes = [];
      if (add) changes.push(t.add + " " + number.format(add));
      if (remove) changes.push(t.remove + " " + number.format(remove));
      status(changes.join("  ·  ") + (remove ? "　" + t.loss : ""), remove ? "warn" : "");
    } else status(error ? t.retry : t.tip);
  }
  function updateRow(label, i) {
    const row = rows[i], yes = selected(i), dirty = changed.has(i);
    label.className = "row" + (dirty ? yes ? " changed" : " changed relock" : "") + (offline || row.restricted ? " locked" : "");
    label.querySelector("input").checked = yes;
    const state = label.querySelector(".status");
    state.className = "status" + (yes ? " yes" : "");
    state.replaceChildren();
    text(state, "span", dirty ? (yes ? t.add : t.remove) : (yes ? t.yes : t.no), "state");
    if (row.restricted) text(state, "small", t.readonly);
    if (!dirty && yes && row.time) text(state, "small", date.format(row.time * 1000));
  }
  function change(i, yes) {
    if (rows[i].unlocked === yes) changed.delete(i);
    else changed.add(i);
    discarding = false;
  }
  function render(reset = false) {
    const query = search.value.trim().toLowerCase();
    const contents = document.createDocumentFragment();
    visible = [];
    rows.forEach((row, i) => {
      if (!matches(row, i, query)) return;
      visible.push(i);
      const label = document.createElement("label");
      const box = document.createElement("input");
      box.type = "checkbox";
      box.disabled = offline || row.restricted;
      box.onchange = () => {
        change(i, box.checked);
        if (filter.value === "changed") {
          const pos = visible.indexOf(i);
          render();
          (list.children[Math.min(pos, visible.length - 1)]?.firstChild || clear).focus();
        } else { updateRow(label, i); summary(); }
      };
      label.append(box);
      const body = text(label, "div", "", "grow");
      text(body, "strong", row.name || row.id).dir = "auto";
      if (row.description) text(body, "small", row.description).dir = "auto";
      text(label, "div", "", "status");
      updateRow(label, i);
      contents.append(label);
    });
    list.replaceChildren(contents);
    if (reset) list.scrollTop = 0;
    list.hidden = !visible.length;
    el("empty").hidden = !list.hidden;
    el("empty").firstElementChild.textContent = error || (busy ? t.loading : rows.length ? t.none : t.empty);
    clear.hidden = !!busy || !rows.length;
    summary();
  }
  function close() {
    dialog.close();
    host.remove();
    delete window.__sttAchievements;
  }
  function cancel() {
    if (busy === "save") return;
    if (!changed.size) return close();
    discarding = !discarding;
    summary();
    (discarding ? back : save).focus();
  }
  el("close").onclick = back.onclick = cancel;
  dialog.oncancel = event => { event.preventDefault(); cancel(); };
  dialog.onkeydown = event => {
    event.stopPropagation();
    if (event.key === "Escape" && !event.isComposing) {
      event.preventDefault();
      if (!event.repeat) cancel();
    }
    if (event.ctrlKey && event.key.toLowerCase() === "f" && !search.disabled) {
      event.preventDefault();
      search.select();
    }
  };
  search.oninput = filter.onchange = () => render(true);
  clear.onclick = () => {
    search.value = "";
    filter.value = "all";
    render(true);
    search.focus();
  };
  all.onchange = () => {
    for (const i of visible) if (!rows[i].restricted) change(i, all.checked);
    render();
  };
  undo.onclick = () => {
    if (discarding) return close();
    changed.clear();
    if (filter.value === "changed") filter.value = "all";
    render();
  };
  reload.onclick = () => {
    busy = "load";
    command = "reload";
    error = "";
    render();
  };
  save.onclick = event => {
    if (!event.isTrusted || offline || busy || !changed.size) return;
    busy = "save";
    command = { changed: Array.from(changed) };
    summary();
  };
  el("game").textContent = "AppID " + appId;
  document.body.append(host);
  render();
  dialog.showModal();
  window.__sttAchievements = {
    close,
    poll(reply) {
      if (!host.isConnected || !dialog.open) { close(); return null; }
      if (reply) {
        command = null;
        busy = "";
        if (reply.cancelled) {
          summary();
          status(t.cancelled, "warn");
        } else {
          error = reply.error || "";
          offline = reply.online === false;
          rows = reply.rows || [];
          for (const row of rows) row.search = [row.name, row.description, row.id].join(" ").toLowerCase();
          initial = rows.filter(row => row.unlocked).length;
          changed.clear();
          el("game").textContent = (reply.name ? reply.name + "  ·  " : "") + "AppID " + appId;
          el("game").title = el("game").textContent;
          if (filter.value === "changed") filter.value = "all";
          render(true);
          if (reply.saved) status(countText(t.saved, reply.saved), "ok");
          if (rows.length) search.focus();
        }
      }
      // 宿主等待助手时忽略重复命令. 保留到回执到达, 避免一次轮询丢包后界面卡住.
      return command || "idle";
    }
  };
  return true;
}
