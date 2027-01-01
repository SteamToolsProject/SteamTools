# Changelog

本文件记录 SteamTools 每个发布版本的更新内容。
格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/), 版本号遵循语义化版本 (SemVer)。

## [Unreleased]

## [v0.4.2] - 2027-01-01

### Added

- **成就编辑**: 游戏库右键新增「编辑成就」, 可搜索、筛选并批量解锁或重新锁定当前账号的成就;
  保存前显示本机确认, 提交时校验原状态并等待 Steam 回执后回读, 失败或超时可重新读取核对
- **本地化名称**: 按 Windows 显示语言解析新版 Steam 缓存中的游戏名、成就名称和说明,
  同时保留原名用于已添加页搜索
- **离线特征与镜像回退**: 发布构建从 `SteamTools-Patterns` 的稳定清单和近期记录自动选取特征并
  内嵌到 `stbase.dll`, 在线刷新再按上游直连、jsDelivr 和可配置 HTTPS 镜像顺序获取

### Changed

- **面板与批量导入**: 等待设置写入回执后再确认保存, 批量导入先读完并校验全部批次,
  ZIP 分片读取共用连续读取逻辑, 规则重载时刷新名称、封面和面板缓存
- **自动更新恢复**: 新版本未通过重启校验前保留更新状态和 `.old` 备份, 同时继续执行文件归属、
  暂停和共存保护
- **配置写入**: 防抖从最后一次修改重新计时, 已还原到原值时不写盘, 关闭 Lua 特性时仍保持宿主可编译

### Fixed

- **联机地址与 WebSocket**: 修正节点地址映射和子网分配边界, 分段读取帧时共用回复截止时间
- **已添加页展示**: 支持按 Steam 原名搜索, 移除卡片位移动画以避免缩放时文字与邻卡封面模糊

## [v0.4.1] - 2027-01-01

### Added

- **新版安装器**: 安装向导改用像素列车主题, 统一目录选择、替换确认、安装进度和结果页面,
  支持中英文界面, 并在确认页列出同名文件冲突与 OpenSteamTool 痕迹
- **安装记录与冲突保护**: 为 `stbase.dll`、`dwmapi.dll`、`xinput1_4.dll` 及备份写入
  `steamtools/installed.sha256`; 安装、更新、恢复和卸载按摘要核对归属, 只处理确认属于
  SteamTools 的文件, 保留 OpenSteamTool、混装、未知文件和用户修改
- **暂停与恢复**: 核对记录和版本后可暂停或恢复两个共享文件 (`dwmapi.dll` /
  `xinput1_4.dll`, 暂存为 `.stt-paused`), 由安装器内置的 `stt-maintenance` 执行安全改名与
  失败回滚; 暂停时阻止静默安装和自动更新, 卸载前核对暂存文件
- **共享脚本保护**: `config/lua` 同名脚本按写入记录、文件标识和内容摘要核对,
  保留未登记、被其他工具修改或来源不明的脚本; 移除时提示保留数量
- **便携包安装记录**: 便携 ZIP 新增 `steamtools/installed.sha256`, 安装器和更新器可识别
  完整便携安装; 旧版兼容清单补入 `v0.4.0` 官方三个 DLL 摘要, 现有 `0.4.0` 可直接升级

### Changed

- **配置隔离**: 保存设置改为写入 `steamtools.toml`, 保留原有 `opensteamtool.toml` 不变,
  首次保存沿用旧配置内容
- **更新保护**: 自动更新恢复与替换前核对安装记录和 OpenSteamTool 文件清单, 替换前落盘
  新旧摘要; 安装器与更新器共用更新锁, 只读、占用或归属变化时暂停操作并保留原文件
- **发布构建**: 正式构建同时生成 `stt-maintenance.exe`; 安装器内置维护程序但不复制到
  Steam 目录, 便携包校验清单与安装记录由同一脚本生成
- **卸载保护**: 卸载器只删除核对通过的 SteamTools 文件, 保留已修改、来源不明或属于
  OpenSteamTool 的文件及备份

### Fixed

- **共享目录误改**: 保存设置不再改写 OpenSteamTool 配置, Lua 迁移不再自动删除同内容旧文件
  或挪走同名目标; 刷新中断时按实际文件恢复, 无法确认归属时停止并保留现场

## [v0.4.0] - 2027-01-01

### Added

