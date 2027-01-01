# SteamTools 安装与启动检查

遇到安装后看不到 SteamTools 入口时，先保留现场。请勿删除、替换或改名任何 DLL。

## 怎么检查

1. 正常启动 Steam，等主窗口显示后再等约一分钟。如果已经打开，直接检查即可。首次检查前不用重装。
2. 解压整个检查包。打开能看到 `tests` 文件夹的目录，在资源管理器地址栏输入 `powershell` 并回车。
3. 在打开的窗口中运行下面的命令。检查只读取正在运行的 Steam 所在目录及本次启动记录，不会重启 Steam、更改文件或上传结果。

```powershell
powershell.exe -NoProfile -File .\tests\verify-install.ps1
```

反馈时只需要脚本输出的几行摘要、使用的安装包版本，以及菜单中是否有 SteamTools。不要发送原始日志、账号、安装路径或配置文件。如果系统禁止运行脚本，请保留错误类型，无需更改系统策略。

## 怎么判断

| 看到的结果 | 含义与下一步 |
| --- | --- |
| `need_one_readable_steam_process` | 没有找到唯一且可读取的 Steam 主进程。确认 Steam 已启动，使用同一 Windows 用户重试。 |
| `saved_slots=1` 或 `2` | 检测到暂存位置有文件或无法读取，先用对应版本的向导核对暂停状态。 |
| 核心文件 `missing` 或 `unreadable` | 检查安装器选择的目录是否与实际启动目录一致，再核对文件是否被移动、被隔离或无法读取。 |
| `ost_data=True` | 发现 OpenSteamTool 主文件、目录或配置。单凭这一项无法判断冲突或本次是否加载了 OST。 |
| `ost_release` 有版本号，或共享文件 `known_ost=True` | 前者表示整组文件符合清单，后者表示单个文件命中清单。请保留原文件，记录安装顺序和版本。 |
| `receipt=absent`、`no_match` 或 `no_table` | 分别表示没有安装记录、未匹配内置正式版、缺少可用版本清单。旧版或本地构建也可能出现这些结果。 |
| `receipt_match=False` | 当前文件与本地安装记录不同。还需排查版本变化、自更新和其他工具替换。 |
| `loader [not_observed]` | 当前进程没有可识别的加载记录。核对目录、日志权限、版本和日志轮转。缺少记录不能单独证明加载失败。 |
| `ok=0` | 加载器已运行，加载宿主失败。保留同一行的 `win_err` 和 `restored`。若也出现 `ok=1`，结合宿主状态判断。 |
| `ok=1` 且 `host_init=failed` | 宿主已载入，初始化失败。当前版本可先检查配置读取情况。 |
| `status=init complete` | 本次宿主初始化完成。如果菜单仍缺失，继续检查界面显示和功能设置。 |
| 只有 `host_init=starting` | 等待后再查。启动阶段、日志级别或轮转都可能影响记录，不能直接判为失败。 |

## 对照指定安装包

如果有和安装包同一次构建生成的可信 `checksums.sha256`，可将它放在解压后的检查包目录中，执行下列命令。请勿用正在排查的安装目录内的文件作为独立基准。

```powershell
powershell.exe -NoProfile -File .\tests\verify-install.ps1 -Checksums .\checksums.sha256
```

三项 `package_match=True` 表示当前磁盘文件与该构建一致。只比较不同版本的清单无法判断安装器是否写错文件。复现时，先记下安装完成页的核验结果，再在启动后做对照，避免将启动后的更新当作安装时写入失败。
