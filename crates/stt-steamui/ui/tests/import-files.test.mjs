import assert from "node:assert/strict";
import { test } from "node:test";
import { filesFromDrop, readSelection } from "../src/pages/import-files.ts";

const file = (name, contents = "ok") => new File([contents], name);

test("恰好 16 个 Lua 可一次提交, 超限、混选和读取失败均拒绝整批", async () => {
  const batch = Array.from({ length: 16 }, (_, i) => file(i + ".lua"));
  const { lua } = await readSelection(batch);
  assert.deepEqual(lua.map(f => f.name), batch.map(f => f.name));
  await assert.rejects(readSelection([...batch, file("17.lua")]), /16/);
  const zip = file("sample.ZIP");
  assert.equal((await readSelection([zip])).zip, zip);
  for (const extra of [zip, file("sample.lua")]) {
    await assert.rejects(readSelection([extra, zip]), /单独/);
  }
  for (const [bad, pattern] of [
    [file("empty.lua", "   "), /empty.lua/],
    [file("nul.lua", "a\0b"), /nul.lua/],
    [file("other.txt"), /other.txt/],
    [file("字".repeat(59) + ".lua"), /180/],
    [file("big.lua", new Uint8Array(2 * 1024 * 1024 + 1)), /2 MiB/],
    [{ name: "lost.lua", size: 3, text() { throw Error(); } }, /lost.lua/],
  ]) {
    await assert.rejects(readSelection([batch[0], bad]), pattern);
  }
});

test("拖入目录时忽略目录占位项, 逐批读完且保留同名同大小文件", async () => {
  const first = file("same.lua", "one");
  const second = file("same.lua", "two");
  const entry = value => ({ isDirectory: false, file: resolve => resolve(value) });
  const batches = [[entry(first)], [entry(second)], []];
  const dir = {
    isDirectory: true,
    createReader: () => ({ readEntries: resolve => resolve(batches.shift()) }),
  };
  const dt = { files: [file("folder")], items: [{ kind: "file", webkitGetAsEntry: () => dir }] };
  assert.deepEqual((await readSelection(await filesFromDrop(dt))).lua.map(f => f.body), ["one", "two"]);
  dir.createReader = () => ({ readEntries: (_, reject) => reject(Error("无法读取目录")) });
  await assert.rejects(filesFromDrop(dt), /无法读取目录/);
  assert.deepEqual(await filesFromDrop({ files: [first] }), [first]);
  assert.deepEqual(await filesFromDrop({ items: [{ kind: "file", getAsFile: () => second }] }), [second]);
});
