import type { ConnectLinkView } from "../bridge";

const time = (ms?: number | null) => ms == null ? "未知" : `${ms} ms`;
const quality = (value?: number | null) => value == null ? "未知" : `${value / 10}%`;

export function linkLabels(link?: ConnectLinkView) {
  return {
    route: link?.relayed == null ? "线路未知" : link.relayed ? "中继" : "直连",
    ping: time(link?.ping_ms),
    queue: time(link?.queue_ms),
    local: quality(link?.quality_local),
    remote: quality(link?.quality_remote),
    refused: link?.limit_exceeded == null ? "未知" : `${link.limit_exceeded} 次`,
  };
}