- **联机组网 `connect` (默认关)**: 新增独立联机工具与面板页面, 支持 Steam 公开大厅建房 /
  搜索 / 加入、成员列表、房间聊天和好友邀请; TCP 转发适合可手动填写地址的游戏,
  TUN 组网通过 Wintun 提供虚拟 IP、路由和局域网广播, 首次启用或切换到 TUN 时
  由独立助手申请管理员权限
- **联机助手随宿主分发**: 新增 `SteamTools 联机组网.exe`, 在 Steam 进程外运行
  Steamworks API; 助手、`steam_api64.dll` 和 `wintun.dll` 压缩内嵌于 `stbase.dll`,
  启用时按大小和 SHA-256 校验并自动修复, 无需另下组件
- **成员连接质量**: 成员详情可展开查看 Steam 直连 / 中继线路、往返延迟、本机排队、
  两端接收质量和本机 `LimitExceeded` 拒发累计; 旧助手或缺少样本时显示未知
- **设置面板与状态页重做**: 六页统一深蓝灰配色和图文侧栏, 加入像素插画、工具启用概览、
  可点击的游戏 / 工具计数和自动更新状态; 重新整理开源组件、参考项目与免责声明,
  支持窄窗阅读、键盘焦点循环和减少动态效果

### Changed

- **联机传输**: 每条连接建立前把发送上下限设为 2 MiB/s、双向缓冲设为 2 MiB、
  接收队列设为 2048 条, 房内轮询缩短到 2 ms, 降低游戏区块传输时的积压;
  不支持时保留原配置
- **联机交互**: 重构建房 / 加入 / 成员 / 聊天布局, 显示等待联网和错误信息,
  保护建房草稿并统一限制房间名、房间号、端口和聊天输入
- **面板性能**: 拖动按帧更新, 游戏列表只渲染可视区域与缓冲行并按需加载封面;
  修正跨窗口切页和导航入口复用逻辑
- **构建与发布**: 本地、CI、部署和便携包统一走 `tools/build-product.ps1`;
  宿主采用体积优化配置, 联机组件按需解压, 便携 ZIP 使用更高压缩档位

### Fixed

- **联机生命周期**: 清理退房、断开和失败后的残留成员与错误状态; 处理请求超时、迟到回调、
  辅助进程启动竞态和模式切换, 提权后切换 TCP / TUN 不再重复触发 UAC
- **联机状态**: 退房失败时返回真实原因, 宿主复用共享房间快照和未变化列表,
  并按实际房间模式开启 TCP 监听
- **状态页**: 游戏数统一按已添加列表统计, 不再混用规则总数; 更新失败、重启生效和
  关闭状态使用准确文案与颜色

## [v0.3.6] - 2026-12-28

### Added

- **Steam 内统一弹窗 / 信息条套件**: 注入端新增 `window.__STTUI`, 统一 `modal` /
  `infobar` 样式与交互 (进度条、超时兜底、同 id 覆盖置顶); 商店页「添加入库」/
  「解锁 DLC」/ 菜单项点击即弹进度反馈, 宿主结果回写同一提示; 库右键动作与导出
  完成弹窗也迁移到套件
- **已拥有游戏只解锁 DLC**: 真拥有游戏在商店页 / 库右键 / 面板都只写 DLC 规则
  (lua 头带 dlc-only 标记, 主游戏不进 `apps`), 商店页按钮按未拥有 / 整包受管 /
  真拥有或 dlc-only 分三态, 菜单提供「解锁全部 DLC」「选择 DLC…」; 库右键任意 App
  可按 DLC 状态显示解锁 / 补全 / 刷新 / 移除, 审计加 6 小时缓存
- **配置面板界面重做**: 侧栏「数据源」改名「配置」并加滑块指示动效; 配置页改为
  单列长页 + 左侧目录跳转 (滚动高亮、滚到底兜底); 脚本目录页改为整块拖放卡片;
  工具页收拢功能开关 (自动加 DLC / 清单换源 / 成就统计 / 云存档 / 进程注入) 并加
  细进度线; 已添加页改为统计条 + 搜索 + 两列封面横卡; 状态页改为上下两张信息列表卡
  并加入开源组件、参考项目与免责声明
- **面板拖动与位置记忆**: 拖动标题栏移动面板, 双击标题栏居中, 位置存 `localStorage`
  并在打开 / 缩放时夹回可视区
- **面板动效**: 面板淡入上浮 / 反向淡出, 切页按侧栏顺序左右滑入, 标题淡入, 侧栏选中
  滑块滑动, 控件补过渡并支持 `prefers-reduced-motion`
