import assert from "node:assert/strict";
import { test } from "node:test";
import { statusInfo } from "../src/pages/status.ts";

const snapshot = { managed: [1, 2], owned_count: 7, channel: "pipe", update_status: "" };

test("状态页游戏数与已添加列表一致, 不受规则总数影响", () => {
  assert.equal(statusInfo(snapshot).games, 2);
  assert.equal(statusInfo({ ...snapshot, managed: [] }).games, 0);
  assert.equal(statusInfo({ ...snapshot, owned_count: 0 }).games, 2);
});

test("连接状态区分等待、高速和兼容通道", () => {
  assert.equal(statusInfo(snapshot).channel, "高速通道");
  assert.equal(statusInfo({ ...snapshot, channel: "127.0.0.1" }).channel, "兼容通道");
  assert.equal(statusInfo({ ...snapshot, channel: "" }).channel, "等待客户端连接");
});

test("更新结果保留宿主原文, 关闭和未知状态不显示成功", () => {
  assert.equal(statusInfo(snapshot).message, "检查中");
  for (const [update_status, tone] of [
    ["已是最新版本", "ok"],
    ["更新检查失败 (连接超时)", "error"],
    ["v1.2.3 已就绪, 重启 Steam 生效 (部分组件未更新)", "restart"],
    ["注入器 v1.2.3 已更新, 重启 Steam 生效", "restart"],
    ["已关闭", undefined],
    ["等待下载", undefined]
  ]) {
    const actual = statusInfo({ ...snapshot, update_status });
    assert.equal(actual.message, update_status);
    assert.equal(actual.tone, tone);
  }
});
