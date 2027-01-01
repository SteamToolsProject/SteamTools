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

**SteamTools** 是 Windows 下 Steam 进程内的 Rust 工具箱：商店一键入库、库右键增强、内嵌配置面板、下载清单与商店加速，并内置成就统计、好友播报、家庭共享、在线修复、云存档、游戏进程注入、Legacy CD Key 与票据 forge 等生态能力。

主路径：商店详情页点「入库」→ 上游 Catalog 链拉元数据 → 原子落盘 `config/lua/stt_{id}.lua` → 库内可刷新 / 移除。

本项目在设计与实现中借鉴了多个开源项目，并遵循它们的许可证进行实现，详见[借鉴与许可证](#借鉴与许可证)。

## 功能

### 入库 / 清单 `catalog_add`（默认开）

- 商店详情页「入库」按钮：AppId → 上游 Catalog 链（CustomHttp / Lua / 社区多源聚合）→ 集中校验 → 元数据**原子落盘** `config/lua/stt_{id}.lua`
- 自动补全 DLC（默认全量，`max_dlc` 上限 64）；配置页管理列表审计缺失 DLC 并可一键「补全 DLC」
- 失败可重试 / 降级：按钮文案、配置页 note、host.log 三处反馈口径一致，并区分已添加入库 / 缺下载数据 / 未同步 / 失败
- 库内管理：受管 App 可一键刷新清单 / 移除入库

### 库 UX `library_ux`（默认开）

- 库内任意 App 右键追加「导出清单包」；受管 App 另追加「刷新清单 / 移除入库」，**Steam 原菜单完整保留**，操作只追加在底部
- 导出包写入 `steamtools/exports/<appid>_<游戏名>.zip`，含规范化 lua、manifest 与 `package.json`；本机已安装且能读到真实 Steam 数据时优先提取 `appmanifest` / `depotcache` / `config.vdf` 的真实 depot key，缺失回退现有入库 lua
- 导出完成后在 Steam 内弹出 UI 提示，点「打开文件夹」在资源管理器定位到导出的 zip
- 非受管 App 不拦原菜单，仅追加导出项

### 配置页 `config_ui`（默认开）

- Steam 内嵌配置面板（Preact + TSX，单 IIFE，无运行时外部资源）
- 工具开关 / 数据源（Catalog 与 Manifest 换源）/ 票据模式 / 成就统计 / 云存档 / 游戏进程注入 / 日志级别 / Lua 目录，改动写 `steamtools.toml` 即热生效
- 支持 Esc / 遮罩点击 / 关闭按钮三条关闭路径，焦点不穿透到 Steam 背景

### 拖放导入 `lua_drop`（默认开）

- 配置页「脚本」页拖入 `.lua` 文件 / 文件夹 / 清单包 `.zip` 或点「选择文件」，导入 `config/lua` 并热重载；可同时识别旁路 manifest 与 `UserGameStatsSchema_*.bin` 成就 schema
- 清单包 `.zip` 按分块上传到宿主重组，导入其中的 lua 与 `manifests/*.manifest`；仍受 `lua_drop` 开关限制
- 「脚本目录」支持额外 Lua 目录（最多 8 个），按顺序加载

### 下载清单 `download_kit`（默认开）

- 为 Steam 下载提供所需数据：manifest 固定（GID/size）、depot key、access token、manifest request code——**不加速下载，也不代你下载**
- Manifest 请求码默认使用 `manifestdex`，可选 `20770407` / `opensteamtool` / `steamrun` / `wudrm`；`[manifest] failover = true`（默认）时首选源失败按顺位换源，失败源冷却 60 秒（单次总预算 15 秒）
- 全部**精确 SHA + 入口签名匹配**才挂载，缺符号 / 缺 pattern 时对应能力单独降级，其余不受影响
- 每项有独立运行时开关与工具中心状态（Ready / DataMissing / PatternMissing / EnvDisabled）

### 商店加速 `store_accel`（默认关）

- 本地 DNS/CDN 候选优选：UDP 公共 DNS、A/AAAA 独立缓存、TCP + SNI/证书/HEAD 探测、候选失败冷却与健康缓存
- 可选用户本机 Clash loopback 回退（本地候选失败最多回退一次）；`http_connect` 保留为自有中继可选出口
- PAC 保存与回滚；**不装根证书、不 HTTPS MITM、不写 Hosts、不加载 WinDivert**；`egress = "disabled"` 时完全不动系统代理

### 联机组网 `connect`（默认关）

纯 Rust 实现的 Steam 网络联机组网（参考 connecttool-qt），公开大厅（AppID 480）建房 / 搜索 / 加入、成员列表、房间聊天、好友邀请回调。

**两种模式**

| 模式 | 原理 | 适用 | 状态 |
| --- | --- | --- | --- |
| TCP 转发 | 端口映射：本机监听 `127.0.0.1:bind_port`（默认 8888），经 Steam P2P 转到房主本机 `127.0.0.1:local_port`（默认 25565） | 能手动填「IP:端口」直连的 TCP 游戏/服务，如 Minecraft Java 版 | 可用 |
| TUN 组网 | 每个成员通过 Wintun 虚拟网卡获得一个虚拟 IP（`10.x.x.x`），游戏里直接连虚拟 IP，支持 TCP/UDP 与局域网广播 | 需要虚拟局域网、依赖 UDP 或局域网搜索的游戏 | 已实现，联机助手按需申请管理员权限。两机实网待验证 |

**TUN 组网怎么用**

1. 双方正常启动 Steam，选择「TUN 组网」并开启联机工具。
2. 「SteamTools 联机组网」会申请管理员权限来配置虚拟网卡、路由和防火墙规则。未签名版的 Windows 授权框可能显示 `SteamTools 联机组网.exe` 和「未知发布者」。请核对程序位于 Steam 安装目录的 `steamtools/connect/` 下。取消后可切换到 TCP 转发。
3. 房主：点「创建房间」，把房间号发给朋友；朋友输入房间号加入，或「刷新列表」加入。
4. 等几秒，两边面板上各自出现虚拟 IP（`10.x.x.x`）与对方的路由。
5. 进入游戏，联机地址直接填对方的虚拟 IP（支持 TCP 和 UDP，以及局域网广播发现）。

**TCP 转发怎么用**

1. 两端都运行 Steam 与 SteamTools，并开启「联机」开关（`[tools.enabled] connect = true`）。
2. 房主：先在游戏里开好本地房间/服务端，确认它监听的端口（例如 Minecraft 服务端默认 25565）；不是 25565 就在面板把「转发端口」改成实际端口。
3. 房主点击「创建房间」，把房间号发给朋友。如果开启了「显示在公开列表」，朋友也可以点击「刷新列表」找到房间。
4. 朋友：进入游戏，服务器地址填 `127.0.0.1:8888`（面板上的「房间端口」），流量经 Steam 转发到房主的 `127.0.0.1:25565`。
5. 房主：自己也进同一个游戏，服务器地址同样填 `127.0.0.1:8888`（本机直连目标服务，不经 Steam）。

- 入口：配置面板「工具」页开关、侧栏「联机」页（内含模式说明与步骤）、Steam 顶部导航「SteamTools」旁的「联机」入口
- TCP 模式只转发 TCP，不支持 UDP 与局域网广播自动发现；这类游戏请用 TUN 组网
- 联机助手 `SteamTools 联机组网.exe`、`steam_api64.dll` 与 `wintun.dll`（Wintun 0.14.1）压缩在 `stbase.dll` 中。首次启用联机时自动写入 `steamtools/connect/`，无需单独下载或手动运行。关闭联机时不会解压。
- TCP 和 TUN 都由独立助手调用 Steamworks API。每次启动助手前逐个核对文件大小和 SHA-256，只替换缺失、损坏或版本不同的文件。请确保当前用户可写入该目录，校验失败时联机会停止启动并显示原因。
- TUN 模式会创建名为 `SteamVPN` 的虚拟网卡并配置 `10.0.0.0/8` 网段地址/路由；退出房间或关闭工具时自动清理
- 关闭「显示在公开列表」只会从 SteamTools 的搜索结果中隐藏房间。知道房间号的人仍可申请加入，工具不会检查好友关系。
- 公开大厅使用测试 AppID 480，存在账号风控/封禁风险，请只用小号研究

### 在线修复 `-onlinefix`

- 游戏启动参数带 `-onlinefix` 时，将其按 480 启动以匹配 P2P 证书，并把 CGameID / 游戏名称 / 所有权票请求映射回真实 AppID
- 同时带 `-realappid` 时不再翻转 AppID；普通启动不触碰 CGameID

### 票据 / SteamStub / Denuvo

- 入库时从本机 `localconfig.vdf` 与 HKCU 已有 AppTicket 按当前账号补真票；支持 `ConfigStoreGetBinary` 的 appticket 读取拦截、SteamStub 补票与 Denuvo 授权状态机
- `[ticket] ipc_forge_mode = "off" | "record" | "forge"`（默认 `forge`）：IPC 所有权票 forge 三态开关，`record` 只写脱敏摘要不改写；修改后重启 Steam 生效
- Lua `forcedenuvo(appid)` 可强制按 Denuvo 处理并跳过保护扫描

### 好友播报与家庭共享

- `[presence] display = "spacewar" | "none"`（默认 `spacewar`）：入库游戏运行时向好友侧播报真实游戏名，改写 Rich Presence 尾条目为 shortcut/480 GameID，并缓存 Rich Presence KV / PersonaState 模板做本地注入与入站改写；`none` 保留 Steam 原生上报
- `[family_share] enabled = false; appids = []`：出站 GamesPlayed 摘除名单内 AppID，并清理入站停玩 / 共享占用通知中的对应条目

### 成就与统计 `[stats]`

**编辑成就**

- 在 Steam 库里右键游戏，选择「编辑成就」。可搜索名称、描述或 ID，按已解锁、未解锁、待保存筛选。勾选解锁，取消勾选重新锁定。「全选结果」只影响当前筛选下可编辑的成就。
- 先退出游戏，再点「保存修改」。在系统窗口核对游戏、AppID 和修改数量后确认。重新锁定会丢失原解锁时间。保存后会等待 Steam 回执并重新读取，若提示失败或超时，请先点「重新读取」核对，部分修改可能已生效。
- 编辑使用当前登录账号的 [Steamworks 成就接口](https://partner.steamgames.com/doc/api/ISteamUserStats)，需要 Steam 在线且游戏许可可用。已识别的受保护和归档项显示为只读。读取和保存时会短暂启动随包助手，可能显示为正在运行该游戏，无需开启联机组网。

**统计展示**

下方的 `setStat` 和外部 API 只影响统计展示。编辑器不会将它们作为写入目标，也不会直接改写 Steam 缓存文件。

- 解析 Lua `setStat(appid, "steamid")` 写入的 SteamID，优先级 `setStat` > 外部 stats API 后台预取 > 预设回退；`[stats] enable_api = false` 可关闭外部 API 解析
- 本地缓存并解析 Steam 二进制 KeyValues 成就 schema（也可通过拖放导入 `UserGameStatsSchema_*.bin`）
- 改写 `GetUserStats` / `GetAchievementsProgress` / `GetGameAchievements` / `GetUserAchievements`（151/147）与 818/819 统计包，返回成就定义、解锁状态与进度

### 云存档 `[cloud]`

- `[cloud] enabled = true`（默认开启）；`mode = "steam760" | "local"`
- `steam760`：把规则内 app 的 Cloud.* 请求改写为 AppID 760 并经 Steam 现有连接转发，存档写入当前账号 760 云存储的 `fsl/<appId>/`，响应按 jobid 回写；无需第三方 DLL 或网盘账号，需 Steam 运行并已登录，配额与 760 其他数据（如截图）共用；冲突处理、待同步重试与启动前恢复由 Steam 原生同步机制负责
- `local`：内置本地仓库 + `127.0.0.1` 回环 HTTP，本地应答 Cloud.* 请求（changelist、上传批次、上传 / 提交、下载、删除、配额）；存档存在 `<root>/<account>/<app>/`（文本 manifest + 内容寻址 blob，默认根目录 `steamtools/cloud`）；不含多设备冲突 / 待同步操作日志 / 本地存档预恢复
- 仅拦截规则内（入库）app；旧配置 `mode = "native"` / `"external"` 分别按 `local` / `steam760` 兼容

### 游戏进程注入 `[inject]`

- `[inject] enabled = false`（默认关闭）；`library_x64` / `library_x86` 填绝对路径或相对 Steam 根目录
- 识别到已配置游戏进程后按架构注入一次（每进程 key 最多一次）；文件缺失、架构不匹配或注入失败只记日志，不阻断游戏启动
- 仅对 Steam pipe 识别到的游戏进程生效；反作弊兼容性请自行评估

### Legacy CD Key

- Lua `setlegacycdkey(appid, "KEY")` 覆盖该 app 的 legacy CD key；未覆盖时按 appid / 账号确定性合成 `XXXX-XXXX-XXXX-XXXX`
- 拦截受管 app 的非 proto 730 请求并在本地生成 785 响应；未命中或超长则透传 Steam 原生流程

## 使用

### 一键安装（推荐）

从 [Releases](https://github.com/SteamToolsProject/SteamTools/releases) 下载 `SteamTools-Setup-<版本>.exe` 并运行。安装器自动检测 Steam 根目录（读注册表）、复制 3 个 DLL、装完逐个核对替换结果，并注册卸载器（卸载时删除文件、`steamtools/` 数据目录与更新备份）。

### 源码构建（手动）

1. 构建（前置：Windows 10+、Rust stable MSVC 工具链、PowerShell 7）：

   ```powershell
   cargo test --workspace --all-features --no-fail-fast -- --test-threads=1
   pwsh tools/build-product.ps1 -Verify
   ```

2. 把 3 个产物复制到 **Steam 根目录**（如 `C:\Program Files (x86)\Steam\`）：

   | 产物 | 说明 |
   |------|------|
   | `stbase.dll` | 宿主：配置 / 状态 / 全部能力（含内嵌商店加速线程，无需独立 helper） |
   | `dwmapi.dll` | 加载器（纯 Rust 转发 + 加载宿主；补齐系统命名导出，失败时可回滚 `.old`） |
   | `xinput1_4.dll` | 加载器备选通道（同上，含 ordinal 109） |

3. 重启 Steam，检查 `steamtools/host.log` 出现 `status=init complete`；商店详情页出现「入库」按钮，导航栏出现 SteamTools 入口。

> [!NOTE]
> 本地 WinHTTP 测试已知偶发 flaky，复跑即过，不影响构建结果。

## 自动更新

每次 Steam 启动时，宿主会在后台检查 GitHub 是否有新版本（`/releases/latest` 302 跳转取最新 tag，无需 API key），并按同一 Release 的 `checksums.sha256` 校验 `stbase.dll` 与两个 loader（`dwmapi.dll` / `xinput1_4.dll`）。资产下载会安全跟随 GitHub 的重定向（仅 HTTPS + `github.com` / `*.githubusercontent.com`），校验通过后原子替换并保留 `.old` 备份——重启 Steam 生效。配置页「运行状态」页会显示当前状态（「已是最新版本」/「新版本已就绪，重启 Steam 生效」/「注入器已更新，重启 Steam 生效」）。

- 在 `steamtools.toml` 里写 `[update] enabled = false` 可关闭（默认开）
- 自动更新只更新 Steam 根目录里**已存在**的 loader，不会主动创建；同版本也会按 hash 修复 loader 漂移；开发构建（宿主 hash 与官方 release 不同）不会被覆盖
- 联机组件跟随 `stbase.dll` 更新。重启后，下次启动联机助手时自动同步对应版本。
- 下载后会预检 PE 架构与 loader 导出（拒绝 forwarder 导出），替换失败自动回滚；更新状态记录在 `steamtools/update/state.txt`
- 更新中断可自愈：旧文件保留为 `*.old`，下次启动自动恢复/清理；loader 加载宿主失败时会尝试 `.old` 回滚并重试；所有错误都不阻塞 Steam，并记录到 `steamtools/loader.log` / `host.log`
- 首次安装或 loader 已损坏导致 Steam 无法启动时，仍由安装器负责修复

## 日志与排查

- `steamtools/host.log`：宿主初始化、pattern 匹配、hook、生态能力、更新等运行日志；级别由 `[log] level` 控制（默认 `debug`）
- `steamtools/loader.log`：loader 加载宿主结果、`loader_version` 与 `.old` 回滚记录（256 KiB 轮转）
- 更新状态记录在 `steamtools/update/state.txt`；更新失败或组件 `skipped` 会写入 `host.log`，不阻塞 Steam
- 缺少 pattern、入口签名不匹配或外部依赖缺失时仅对应能力降级，日志与配置页面会给出原因

## 配置（可选）

`steamtools.toml` 放在 Steam 根目录（与 `steam.exe` 同级）。不创建则使用内置默认（`catalog_add` / `library_ux` / `config_ui` / `download_kit` / `lua_drop` 默认开，`store_accel`、`inject`、`family_share`、`connect` 默认关；`cloud` 默认开，`mode = "steam760"`）。文件被监视，改动热生效：

```toml
[tools.enabled]
catalog_add = true        # 入库 / 清单
library_ux = true         # 库 UX
config_ui = true          # 配置页
download_kit = true       # 下载清单（默认开）
store_accel = false       # 商店加速（默认关）
lua_drop = true           # 拖放导入（默认开）
connect = false           # 联机组网（默认关）

[catalog]
mode = "community"        # 默认: community; disabled / custom_http / lua / community / mock
url_template = ""         # custom_http 时: https://example.com/catalog/{app_id}
auto_dlc = true           # 入库后自动补全 DLC
max_dlc = 64              # 单应用自动补全 DLC 上限

[manifest]
url = "manifestdex"       # manifest request code 源: 20770407 / manifestdex / opensteamtool / steamrun / wudrm
failover = true           # 首选源失败时按顺位换源, 失败源冷却 60 秒

[pattern]
update_enabled = true     # 后台更新 pattern 缓存, 关闭后仍可离线加载内置基线和已有缓存
update_interval_hours = 24
mirrors = [
  "https://gh-proxy.com/https://raw.githubusercontent.com/SteamToolsProject/SteamTools-Patterns/main",
  "https://ghproxy.net/https://raw.githubusercontent.com/SteamToolsProject/SteamTools-Patterns/main",
]

[log]
level = "debug"           # trace / debug / info / warn / error

[lua]
paths = []                # 额外脚本目录 (最多 8 个, 绝对路径)

[ticket]
ipc_forge_mode = "forge"  # 所有权票 forge: off / record / forge (修改后重启 Steam)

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
enabled = true            # 接管配置 app 的 Cloud.* 请求（默认开）
mode = "steam760"         # steam760: 写入 AppID 760 云存储; local: 本地仓库 + 回环 HTTP
root = ""                 # local 模式仓库根目录; 留空用 Steam 根下 steamtools/cloud

[inject]
enabled = false           # 对已识别的游戏进程注入 DLL (每进程一次)
library_x64 = ""          # 绝对路径或相对 Steam 根目录
library_x86 = ""

[connect]
mode = "tcp"              # tcp 或 tun (TUN 模式由联机助手申请管理员权限)
bind_port = 8888          # 房间端口: 游戏里连 127.0.0.1:这个 (仅 127.0.0.1; 仅 TCP 模式)
local_port = 25565        # 转发端口: 房主电脑上的游戏/服务端口 (127.0.0.1; 仅 TCP 模式)
room_name = "ConnectTool 房间"
publish = true            # 是否显示在 SteamTools 的公开列表中, 不控制加入权限

[update]
enabled = true            # 启动时自动检查更新（默认开）
channel = "stable"        # 目前只有 stable
```

Lua 常用指令：

- `addappid(appid [, purchase_time, "depot_key"])` 声明入库 / depot 密钥；`setappdepots(appid, { ... })`、`addtoken(appid, "token")`、`setmanifestid(depot_id, "gid" [, size])`
- `setappticket(appid, "hex")` / `seteticket(appid, "hex")` 写本地票据
- 生态扩展：`setStat(appid, "steamid")` 进入成就 SteamID 解析，`setlegacycdkey(appid, "KEY")` 覆盖 legacy CD key，`forcedenuvo(appid)` 强制按 Denuvo 处理

## Steam 版本兼容

- 不内置硬编码偏移：每次启动按 `steamclient64.dll` / `steamui.dll` 的 **SHA-256** 匹配外置 pattern
- 发布构建通过 `tools/prepare-pattern-bundle.ps1` 从 `SteamTools-Patterns` 读取当前稳定清单, 并取每个组件最近 4 份特征; 源码仓库不保存固定特征表或 DLL 哈希
- 构建脚本把所选文件生成进 `stbase.dll`, 并在 `target/pattern-bundle/bundle.json` 记录源提交与文件摘要; 本机 DLL 命中时无需联网即可写入缓存并加载
- 在线更新先试源仓库直连和 jsDelivr，再按 `[pattern].mirrors` 顺序回退；成功后供下次启动使用，失败保留缓存和内置资源
- `[pattern].mirrors = []` 可关闭第三方镜像；默认每 24 小时检查一次，也可用 `update_enabled = false` 完全关闭联网更新
- 未命中内置版本且在线下载失败时，继续尝试 `opensteamtool/pattern` 旧缓存；没有可用特征只禁用对应能力
- pattern 缺失只禁用对应能力（UI 贡献 / hook），其余工具照常运行；host.log 与工具中心会写明降级原因
- pattern 符号在挂载 detour 前先做入口签名校验；签名不匹配（如新版 Steam 下的旧 pattern）会被拒绝并记录日志，不会改错地址

## 构建

产物（MSVC release）：

| 产物 | 输出路径 |
|------|----------|
| `stbase.dll` | `target\release\stbase.dll`（`stt-host` cdylib 输出名） |
| `dwmapi.dll` | `target\release\dwmapi.dll`（`stt-loader-dwmapi`） |
| `xinput1_4.dll` | `target\release\xinput1_4.dll`（`stt-loader-xinput`） |

`tools/build-product.ps1` 用 `connect` 配置编译助手，用默认 `release` 编译两个加载器。宿主单独使用 `host-release` 配置优化体积，解压和哈希校验仍按速度优化。脚本将三个 DLL 统一放入 `target/release`。请用此入口构建发布版，直接构建发布宿主缺少 `STT_CONNECT_HELPER` 或 `STT_PATTERN_SOURCE` 时会中止。普通 debug 构建不要求这两项资源，仍可使用外置助手并按现有回退链加载特征。

构建入口默认从特征库 `main` 取每组件 4 份，也可用 `-PatternRef` 固定分支或标签、用 `-PatternCount` 调整数量。离线复现时，先把可信特征快照准备到 `target` 下，再设置绝对路径环境变量 `STT_PATTERN_SOURCE` 调用构建入口。特征文件只进入构建目录和最终 DLL，不进入源码 Git 历史。

`-Verify` 会离线检查内嵌内容、解压结果和助手启动。运行 `pwsh tools/package-product.ps1` 生成 `dist/SteamTools-local-win64.zip`。支持 `SmallestSize` 的 .NET 运行时使用最高压缩级别，旧版回退到 `Optimal`。

**联机助手的可选代码签名**

构建脚本在压缩前调用 `tools/prepare-connect-helper.ps1`。如需签名，将环境变量 `STT_CONNECT_SIGN_THUMBPRINT` 设为当前用户「个人」证书库中受信任代码签名证书的 40 位指纹。脚本使用 Windows SDK SignTool 把「SteamTools 联机组网」写入 Authenticode 程序名称，签名或验证失败会停止打包。未配置时沿用未签名构建，实际弹窗由 Windows 决定。GitHub 托管构建机默认没有该证书。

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
             ├─ stt-steamclient    拥有权 / 下载数据 / 网络管线 / 成就 / 云存档 / 注入 / 票据 / 在线修复
             ├─ stt-store-accel    商店加速（DLL 内线程，PAC + CONNECT）
             └─ stt-update         组件级自更新（宿主 + loader）
```

配套：`stt-metadata`（pattern 解析）· `stt-hook`（可卸载 detour）· `stt-platform`（WinHTTP / 文件系统 / 进程与 DLL 平台 API）。

## 边界与声明

- **「添加入库」= 把清单与下载数据写入 SteamTools 管理并落盘**，能否下载取决于下载数据是否齐全：数据齐全时可在 Steam 库中下载；缺 Depot 密钥/访问令牌时暂时无法下载，可在库中右键该游戏「刷新清单」重试。下载数据由默认开启的独立能力 `download_kit` 提供，它不加速也不代下载
- **「导出清单包」** 只打包本机已有数据：优先本机真实安装的 `appmanifest` / `depotcache` / `config.vdf` depot key，缺失回退现有入库 lua；不会联网补全，缺失项会写入 `package.json` 并在 Steam 内导出完成提示中提示；点「打开文件夹」定位到 zip
- `store_accel` 只处理商店 / 社区 / 创意工坊网页流量，不代理下载、游戏、P2P 与票据
- 生态能力按配置启用：`presence` 默认 `spacewar`，`cloud` 默认开（`mode = "steam760"`），`family_share` / `inject` 默认关闭；缺配置、缺 pattern 时降级为原生行为
- 云存档 `steam760` 写入当前账号 AppID 760 云存储（与截图共用配额，需 Steam 运行并已登录），冲突处理、待同步重试与启动前恢复由 Steam 原生同步机制负责；`local` 仅提供本地仓库 + 回环传输，不含多设备冲突 / 待同步操作日志 / 本地存档预恢复
- `inject` 仅对 Steam pipe 识别到的游戏进程生效，反作弊游戏请自行评估；`-onlinefix` / 票据 forge / Legacy CD Key 等仅用于兼容研究，不保证联机、DRM 或反作弊环境表现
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

- [OpenSteamTool](https://github.com/OpenSteam001/OpenSteamTool) 与 [huanyuejue/OpenSteamTool](https://github.com/huanyuejue/OpenSteamTool)（GPL-3.0）— 能力划分与 Lua 配置生态参考，元数据、Cloud 重定向、注入、ticket、成就统计、好友播报 / 家庭共享、Legacy CD Key 等模块的协议与行为对照；本项目同采用 GPL-3.0-or-later，与上游许可证兼容，相关实现以 Rust 重写
- [Watt Toolkit](https://github.com/BeyondDimension/SteamTools)（GPL-3.0）提供了成就勾选、变更确认和保存流程的交互参考。
- [Steamcommunity 302](https://www.dogfight360.com/blog/18682/) — 商店及社区解锁思路
- [CloudRedirect](https://github.com/huanyuejue/CloudRedirect)（MIT）— Steam 760 云存档改写的协议行为对照（760 命名空间、请求与响应改写），以 Rust 重写
- [connecttool-qt](https://github.com/moeleak/connecttool-qt)（MIT）— 联机组网的协议与行为参考，以 Rust 重写；发行包附带 Valve Steamworks SDK redistributable 的 `steam_api64.dll`（联机使用公开测试 AppID 480，成就编辑使用所选游戏的 AppID）与 WireGuard 官方预编译的 `wintun.dll` 0.14.1（SHA-256 `E5DA8447DC2C320EDC0FC52FA01885C103DE8C118481F683643CACC3220DAFCE`，未修改，按其 prebuilt binaries 许可随软件分发）
- [Feather Icons](https://feathericons.com/)（MIT）— logo 入库图标基础
- 社区清单数据源（ManifestAutoUpdate、ManifestHub 等）— 仅作为公开数据源 URL 使用，未复制其代码
- OpenList（AGPL-3.0）— 云存档同步仅参考其公开驱动流程，未复制其源码

## 许可证

本项目采用 [GPLv3](./LICENSE) 协议开源；漏洞报告见 [SECURITY.md](SECURITY.md)。