- **商店页菜单 / DLC 选择浮层**: 下拉菜单与 DLC 选择浮层改用套件样式, 每项两行、
  图标 + 标题, 宽 520 的筛选列表与全选 / 全不选、已选计数, 筛选后保留已勾选

### Changed

- **受管 lua 文件名**: 新写入与导出改回 `<appid>.lua`, 启动时把旧 `stt_<id>.lua`
  迁回 (`<id>.lua` 已存在时同名内容删旧, 内容不同则把已有文件挪到
  `import_<id>.lua`); 旧 `stt_` 文件名仍被识别
- **脚本目录**: 固定为 `<Steam>/config/lua`, 移除面板「指定加载目录」与
  `[lua] paths` 配置项, 旧 toml 的 `[lua]` 段忽略
- **库封面选择**: 优先 `header.jpg`, 其次 `capsule_616x353.jpg`, 最后
  `library_600x900.jpg`
- **面板底部提示栏移除**: 保存 / 导入 / 导出等消息改走信息条与弹窗, 面板打开时
  信息条贴顶显示且不挡标题栏
- **UI 打包**: 内嵌 CSS 由 esbuild 压缩并去掉换行, `charset` 改 utf8, JS target
  升到 es2020

### Removed

- `[lua] paths` 配置段与 `ConfigIntent::AddLuaPath` / `RemoveLuaPath`、
  快照 `lua_paths` / `lua_dir` 字段
- 面板底部 note 条与独立的导出提示样式 (`ui_notice` 改由统一套件渲染)

## [v0.3.5] - 2026-12-26

### Added

- **入库清单包导出/导入**: 库内任意 App 右键新增「导出清单包」, 输出
  `steamtools/exports/<appid>_<游戏名>.zip` (规范化 lua + `manifests/*.manifest` +
  `package.json`); 本机已安装且能读到真实 Steam 数据时优先提取 `appmanifest` /
  `depotcache` / `config.vdf` 的真实 depot key, 缺失回退现有入库 lua; 导出完成后在
  Steam 内弹出 UI 提示, 点「打开文件夹」在资源管理器定位到 zip; 配置页「脚本」
  支持拖入/选择 `.zip` 清单包, 前端分块上传由宿主重组导入并复用 lua 导入后处理
- **云存档 Steam 760 后端**: `[cloud] mode = "steam760"` 把规则内 app 的 Cloud.* 请求改写为
  AppID 760 并经 Steam 现有连接转发, 存档写入当前账号 760 云存储的 `fsl/<appId>/`,
  响应按 jobid 回写; 无需第三方 DLL 或网盘账号, 配额与 760 其他数据 (如截图) 共用;
  冲突处理、待同步重试与启动前恢复由 Steam 原生同步机制负责

### Changed

- **云存档默认开启**: `[cloud] enabled` 默认 `true`, 缺省后端 `steam760` (不写 `[cloud]`
  或只写 `mode` 也生效); 面板初始 snapshot 同步默认值

### Removed

- **云存档外部 DLL 宿主**: 移除 `cloud_redirect.dll` 加载与 `cloud.library` 配置;
  `mode = "external"` / `"native"` 分别按 `"steam760"` / `"local"` 兼容,
  `local` 保留原本地仓库 + 回环 HTTP 后端

## [v0.3.4] - 2026-12-25

### Fixed

- **新版 Steam 库显示**: 修正新版 `BuildCompleteAppOverviewChange` pattern 偏移与签名,
  适配最新 Library UX 补推送 (`AddedOrCreated`)、宽限重试与移除保护, 修复新版 Steam
  1797911173 下假入库游戏不显示或被误移除
- **新旧 Steam 兼容**: `CNetPacket` 按运行时内存形态自动识别旧版/新版布局;
  `BuildSpawnEnvBlock` 优先 `BuildSpawnEnvBlockV2` 并保留旧版 ABI 回退;
  IPC 方法表同时支持旧版 `52ff` 与新版 `8673`; 旧版 `CSteamApp`/`AppOwnership`
  偏移已核对一致, 兼顾 10.85 与 11.36 两代 Steam
- **所有权与共享许可**: 补齐 `AppOwnership` 新字段清理, 跟踪原生/家庭共享许可,
  移除假入库时不再误摘真实共享游戏
- **pattern 缓存刷新**: 增加缓存版本标记, 升级后自动重新拉取并覆盖旧缓存 toml;
  修复已存在缓存文件无法替换的问题

## [v0.3.3] - 2026-12-25

### Fixed

