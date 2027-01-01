const MAX_FILES = 16;
const MAX_LUA_BYTES = 2 * 1024 * 1024;
const limitMessage = `一次最多导入 ${MAX_FILES} 个 Lua 文件`;
const utf8 = new TextEncoder();

// CEF 可能没有 Blob.arrayBuffer.
export function readBytes(blob: Blob): Promise<ArrayBuffer> {
  if (blob.arrayBuffer) return blob.arrayBuffer();
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as ArrayBuffer);
    reader.onabort = reader.onerror = () => reject(reader.error);
    reader.readAsArrayBuffer(blob);
  });
}

// drop 返回后 DataTransfer 会失效, 先同步取出全部文件和目录入口.
export async function filesFromDrop(dt: DataTransfer | null): Promise<File[]> {
  if (!dt) return [];
  const files = Array.from(dt.files ?? []);
  const items = Array.from(dt.items ?? []).filter(item => item.kind !== "string");
  if (!items.length) return files;
  const entries = items.map((item, i) => item.webkitGetAsEntry?.() ?? item.getAsFile?.() ?? files[i]);
  if (files.length > entries.length) throw new Error("拖入的文件不完整, 请重新选择");
  const out: File[] = [];
  async function visit(entry: FileSystemEntry | File) {
    if (!entry) throw new Error("无法读取拖入的文件");
    if (!("isDirectory" in entry)) {
      out.push(entry);
    } else if (entry.isDirectory) {
      const reader = (entry as FileSystemDirectoryEntry).createReader();
      for (;;) {
        const batch = await new Promise<FileSystemEntry[]>((resolve, reject) => reader.readEntries(resolve, reject));
        if (!batch.length) break;
        for (const child of batch) await visit(child);
      }
    } else {
      out.push(await new Promise<File>((resolve, reject) => (entry as FileSystemFileEntry).file(resolve, reject)));
    }
    if (out.length > MAX_FILES) throw new Error(limitMessage);
  }
  for (const entry of entries) await visit(entry);
  return out;
}

// 整批检查通过才交给宿主, 避免只导入成功读取的子集.
export async function readSelection(files: File[]) {
  if (!files.length) throw new Error("请选择 .lua 或 .zip 文件");
  if (files.some(file => /\.zip$/i.test(file.name))) {
    if (files.length > 1) throw new Error("清单包需单独导入, 不能混选");
    const zip = files[0];
    if (!zip.size || zip.size > 256 * 1024 * 1024) throw new Error("清单包为空或超过 256 MiB");
    checkName(zip);
    return { zip };
  }
  if (files.length > MAX_FILES) throw new Error(limitMessage);
  const lua = [];
  for (const file of files) {
    checkName(file);
    const { name } = file;
    if (!/\.lua$/i.test(name)) throw new Error(`不支持的文件 ${name}`);
    if (file.size > MAX_LUA_BYTES) throw new Error(`${name} 超过 2 MiB`);
    let body: string;
    try {
      body = file.text ? await file.text() : new TextDecoder().decode(await readBytes(file));
    } catch {
      throw new Error(`读取失败 ${name}`);
    }
    if (!body.trim() || body.includes("\0") || utf8.encode(body).length > MAX_LUA_BYTES) {
      throw new Error(`${name} 为空或内容无效`);
    }
    lua.push({ name, body });
  }
  return { lua };
}

function checkName(file: File) {
  if (/[\0\r\n]/.test(file.name) || utf8.encode(file.name).length > 180) {
    throw new Error("文件名无效或超过 180 字节");
  }
}
