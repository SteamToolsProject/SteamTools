import assert from "node:assert/strict";
import test from "node:test";
import { emitIntent, saveRoomSetting } from "../src/bridge.ts";
import { chatError, portError, roomNameError, validRoomId } from "../src/pages/connect-form.ts";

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