- **自更新资产下载**: 修复 GitHub Release 资产 302 重定向导致 `checksums status=302` 的问题;
  手动跟随 301/302/303/307/308, 仅允许 HTTPS + `github.com` / `*.githubusercontent.com`,
  限制跳数与大小, 传输失败有限重试
- **loader 漂移**: 同版本也按 `checksums.sha256` 修复已存在 loader 的 hash 漂移;
  开发/手工修改的宿主（hash 不一致）不被覆盖
- **loader 导出面**: `dwmapi.dll` 代理补齐系统命名导出（含 `DllGetClassObject`、
  `DllCanUnloadNow`、`DwmTetherTextContact`、`Dwmp*`）, `xinput1_4.dll` 补 ordinal 109;
  加载宿主失败时尝试 `.old` 回滚并重试
- **落地与恢复**: 下载文件先校验 PE/导出（拒绝 forwarder）与 SHA-256, 再用 `ReplaceFileW`
  原子替换并保留 `.old`; 单文件失败回滚, 状态写入 `steamtools/update/state.txt`,
  启动时确认生效并清理; 增加更新互斥锁与共享冲突重试
- **安装器**: 装完核对 3 个 DLL 大小, 卸载清理 loader 备份与中间文件

## [v0.3.2] - 2026-12-25

### Fixed

- **安装器未替换旧注入器**: 安装器不再沿用旧安装目录 (`UsePreviousAppDir=no`),
  多候选 Steam 根时取 `steam.exe` 最新的那个并补充 `D:\Program Files\Steam` 等兜底路径;
  DLL 增加 `restartreplace` 处理占用, 装完核对 `dwmapi.dll` 大小并在未替换时明确提示

## [v0.3.1] - 2026-12-25

### Fixed

- **dwmapi 代理转发**: 新版 `SteamUI.dll` 静态导入 `dwmapi!DwmSetWindowAttribute`,
  原链接器转发 `DWMAPI.Dwm*` 会解析回代理自身导致 `LoadLibrary(steamui.dll)` 失败
  (报 `Failed to load steamui.dll`); 改为按绝对路径加载系统 `dwmapi.dll` 并由导出桩转发

## [v0.3.0] - 2026-12-25

解锁生态闭环: 成就统计、家庭共享过滤、在线修复、好友播报、云存档、进程注入与 legacy CD Key, 修冷启动配置同步.

### Added

- **成就与统计**: `[stats] enable_api` 决定是否从外部 stats API 解析成就 SteamID;
  `setStat(appid, "steamid")` 写入规则并参与解析; 本地缓存并解析二进制
  KeyValues schema, 出站 151 服务作业按 legacy/cloud/stats 分发, 818/819 响应改写
- **好友 Rich Presence**: `[presence] display = "spacewar" | "none"`, 出站
  GamesPlayed 广播真实游戏名, 入站 PersonaState 注入缓存条目并改写入站推送
- **家庭共享**: `[family_share] enabled/appids` 从出站 GamesPlayed 摘除名单内
  App, 入站停玩/共享占用通知清理条目
- **在线修复**: 识别 `-onlinefix` / `-realappid` 与 480 伪装, 启动期 CGameID
  回写真实 AppID (P2P 接口调用后保留 480), 所有权票请求按真实 AppID 分流
- **云存档**: `[cloud] enabled / mode / library / root` 双模式, `external` 宿主
  `cloud_redirect.dll`, `native` 内置协议层 (changelist / 上传批次 / 文件上传与
  提交 / 下载 / 删除 / 配额), 本地 manifest + 内容寻址 blob 仓库与 `127.0.0.1`
  回环 HTTP 传输
- **游戏进程注入**: `[inject] enabled / library_x64 / library_x86`, 已配置游戏
  进程按架构注入一次 (VirtualAllocEx + CreateRemoteThread)
- **Legacy CD Key**: 新增 Lua 指令 `setlegacycdkey(appid, "KEY")`, 本地覆盖或
  合成 legacy CD key 并应答 730/785 非 proto 帧
- **SteamStub 补票与 Denuvo 授权**: `ConfigStoreGetBinary` 拦截 apptickets 读取,
  缺票按 donor 补票并改写 appid; SteamStub 握手、Denuvo 保护扫描与授权状态
  持久化闭环; 新增 Lua 指令 `forcedenuvo(appid)`
- **清单源换源**: `[manifest] failover` (默认开启), 新增 20770407 模板源,
  请求码失败按顺位换源, 失败源冷却 60s、单次总预算 15s; 配置页同步开关
- **配置面板**: 新增 stats/cloud/inject 配置项, 云存档后端 `external`/`native`
  切换与仓库目录输入, 清单源自动换源开关

