const utf8 = new TextEncoder();
const validPort = (v: string) => /^\d+$/.test(v) && Number(v) > 0 && Number(v) <= 65535;

export function portError(bind: string, local: string): string {
  if (!validPort(bind) || !validPort(local)) return "请输入 1 到 65535 之间的整数。";
  if (Number(bind) === Number(local)) return "房间端口和房主游戏端口不能相同。";
  return "";
}

// 按相同位数的十进制字符串比较, 避免 Number 丢失房间号末位.
export function validRoomId(value: string): boolean {
  return /^\d{1,20}$/.test(value) && /[1-9]/.test(value)
    && (value.length < 20 || value <= "18446744073709551615");
}

function tooLong(value: string, limit: number): boolean {
  // 一个 UTF-16 码元最多占 3 个 UTF-8 字节, 短文本无需分配缓冲.
  return value.length > limit || (value.length * 3 > limit && utf8.encode(value).length > limit);
}

export function roomNameError(value: string, limit = 64): string {
  if (!value) return "请输入房间名。";
  if (/[\0\r\n]/.test(value)) return "房间名不能包含空字符或换行。";
  return tooLong(value, limit) ? `房间名最多 ${limit} 个 UTF-8 字节。` : "";
}

export function chatError(value: string, limit = 512): string {
  if (value.includes("\0")) return "消息不能含空字符。";
  return tooLong(value, limit) ? `消息最多 ${limit} 个 UTF-8 字节，请缩短后重试。` : "";
}
