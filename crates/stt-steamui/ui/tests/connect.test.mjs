import assert from "node:assert/strict";
import test from "node:test";
import { emitIntent, saveRoomSetting } from "../src/bridge.ts";
import { chatError, portError, roomNameError, validRoomId } from "../src/pages/connect-form.ts";
import { linkLabels } from "../src/pages/connect-link.ts";

test("成员区分 Steam 往返、本机排队与双向接收质量", () => {
  assert.deepEqual(linkLabels({
    relayed: true, ping_ms: 21, queue_ms: 1301, quality_local: 998, quality_remote: 910, limit_exceeded: 169,
  }), { route: "中继", ping: "21 ms", queue: "1301 ms", local: "99.8%", remote: "91%", refused: "169 次" });
});

test("旧助手和失效会话不伪造零延迟、直连或满质量", () => {
  assert.deepEqual(linkLabels(), {
    route: "线路未知", ping: "未知", queue: "未知", local: "未知", remote: "未知", refused: "未知",
  });
  assert.deepEqual(linkLabels({
    relayed: false, ping_ms: 0, queue_ms: 0, quality_local: 0, quality_remote: null, limit_exceeded: 0,
  }), { route: "直连", ping: "0 ms", queue: "0 ms", local: "0%", remote: "未知", refused: "0 次" });
});

test("房间号按无符号 64 位整数校验", () => {
  assert.ok(validRoomId("18446744073709551615"));
  for (const id of ["", "000", "-1", "1e3", "18446744073709551616", "000000000000000000001"]) {
    assert.equal(validRoomId(id), false, id);
  }
});

test("端口必须有效且不能转发到自身", () => {
  assert.equal(portError("1", "65535"), "");
  for (const port of ["", "0", "65536", "1.5", "1e3", "08888"]) {
    assert.ok(portError(port, "8888"), port);
  }
});

test("房间名和聊天使用宿主提供的 UTF-8 字节上限", () => {
  assert.equal(roomNameError("房".repeat(21) + "a"), "");
  assert.ok(roomNameError("房".repeat(21) + "ab"));
  assert.ok(roomNameError("甲\n乙"));
  assert.ok(roomNameError("房间", 5));
  assert.equal(chatError("🌙".repeat(128)), "");
  assert.ok(chatError("🌙".repeat(128) + "a"));
  assert.ok(chatError("a\0b"));
  assert.ok(chatError("你好", 5));
});

test("合并连续草稿, 保留建房时的值, 撤销未发送的修改", t => {
  const queue = [];
  globalThis.window = { __SteamToolsIntents: queue };
  t.after(() => { delete globalThis.window; });
  const name = { kind: "set_connect_room_name", value: "一号房" };
  const port = { kind: "set_connect_bind_port", port: 9000 };
  let pending = saveRoomSetting(name, "原名");
  saveRoomSetting(port, "8888");
  pending = saveRoomSetting(name, "原名", pending);
  emitIntent({ kind: "connect_create" });
  pending = saveRoomSetting({ ...name, value: "二号房" }, "原名", pending);
  saveRoomSetting(name, "原名", pending);
  assert.deepEqual(queue, [name, port, { kind: "connect_create" }]);
});

test("上次保存还未回写时改回原值, 失焦和建房只提交一次撤销", t => {
  const queue = [];
  globalThis.window = { __SteamToolsIntents: queue };
  t.after(() => { delete globalThis.window; });
  const name = { kind: "set_connect_room_name", value: "原名" };
  let pending = saveRoomSetting({ ...name, value: "初稿" }, name.value);
  queue.splice(0);
  pending = saveRoomSetting(name, name.value, pending);
  saveRoomSetting(name, name.value, pending);
  emitIntent({ kind: "connect_create" });
  assert.deepEqual(queue, [name, { kind: "connect_create" }]);
});

test("宿主还没取走草稿时改回原端口, 不发送保存命令", t => {
  const queue = [];
  globalThis.window = { __SteamToolsIntents: queue };
  t.after(() => { delete globalThis.window; });
  const port = { kind: "set_connect_local_port", port: 9000 };
  const pending = saveRoomSetting(port, "8888");
  assert.equal(saveRoomSetting({ ...port, port: 8888 }, "8888", pending), undefined);
  assert.deepEqual(queue, []);
});