### Changed

- **网络管线**: 新增共享入站待投递队列、proto 帧与 header 字段读写, 出站/入站
  hook 统一挂接 consumer 管线
- **配置兼容**: 兼容读取 fork 的 `opensteamtool.toml` 未知段, 保存时透传
- **Steam 凭据**: 新增跨进程探测 (进程创建时间、镜像路径、模块列表、Wow64 环境
  块) 与 HKCU 按 App 的 SteamID 读取

### Fixed

- **冷启动配置同步**: `run_init` 在 `setup_ipc_layer` 之后补调
  `sync_configured_from_state`, 修复冷启动不应用 stats / legacy key / cloud /
  inject 配置的问题
- **云存档启动日志**: `sync_cloud_apps` 提前到 `configure_cloud` 之前,
  `cloud_native=ready` 带上正确 app 数
- **detour 测试告警**: 调整 `with_rwx` 与 `HookTransaction` 顺序, 消除新版
  clippy `items_after_test_module`

## [v0.2.7] - 2026-12-25

启动失败修复与日志可读性: 加载器不再拖垮 Steam, hook 挂接前验签, 日志降噪.

### Added

- **加载器日志**: `steamtools/loader.log` 记录每次宿主加载结果
  (`host_load ok/restored/win_err/...`), 256 KiB 轮转; 宿主起不来时也有痕迹
- **宿主启动体检**: `host_init=starting` 带 `version/pid`, 新增
  `host_init=env` (legacy 目录、`stbase.dll.old/.new`、外来 `opensteamtool*`/
  `diversion*` 模块), `session_start` 带 `version=`
- **入口签名校验**: steamui 库页 detour、package hooks、IPCProcessMessage
  hook 统一按 pattern 的 `ByteSig` 校验入口签名; 缺签名或对不上不挂 detour,
  工具中心显示「pattern 入口签名不匹配」

### Changed

- **日志降噪**: `*_stats` 统计日志改 30s 采样; rearm 等待类日志只在状态/原因
  变化时写、同状态 60s 一条心跳; `ipc=rearm waiting` 输出真实 status/detail;
  `cef_debug` 模块列表去重并带 IAT 统计; `store_cdp` 回退日志只在原因变化时
  记一条 warn
- **脱敏修正**: `download_kit` 摘要字段改名 `manifest_status/key_status/
  token_status/request_code_status`, 不再被 `key=`/`token=` 脱敏规则误吞状态值

### Fixed

- **加载器失败阻断 Steam**: `dwmapi.dll` / `xinput1_4.dll` 的 `DllMain` 不再
  因 `stbase.dll` 加载失败返回 0 (部分用户启动报 `Failed to load steamui.dll`
  且无 host.log); 缺宿主时自动还原 `stbase.dll.old` / `.new`, 改用宽字符
  绝对路径加载宿主
- **自更新换宿主中断**: 先把新文件完整落 `.new` 再改名 target→`.old`,
  最终改名失败回滚 `.old`; target 缺失也能安装, 清理残留 `.new`

## [v0.2.6] - 2026-12-24

本机真票补全与 IPC 票据 forge: 假入库游戏启动不再 error 54, 配置页可控.

### Added

- **IPC 票据 forge**: hook `steamclient!IPCProcessMessage`, 拦截
  `IClientUser::GetAppOwnershipTicketExtendedData` 响应, 用本机已登录账号的
  真票 (localconfig / HKCU) 拼目标 AppID 写回响应, 让 Steam DRM 验签通过;
  原生许可、配置外 app、无同账号 donor 均透传降级, 默认开启
  (`[ticket] ipc_forge_mode = "forge"`)
- **配置页票据模式**: 「数据源 → 票据」三选一 (关闭 / 仅记录 / 启用), 写回
  `[ticket] ipc_forge_mode` 并注明重启 Steam 生效; 快照新增
  `ipc_forge_mode` / `ipc_forge_modes`
- **入库本机真票补全**: 社区源缺票时从本机 `localconfig.vdf` 与 HKCU
  已有 AppTicket 补主 app 票 (按当前账号过滤, 拒收家庭共享/别账号票)
- **HKCU 全量票枚举**: `enumerate_app_tickets` 枚举 HKCU 所有带 AppTicket 的
  app, 供 donor 池与真票补全复用

### Fixed

- **IPC forge 响应布局**: 真机 record 实测 `pTicket` 按 `cbMaxTicket` 定长
  占位, 四个偏移字段在固定尾部 (`1045 = 1+4+1024+16`), 修正响应写入器
