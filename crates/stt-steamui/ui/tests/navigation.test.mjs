import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const script = await readFile(new URL("../src/navigation.js", import.meta.url), "utf8");

function fixture() {
  const reads = { scans: 0, layout: 0 };
  function item(textContent) {
    const attrs = new Map();
    return {
      textContent, style: {}, cloneNode: () => item(""),
      getAttribute: key => attrs.get(key),
      setAttribute: (key, value) => attrs.set(key, value),
      addEventListener(type, handler) { this[type] = handler; },
      remove() { row.children.splice(row.children.indexOf(this), 1); this.parentNode = null; },
      getBoundingClientRect() { return { width: 96, height: 32, top: 42 }; }
    };
  }
  const row = {
    isConnected: true,
    children: ["A", "B", "C"].map(item),
    getBoundingClientRect() { reads.layout++; return { width: 640, height: 32, top: 42 }; },
    appendChild(node) { node.parentNode = this; this.children.push(node); }
  };
  const document = {
    body: { children: [row] },
    visibilityState: "visible",
    getElementById() { return this.panel; },
    getElementsByTagName: () => ({ length: 100 }),
    querySelectorAll(selector) {
      reads.scans++;
      return selector === "[data-stt-nav]" ? row.children.slice(3) : [row];
    }
  };
  const window = { innerWidth: 1200, innerHeight: 800, __SteamToolsMountEntry: true };
  return { window, document, row, reads, start: () => runInNewContext(script, { window, document }) };
}

test("稳定导航复用节点, 缺少入口时当轮恢复, 不重复添加", () => {
  const { start, window, row, reads } = fixture();
  assert.equal(start().s, "nav");
  const before = { ...reads };
  for (let i = 0; i < 100; i++) assert.equal(window.__SteamToolsReadNav().s, "already");
  assert.equal(reads.layout, before.layout);
  assert.ok(reads.scans - before.scans <= 5);
  row.children[4].remove();
  assert.equal(window.__SteamToolsReadNav().s, "nav");
  assert.equal(row.children.length, 5);
});

test("隐藏视图不测量导航, 恢复可见后正常挂载", () => {
  const { start, window, document, reads } = fixture();
  document.visibilityState = "hidden";
  assert.equal(start().vis, false);
  assert.equal(reads.layout, 0);
  document.visibilityState = "visible";
  assert.equal(window.__SteamToolsReadNav().s, "nav");
});

test("本地打开和切页立即生效, 不在下轮重复切页", () => {
  const { start, window, document, row } = fixture();
  start();
  window.__SteamToolsLocalAllowed = true;
  const pages = [];
  window.__SteamToolsOpenLocal = page => {
    pages.push(page);
    document.panel = { classList: { contains: () => false } };
    window.__SteamToolsPanel = { go: page => pages.push(page) };
  };
  window.__SteamToolsClosed = true;
  row.children[3].click();
  assert.deepEqual(pages, [""]);
  const tick = window.__SteamToolsReadNav();
  assert.ok(tick.fresh && tick.has && tick.want && !tick.closed);
  row.children[4].click();
  assert.deepEqual(pages, ["", "connect"]);
  const next = window.__SteamToolsReadNav();
  assert.ok(!next.want && !next.fresh);
});

test("其他窗口持有面板或预备失败时, 请求只交给宿主一次", () => {
  for (const local of [false, true]) {
    const { start, window, row } = fixture();
    start();
    let calls = 0;
    window.__SteamToolsLocalAllowed = local;
    window.__SteamToolsOpenLocal = () => { calls++; throw new Error("unavailable"); };
    row.children[4].click();
    const tick = window.__SteamToolsReadNav();
    assert.equal(calls, Number(local));
    assert.ok(tick.want && !tick.has && !tick.fresh);
    assert.equal(tick.want_page, "connect");
    assert.equal(window.__SteamToolsReadNav().want, false);
  }
});
