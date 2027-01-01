import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const script = await readFile(new URL("../src/navigation.js", import.meta.url), "utf8");

function fixture() {
  const reads = { scans: 0, layout: 0 };
  function item(textContent, top, height) {
    const attrs = new Map();
    return {
      textContent, style: {}, cloneNode: () => item("", top, height),
      getAttribute: key => attrs.get(key),
      setAttribute: (key, value) => attrs.set(key, value),
      addEventListener(type, handler) { this[type] = handler; },
      remove() {
        const siblings = this.parentNode.children;
        siblings.splice(siblings.indexOf(this), 1);
        this.parentNode = null;
      },
      getBoundingClientRect() { return { width: 96, height, top }; }
    };
  }
  function tabs(top, height) {
    return {
      isConnected: true,
      children: ["A", "B", "C"].map(text => item(text, top, height)),
      getBoundingClientRect() { reads.layout++; return { width: 640, height, top }; },
      appendChild(node) { node.parentNode = this; this.children.push(node); }
    };
  }
  const row = tabs(42, 32);
  const document = {
    body: { children: [row] },
    visibilityState: "visible",
    getElementById(id) { return id === "stt-panel" ? this.panel : null; },
    getElementsByTagName: () => ({ length: 100 }),
    querySelectorAll(selector) {
      reads.scans++;
      if (selector === "[data-stt-nav]") {
        return this.body.children.flatMap(r => r.children.filter(n => n.getAttribute("data-stt-nav")));
      }
      return this.body.children;
    }
  };
  const window = { innerWidth: 1200, innerHeight: 800, __SteamToolsMountEntry: true };
  return { window, document, row, tabs, reads, start: () => runInNewContext(script, { window, document }) };
}

test("空文档仍上报尺寸和菜单状态, 意图只交付一次", () => {
  const { start, window, document } = fixture();
  document.body.children = [];
  window.__SteamToolsMenuHandler = () => {};
  window.__SteamToolsIntents = [{ kind: "connect_refresh" }];
  const tick = start();
  assert.equal(tick.s, "empty");
  assert.deepEqual([tick.vis, tick.w, tick.h, tick.menu], [true, 1200, 800, true]);
  assert.deepEqual(tick.q, [{ kind: "connect_refresh" }]);
  assert.equal(window.__SteamToolsReadNav().q.length, 0);
});

test("小窗口和稀疏文档不挂入口, 导航行就绪后再挂载", () => {
  const { start, window, document, row, reads } = fixture();
  window.innerWidth = 399;
  assert.equal(start().s, "small");
  window.innerWidth = 1200;
  document.getElementsByTagName = () => ({ length: 29 });
  assert.equal(window.__SteamToolsReadNav().s, "sparse");
  assert.equal(reads.layout, 0);
  document.getElementsByTagName = () => ({ length: 100 });
  const last = row.children.pop();
  assert.equal(window.__SteamToolsReadNav().s, "norow");
  assert.equal(row.children.length, 2);
  row.children.push(last);
  assert.equal(window.__SteamToolsReadNav().s, "nav");
  assert.equal(row.children.length, 5);
});

test("多个候选行中只在导航标签后追加两个入口", () => {
  const { start, document, row, tabs } = fixture();
  const menu = tabs(8, 32);
  const shortcuts = tabs(72, 18);
  const settings = tabs(160, 40);
  document.body.children = [menu, row, shortcuts, settings];
  assert.equal(start().s, "nav");
  assert.deepEqual(document.body.children.map(r => r.children.length), [3, 5, 3, 3]);
  const entries = row.children.slice(3);
  assert.deepEqual(entries.map(n => n.getAttribute("data-stt-nav")), ["1", "connect"]);
  assert.ok(entries.every(n => n.style.marginLeft !== "auto"));
});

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