- **IPC 结果码**: `IPCProcessMessage` 返回值是 bool, 改读 `p_write[0]` 的
  IPC 结果码, 不再永远跳过 forge
- **donor 池多账号**: 同 appid (如 228980) 多账号重复时会留住别的账号票;
  donor 池先按当前账号过滤, GetSteamID spoof 同样限定同账号
- **record 日志脱敏**: record 模式只写长度/头字段/偏移候选摘要, 不再把票
  字节 hex 写入 `host.log`

## [v0.2.5] - 2026-12-15

「添加入库」语义纠正与配置面板改版: 商店按钮先说清数据齐不齐, 已添加页改卡片,
侧栏精简对齐 Steam 设置页.

### Added

- **本地封面复用**: 已添加卡片优先用 Steam 已下载的
  `appcache/librarycache/<appid>/header.jpg` (其次竖版图), host 转 data URI 带进快照
  (256KB 上限), 失败回退 Steam CDN 素材, 再失败纯文字卡, 不额外下载图片

### Changed

- **添加入库语义**: 商店按钮最终文案区分已添加入库 / 已添加·缺下载数据 /
  已添加·未同步 / 添加失败; 面板 note 改人话并提示缺数据可右键「刷新清单」重试
- **入口收敛**: SteamTools 入口只认用户名旁的真 tab, 去掉右下角悬浮兜底按钮,
  设置弹窗里不再误挂第二个入口
- **面板视觉**: 侧栏精简为图标导航, 页眉去重, 中性深灰基线 + Steam 蓝焦点对齐原生设置页;
  已添加页由列表改为卡片网格, 刷新/移除改为图标按钮
- **文案人话化**: 数据源 (自定义接口/本地脚本/社区多源/开发模式)、连接 (高速通道/兼容通道)、
  工具名 (添加入库/库右键菜单/设置面板/下载数据)

### Removed

- 悬浮球小助手 (stt-tray) 已撤回, 不在本版发布物中

## [v0.2.4] - 2026-12-13

管理列表新增「补全 DLC」: 后台审计已入库应用缺失的 DLC 数, 一键强制全量重拉。

### Added

- **补全 DLC 按钮**: 配置页管理列表显示「缺 N 个 DLC」, 点击后无视全局
  `auto_dlc` 开关, 按全量 DLC 模式重新拉取该应用的清单与密钥
- **后台 DLC 审计**: 宿主新增审计线程, 串行比对候选 DLC 与本地规则,
  算出缺失数写入快照 (`managed_missing_dlc`); 候选拉取失败或被截断时
  记为失败并在 300 秒后重试, 不再误报「无缺失」
- **`dlc_candidates`**: 从商店 picker 的 DLC 列表拆出只取 id 的候选接口
  (去重、去主应用、`max_dlc` 截断、元数据/商店双来源), 供审计复用

### Fixed

- **审计新鲜度**: 规则重载后 epoch 可能回退碰撞导致旧结果被当新鲜;
  改用宿主侧单调 generation + owned 集指纹判定, 变更后自动重审
- **审计状态泄漏**: 发送失败时回滚 pending 标记; 移除/刷新/补全时同步
  清理审计条目, 在途结果按 token 校验不再复活已移除应用

## [v0.2.3] - 2026-10-03

修复 Valve 收紧匿名清单请求码后「无网络连接 / Access Denied」的下载失败。

### Added

- **ManifestDeX 请求码源**: `[manifest] url = "manifestdex"` (OST PR #200 对齐,
  `https://manifest.manifestdex.com/{gid}`, 带 `User-Agent: ManifestDeX/1.0`),
  作为新默认源置于 HTTP 链首; 配置面板数据源下拉同步可选

### Changed

- `[manifest].url` 默认值 `opensteamtool` → `manifestdex`
  (`manifest.opensteamtool.com` 已 403 不可用); 原四个源仍可按名切换, 失败自动降级

## [v0.2.2] - 2026-10-01

Pattern 版本兼容回退, 以及安装器 steam.exe 运行检测修复 (首次真正编译出货)。

### Added

- **pattern 远端按 SHA 回退**: 主清单重新钉定; 钉死清单不含当前 `steamclient64.dll` /
  `steamui.dll` SHA 时, 依次回退 SteamTools-Patterns `main` (GitHub Raw / jsDelivr)
  与 steam-monitor 源, 解析成功即原子写入本地缓存

### Fixed

