import type { ConfigSnapshot } from "../bridge";

function channelLabel(channel: string): string {
  if (channel === "pipe") return "高速通道";
  if (channel.startsWith("127.")) return "兼容通道";
  return channel || "等待客户端连接";
}

// 宿主只提供更新文案, 未知结果沿用原文和默认颜色.
function updateTone(message: string) {
  if (message === "已是最新版本") return "ok";
  if (message.startsWith("更新检查失败")) return "error";
  if (message.includes("重启 Steam 生效")) return "restart";
  return undefined;
}

export function statusInfo(snapshot: Pick<ConfigSnapshot, "channel" | "managed" | "update_status">) {
  const message = snapshot.update_status || "检查中";
  return {
    // 只统计已添加页列出的游戏, 规则总数还可能包含 DLC.
    games: snapshot.managed.length,
    channel: channelLabel(snapshot.channel),
    message,
    tone: updateTone(message)
  };
}
