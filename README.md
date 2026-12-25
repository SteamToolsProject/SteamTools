![SteamTools](https://socialify.git.ci/SteamToolsProject/SteamTools/image?description=1&descriptionEditable=An%20in-process%20toolbox%20for%20the%20Steam%20client%20on%20Windows%2C%20written%20in%20Rust.&font=Inter&forks=1&issues=1&logo=https%3A%2F%2Fraw.githubusercontent.com%2FSteamToolsProject%2FSteamTools%2Fmaster%2Fassets%2Fbanner-logo.png&language=1&name=1&owner=1&pattern=Diagonal%20Stripes&stargazers=1&theme=Dark)

<div align="center">

[![License](https://img.shields.io/badge/License-GPLv3-blue?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-stable-DEA584?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![Windows](https://img.shields.io/badge/Windows-10%2B-0078d6?style=flat-square&logo=windows&logoColor=white)](https://www.microsoft.com/windows)

**[快速开始](#使用)** · **[配置](#配置可选)** · **[构建](#构建)** · **[SECURITY](SECURITY.md)**

</div>

> [!Warning]
> 本工具仅用于**工程 / 研究练习**，请遵守当地法律与 Steam 服务条款，**测试请使用小号**。

---

## 关于

**SteamTools** 是 Windows 下 Steam 进程内的 Rust 工具箱：商店一键入库、库右键增强、内嵌配置面板、下载清单与商店加速。

主路径：商店详情页点「入库」→ 上游 Catalog 链拉元数据 → 原子落盘 `config/lua/stt_{id}.lua` → 库内可刷新 / 移除。

本项目在设计与实现中借鉴了多个开源项目，并遵循它们的许可证进行实现，详见[借鉴与许可证](#借鉴与许可证)。

## 功能

### 入库 / 清单 `catalog_add`（默认开）

- 商店详情页「入库」按钮：AppId → 上游 Catalog 链（CustomHttp / Lua / 社区多源聚合）→ 集中校验 → 元数据**原子落盘** `config/lua/stt_{id}.lua`
- 失败可重试 / 降级：按钮文案、配置页 note、host.log 三处反馈口径一致，并区分已添加入库 / 缺下载数据 / 未同步 / 失败
- 库内管理：受管 App 可一键刷新清单 / 移除入库

### 配置页 `config_ui`（默认开）

- Steam 内嵌配置面板（Preact + TSX，单 IIFE 38 KB，无运行时外部资源）
- 工具开关 / Catalog 源 / Manifest 源 / 日志级别 / Lua 目录，改动写 `steamtools.toml` 即热生效
- 支持 Esc / 遮罩点击 / 关闭按钮三条关闭路径，焦点不穿透到 Steam 背景

### 库 UX `library_ux`（默认开）

- 受管 App 右键追加「刷新清单 / 移除入库」，**Steam 原菜单完整保留**，操作只追加在底部
- 非受管 App 一律不拦，Steam 行为不变

### 下载清单 `download_kit`（默认开）

- 为 Steam 下载提供所需数据：manifest 固定（GID/size）、depot key、access token、manifest request code——**不加速下载，也不代你下载**
- 全部**精确 SHA + 入口签名匹配**才挂载，缺符号 / 缺 pattern 时对应能力单独降级，其余不受影响
- 每项有独立运行时开关与工具中心状态（Ready / DataMissing / PatternMissing / EnvDisabled）

### 商店加速 `store_accel`（默认关）

- 本地 DNS/CDN 候选优选：UDP 公共 DNS、A/AAAA 独立缓存、TCP + SNI/证书/HEAD 探测、候选失败冷却与健康缓存
- 可选用户本机 Clash loopback 回退（本地候选失败最多回退一次）；`http_connect` 保留为自有中继可选出口
- PAC 保存与回滚；**不装根证书、不 HTTPS MITM、不写 Hosts、不加载 WinDivert**；`egress = "disabled"` 时完全不动系统代理

## 使用

### 一键安装（推荐）

从 [Releases](https://github.com/SteamToolsProject/SteamTools/releases) 下载 `SteamTools-Setup-<版本>.exe` 并运行。安装器自动检测 Steam 根目录（读注册表）、复制 DLL，并注册卸载器（卸载时删除文件与 `steamtools/` 数据目录）。

### 源码构建（手动）

1. 构建（前置：Windows 10+、Rust stable MSVC 工具链）：

   ```powershell
   cargo test --workspace --all-features --no-fail-fast -- --test-threads=1
   cargo build -p stt-host -p stt-store-accel -p stt-loader-dwmapi -p stt-loader-xinput --release
   ```

2. 把 3 个产物复制到 **Steam 根目录**（如 `C:\Program Files (x86)\Steam\`）：

   | 产物 | 说明 |
   |------|------|
   | `stbase.dll` | 宿主：配置 / 状态 / 全部能力（含内嵌商店加速线程，无需独立 helper） |
   | `dwmapi.dll` | 加载器（纯 Rust 转发 + 加载宿主） |
   | `xinput1_4.dll` | 加载器备选通道（同上） |

3. 重启 Steam，检查 `steamtools/host.log` 出现 `status=init complete`；商店详情页出现「入库」按钮，导航栏出现 SteamTools 入口。

> [!NOTE]
> 本地 WinHTTP 测试已知偶发 flaky，复跑即过，不影响构建结果。

## 自动更新

每次 Steam 启动时，宿主会在后台检查 GitHub 是否有新版本（`/releases/latest` 302 跳转取最新 tag，无需 API key），并按同一 Release 的 `checksums.sha256` 校验 `stbase.dll` 与两个 loader（`dwmapi.dll` / `xinput1_4.dll`）。资产下载会安全跟随 GitHub 的重定向（仅 HTTPS + `github.com` / `*.githubusercontent.com`），校验通过后原子替换并保留 `.old` 备份——重启 Steam 生效。配置页「运行状态」页会显示当前状态（「已是最新版本」/「新版本已就绪，重启 Steam 生效」/「注入器已更新，重启 Steam 生效」）。

- 在 `steamtools.toml` 里写 `[update] enabled = false` 可关闭（默认开）
- 自动更新只更新 Steam 根目录里**已存在**的 loader，不会主动创建；同版本也会按 hash 修复 loader 漂移；开发构建（宿主 hash 与官方 release 不同）不会被覆盖
- 下载后会预检 PE 架构与 loader 导出（拒绝 forwarder 导出），替换失败自动回滚；更新状态记录在 `steamtools/update/state.txt`
- 更新中断可自愈：旧文件保留为 `*.old`，下次启动自动恢复/清理；loader 加载宿主失败时会尝试 `.old` 回滚并重试；所有错误都不阻塞 Steam，并记录到 `steamtools/loader.log` / `host.log`
- 首次安装或 loader 已损坏导致 Steam 无法启动时，仍由安装器负责修复

## 配置（可选）

`steamtools.toml` 放在 Steam 根目录（与 `steam.exe` 同级）。不创建则使用内置默认（四工具默认开）。文件被监视，改动热生效：

```toml
[tools.enabled]
catalog_add = true        # 入库 / 清单
library_ux = true         # 库 UX
config_ui = true          # 配置页
download_kit = true       # 下载清单（默认开）
store_accel = false       # 商店加速（默认关）

[catalog]
mode = "community"        # 默认: community; disabled / custom_http / lua / community / mock
url_template = ""         # custom_http 时: https://example.com/catalog/{app_id}

[manifest]
url = "manifestdex"       # manifest request code 源: 20770407 / manifestdex / opensteamtool / steamrun / wudrm
failover = true           # 首选源失败时按顺位换源, 失败源冷却 60 秒

[store_accel]
egress = "disabled"       # disabled / direct_dns / local_cdn / http_connect
clash_fallback = "127.0.0.1:7890"   # 可选：仅允许 loopback，本地候选失败后最多回退一次

[presence]
display = "spacewar"      # spacewar: 好友侧播报真实游戏名; none: 保留 Steam 原生上报

[family_share]
enabled = false           # 出站 GamesPlayed 摘掉列出的 AppID, 并清理共享占用/停玩通知
appids = []               # 普通 AppID 列表, 例如 [1234567]

[stats]
enable_api = true         # 允许从外部 stats API 解析成就 SteamID; false = 只用 setStat / 预设回退

[cloud]
enabled = false           # 接管配置 app 的 Cloud.* 请求
mode = "external"         # external: 加载 cloud_redirect.dll; native: 内置本地仓库 + 回环 HTTP
library = "cloud_redirect.dll"   # external 模式: 绝对路径或相对 Steam 根目录
root = ""                 # native 模式仓库根目录; 留空用 Steam 根下 steamtools/cloud

[inject]
enabled = false           # 对已识别的游戏进程注入 DLL (每进程一次)
library_x64 = ""          # 绝对路径或相对 Steam 根目录
library_x86 = ""

[update]
enabled = true            # 启动时自动检查更新（默认开）
```

Lua DSL 补充: `setStat(appid, "steamid")` 同时进入成就 SteamID 解析; `setlegacycdkey(appid, "KEY")` 覆盖该 app 的 legacy CD key 合成结果.

内置云存档 (`[cloud] mode = "native"`) 本地应答 `Cloud.*` 请求 (changelist、上传批次、下载、删除、配额), 存档存在 `<root>/<account>/<app>/` (文本 manifest + 内容寻址 blob), 文件通过 `127.0.0.1` 回环 HTTP 传输. 暂未实现多设备冲突界面、待同步操作日志和本地存档预恢复, 文件同步由 Steam 按 app 自身 UFS 规则驱动.

## Steam 版本兼容

- 不内置硬编码偏移：每次启动按 `steamclient64.dll` / `steamui.dll` 的 **SHA-256** 匹配外置 pattern
- 优先从 `SteamTools-Patterns` 拉取（按本机 DLL SHA 原子缓存到 `steamtools/pattern/{component}/{sha}.toml`）；远端不可用或不匹配时回退内置兼容 pattern 与 `opensteamtool/pattern` 路径
- pattern 缺失只禁用对应能力（UI 贡献 / hook），其余工具照常运行；host.log 与工具中心会写明降级原因
- pattern 符号在挂载 detour 前先做入口签名校验；签名不匹配（如新版 Steam 下的旧 pattern）会被拒绝并记录日志，不会改错地址

## 构建

产物（MSVC release）：

| 产物 | 输出路径 |
|------|----------|
| `stbase.dll` | `target\release\stbase.dll`（`stt-host` cdylib 输出名） |
| `dwmapi.dll` | `target\release\dwmapi.dll`（`stt-loader-dwmapi`） |
| `xinput1_4.dll` | `target\release\xinput1_4.dll`（`stt-loader-xinput`） |

配置面板 bundle 单独构建（已提交产物，普通 `cargo build` 不调用 Node）：

```powershell
cd crates\stt-steamui\ui
npm ci && npm run check
```

## 架构

```text
dwmapi.dll / xinput1_4.dll        # 纯 Rust 加载器 → LoadLibrary(stbase.dll)
        └→ stbase.dll (stt-host)
             ├─ stt-config         TOML + Lua 配置、热重载、原子落盘
             ├─ stt-core           入库状态 / AppRules 唯一状态源
             ├─ stt-catalog        CatalogProvider 链（多源聚合、集中校验）
             ├─ stt-steamui        CDP 注入：入库按钮 / 配置面板 / 库右键菜单
             ├─ stt-steamclient    拥有权 / 清单 / key / token / request code
             └─ stt-store-accel    商店加速（DLL 内线程，PAC + CONNECT）
```

配套：`stt-metadata`（pattern 解析）· `stt-hook`（可卸载 detour）· `stt-platform`（受限 WinHTTP / 文件系统）。

## 边界与声明

- **「添加入库」= 把清单与下载数据写入 SteamTools 管理并落盘**，能否下载取决于下载数据是否齐全：数据齐全时可在 Steam 库中下载；缺 Depot 密钥/访问令牌时暂时无法下载，可在库中右键该游戏「刷新清单」重试。下载数据由默认开启的独立能力 `download_kit` 提供，它不加速也不代下载
- `store_accel` 只处理商店 / 社区 / 创意工坊网页流量，不代理下载、游戏、P2P 与票据
- 能力随 Steam 版本漂移：pattern 失效时对应能力单独降级，其余工具不受影响

## 免责声明

1. **研究用途** — 本项目仅用于工程 / 研究 / 学习，请勿用于商业、违规或任何未经授权的用途
2. **封号风险** — 入库、下载清单等能力可能违反 Steam 服务条款，存在账号风险；**强烈建议使用小号测试**，由此造成的封号、财产损失由使用者自行承担
3. **非官方产品** — 本项目与 Valve / Steam 无任何关联，非官方出品，不提供任何形式的官方支持
4. **数据与隐私** — 本项目不上传账号、密钥、ticket 等敏感数据；日志仅写本机 `steamtools/host.log`（宿主）与 `steamtools/loader.log`（loader）且已脱敏
5. **后果自负** — 使用本项目产生的任何后果由使用者自行承担

> [!CAUTION]
> 使用本项目即视为接受以上条款。

## 借鉴与许可证

本项目在设计与实现中借鉴了多个开源项目，并遵循它们的许可证进行实现；外来内容均保持在原许可证允许的范围内：

- [OpenSteamTool](https://github.com/OpenSteam001/OpenSteamTool) 与 [huanyuejue/OpenSteamTool](https://github.com/huanyuejue/OpenSteamTool)（GPL-3.0）— 能力划分与 Lua 配置生态参考，元数据、Cloud 重定向、注入、ticket 等模块的协议与行为对照；本项目同采用 GPL-3.0-or-later，与上游许可证兼容，相关实现以 Rust 重写
- [Steamcommunity 302](https://www.dogfight360.com/blog/18682/) — 商店及社区解锁思路
- [Feather Icons](https://feathericons.com/)（MIT）— logo 入库图标基础
- 社区清单数据源（ManifestAutoUpdate、ManifestHub 等）— 仅作为公开数据源 URL 使用，未复制其代码
- OpenList（AGPL-3.0）— 云存档同步仅参考其公开驱动流程，未复制其源码

## 许可证

本项目采用 [GPLv3](./LICENSE) 协议开源；漏洞报告见 [SECURITY.md](SECURITY.md)。