- **安装器误报 Steam 在运行**: 不再用窗口标题 `"Steam"` 判断; 改为 WMI `Win32_Process`
  查询 `steam.exe` 进程. 任意同名窗口不再误拦安装/卸载; 支持退出后「重试」;
  修复此前 Toolhelp32 版本从未通过 Inno 编译的问题

## [v0.2.1] - 2026-08-09

社区源 ticket 贯通 (lua / 注册表), 以及库「购买」相关的 package0 / forge 闸门修复。

### Added

- **Catalog ticket 字段**: `CatalogBundle` 保留 `app_tickets` / `etickets` / `steam_ids`,
  社区源解析不再丢弃 ticket 相关字段
- **lua `setAppticket`**: DSL 写出 app ticket; 导入兼容 `UserGameStatsSchema`
- **HKCU 凭据**: 平台层读写 `AppTicket` / `ETicket` / `SteamID`, 与入库落盘对齐

### Fixed

- **热重载误删 package0**: lua 重载 / 导入后改用 `ensure_configured` 只补缺,
  禁止 `reconcile_owned` 把仍受管 id 清掉 (库变「购买」)
- **冷启 forge 闸门**: seed / 同步 configured 后刷新 `CONFIGURED_NONEMPTY`,
  避免冷启动 CheckAppOwnership 不 forge、库仍显示购买

## [v0.2.0] - 2026-08-03

入库链路补齐 DLC / 清单下载数据, 配置面板支持拖放导入社区 lua, 下载与 package 注入若干稳定性修复。

### Added

- **自动 DLC**: 主游戏入库后可按配置自动扩展 DLC; 有清单+密钥则完整合并,
  否则仅 `addappid` 解锁; 失败/超时不拖垮主游戏 (`catalog.auto_dlc`, 默认开)
- **商店 DLC 勾选**: 入库菜单增加「仅游戏 / 选择 DLC」; Store DLC picker 浮层,
  `CatalogDlcMode` (Full / GameOnly / Selected) 两段 list/commit 协议
- **本地 lua 拖放导入**: 配置面板「脚本目录」支持 dropzone / 文件选择;
  `import_local` 引擎校验 DSL 后写入 `config/lua`, 即时 package/库对齐;
  工具开关 `lua_drop` (拖放导入)
- **社区 DSL 大小写别名**: 兼容 `setManifestid` / `AddAppId` / `AddToken` /
  `setAppDepots` 等社区脚本常见写法
- **Catalog 源链增强**: CatMisteam 完整 Provider + key Enricher;
  Community → CatMisteam → CaiGamer 回退; token 缺失时 CaiGames appinfo 补
  access token; `listofdlc` 等字段解析带出 `related_dlc_ids`
- **入库缺下载数据提示**: 成功但缺 depot key / access token 时商店页弹窗提示
  (可右键刷新清单重试); 入库结果携带 `MissingDownloadData`
- **depotcache 落盘**: manifest 双写 Steam `depotcache`; `setmanifestid` 写出
  非零 size, 避免假 license 安装对话框显示 0B
- **package0 multi-app 注入**: 入库后覆盖主 app + 全部 depot (对齐 OST);
  库 UI 仍只认主 app; 反馈 DLC 计数 (`dlc_unlock` / `dlc_full`)
- **配置面板**: 源设置页「自动添加 DLC」开关; 脚本页底部粘性反馈条

### Changed

- Community 成功路径不再因 key 不完整硬失败; 缺 key 改由上层 missing 提示
- 管理列表识别 `stt_` / `import_` / 纯数字文件名

### Fixed

- **package0 自愈**: Steam 原生卸载清空 AppIdVec 后, 其它入库游戏一起从库消失;
  周期 `heal_sync` + notify 前 resync, 不依赖用户点「刷新清单」
- **无 key depot 剪枝**: 缺密钥的 DLC 仓不再进入下载面, 避免整包被判加密
- **depot key hook**: 去掉错误的 EConfigStore UserLocal 过滤; 路径匹配对齐 OST
  (`\DecryptionKey` / `/`)
- **request-code**: 多源 HTTP 回退链 (opensteamtool / wudrm / steamrun);
  recv 最多等 12s; 解析允许首尾空白
- **共享 send hook**: token / request-code 共用 `BBuildAndAsyncSendFrame`,
  已挂 hook 只激活 consumer; 去掉硬编码 steamclient SHA
- **库 UX**: MarkAppChange detour 捕获 this; 移除 drain 后通知 UI;
  CDP pipe/ws 分类日志与 reply 总时限
- **安装器**: 固定安装到已验证的 Steam 根目录 (去掉目录选择页);
  多源探测注册表与常见路径, 要求存在 `steam.exe`

## [v0.1.0] - 2026-08-01

首个公测版 (M0–M8 + 发布形态): Steam 内嵌工具箱, 纯 Rust, DLL 劫持加载。

### Added

- **进程进入**: 纯 Rust 双加载器 (`dwmapi.dll` / `xinput1_4.dll`) 劫持加载
  `stbase.dll` (host), 会话追加日志 `steamtools/host.log` (4 MiB 轮转 + 脱敏)
- **配置**: `steamtools.toml` 宿主配置 + `config/lua` 生态兼容 (mlua), 热重载,
  原子落盘
- **商店入库 (catalog_add)**: 商店详情页「入库」按钮 (CDP 注入),
  Catalog provider chain (CustomHttp / Lua / 社区多源) + 集中校验,
  元数据原子落盘 `config/lua/stt_{id}.lua`
- **配置面板 (config_ui)**: Preact + TSX 单文件内嵌包 (~38 KB), 工具开关 /
  Catalog 源 / 日志级别 / Lua 目录, Esc / 遮罩 / 按钮三条关闭路径
- **库 UX (library_ux)**: 受管 App 右键追加「刷新清单 / 移除入库」(保留 Steam 原菜单);
  M4a 真实 steamui detour (RunFrame / FillInAppOverview / BuildCompleteAppOverviewChange),
  移除队列 drain 清 ownership + MarkAppChange, removed_appid 重注入
- **下载清单 (download_kit)**: 为 Steam 下载提供所需数据 — manifest 绑定 (GID/size)、
  depot key、access token、manifest request code (不加速下载, 也不代下载); 均按
  exact SHA + 入口签名门禁可降级 attach, 独立 feature + 运行时开关
- **商店加速 (store_accel)**: DLL 内代理线程, PAC + HTTP CONNECT, 本地 DNS/CDN
  优选 (A/AAAA 缓存 + 候选测速 + 健康冷却), 可选 Clash loopback 回退;
  不装根证书 / 不做 MITM / 不写 Hosts / 不加载 WinDivert, 启停回滚 PAC
- **版本兼容**: 每启动按 SHA-256 匹配 `SteamTools-Patterns` 远端 pattern
  (原子缓存), 远端不可用回退内置样本与 legacy 缓存; 缺 pattern 只禁用该能力
- **自动更新**: 启动时检查 GitHub `/releases/latest` (302 Location 取 tag), 下载
  `checksums.sha256` + 宿主, SHA-256 钉定校验后 rename-swap 进 Steam 根目录,
  重启生效; 崩溃自愈 (`.old` 回滚); `[update]` 可关; 配置页显示更新状态
- **一键安装器**: `SteamTools-Setup-<ver>.exe` (Inno Setup) — 自动检测 Steam 根目录
  (注册表), Steam 运行检测, 按需提权; 卸载器收敛在 `steamtools/` 数据目录,
  卸载时删除文件与数据目录
- **CI 与发布工程**: GitHub Actions CI (fmt / clippy / 串行测试 / release 构建 /
  UI 产物检查); 一键发包脚本 + Release CI 自动发布; Release 资产含
  `checksums.sha256` 供自更新校验

### Changed

- 许可证改为 GPL-3.0-or-later; `Cargo.lock` 入库保证可复现构建
- `store_accel` 从独立 exe 内嵌为 `stbase.dll` 内线程 (无独立 helper)
- 配置面板从 Rust 手写 DOM 迁移为 Preact + TSX 组件化 (M6.10)
- 移除实验代码: native CEF ExecuteJavaScript 注入路径 (CDP 为主路径)
- 宿主产物名 `SteamTools.dll` → `stbase.dll` (模块名中性化, 降低进程枚举指纹);
  发布脚本同步修正

### Fixed

- CEF hook 首拉错过导致入口丢失: hook 安装提前到 init 最前 (`6b4fd95`)
- 商店 -118 静态资源失败边界: 有限 Clash 静态回退 + 同域候选重试
- 发布管线产物名 stale: release 脚本仍拷已不存在的 `SteamTools.dll`
- 安装器静默安装目录为空 (`GetSteamDir` 读未初始化页面值)

### Security

- 日志脱敏: 不记录 key / token / ticket / cookie / 查询参数
- store_accel allowlist 外请求不经过 helper; 不安装根证书
- 自更新校验: 资产 SHA-256 钉定, 拒绝清单缺失/不匹配的下载
