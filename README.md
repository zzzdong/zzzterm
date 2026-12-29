# zzzterm

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)
![Rust Edition](https://img.shields.io/badge/Rust-Edition%202024-orange)
[![Version](https://img.shields.io/badge/version-0.1.2-blue)](https://github.com/zzzdong/zzzterm/releases/tag/v0.1.2)

基于 [Rune](https://github.com/anomalyco/rune) 构建的现代化 SSH 终端，以 [`alacritty_terminal`](https://crates.io/crates/alacritty_terminal) 作为 VT 解析引擎、[`russh`](https://crates.io/crates/russh) 作为纯 Rust SSH 传输层，支持 **SFTP**、**ZMODEM**、**交互式登录 / MFA 二次验证**、**ProxyJump 跳板机**、**`-L`/`-R`/`-D` 端口与动态转发**、**Agent 转发**、**凭据加密库**、**工作区持久化**、**`~/.ssh/config` 导入**、**分屏**、**鼠标选区**、**滚轮回溯**、**全缓冲搜索**、**GBK/GB18030/Big5 等传统编码**与**括号粘贴/多行粘贴确认**。UI 采用 `anomaly-rune-ui` 组件与 Tokyo Night 配色，终端使用 Rune `El::grid` 直接渲染宽字符、emoji 与 256 色内容。

仓库地址：<https://github.com/zzzdong/zzzterm>

## 下载与安装（v0.1.2）

推送 `v0.1.2` 标签后，`.github/workflows/release.yml` 会先复用 CI 完成 lint 与全量测试，再构建并发布 Windows x86_64 便携版：

| 文件 | 说明 |
|---|---|
| `zzzterm-0.1.2-windows-x86_64.zip` | 便携版，含 `zzzterm.exe`、`README.md`、`LICENSE`，解压即用 |
| `zzzterm-0.1.2-windows-x86_64.zip.sha256` | 压缩包 SHA256 校验值 |

下载后用 PowerShell 校验完整性：

```powershell
Get-FileHash .\zzzterm-0.1.2-windows-x86_64.zip -Algorithm SHA256
Get-Content .\zzzterm-0.1.2-windows-x86_64.zip.sha256
```

Linux / macOS 从源码构建（Rust stable，无需额外系统依赖）：

```bash
cargo build --release --locked
./target/release/zzzterm
```

## 功能特性

- **主机与工作区管理**
  - 主机与文件夹持久化到 `~/.config/zzzterm/workspace.conf`（Windows 自动回退 `USERPROFILE/.config` / `APPDATA`），重启后保留。
  - 侧栏文件夹支持**新建、新建子文件夹、重命名、删除**与**拖拽移动/排序**；主机右键可**编辑**（原地更新，保留所属文件夹与连接状态）或删除。
  - 支持从 `~/.ssh/config` 导入主机（`Host` / `HostName` / `User` / `Port` / `IdentityFile` / `ProxyJump`，自动跳过通配符块并按 host+port+user 去重）；设置中可自定义 SSH 配置路径。
  - **快速连接**：侧栏输入 `[user@]host[:port]` 回车即开临时标签（不写入主机列表）。
  - **最近连接排序**（设置开关）与侧栏**已连接数量**显示；侧栏实时搜索过滤；命令面板可搜索主机并执行常用操作。
  - **工作区 JSON 导出**（默认脱敏，可选包含敏感信息）；**known_hosts 可视化管理**（设置中查看/删除条目）、首次连接未知主机密钥**指纹确认**，可选严格拒绝或自动接受。
- **SSH 连接与认证**
  - 支持密码、私钥（含加密私钥 passphrase 提示）、`ssh-agent` / Windows Pageant 认证。
  - 每主机可配置 Keepalive、主机密钥策略（确认 / 严格 / 自动接受）、连接后启动命令、代理与端口转发。
  - **凭据加密库**：勾选记住密码后凭据写入 `secrets.conf`，工作区文件不保存明文密码；Windows 使用 DPAPI 按用户加密（Unix/macOS 暂以 `0600` 文件回退）。
  - 终端内联**交互式登录**：密码或私钥口令留空时直接在终端界面中提示输入（密码不回显，支持 UTF-8 退格、`Ctrl+C` 取消）。
  - **MFA / 2FA / OTP 多阶段认证**：按服务端 `remaining_methods` 顺序与 `partial_success` 状态驱动；支持密码验证通过后追加动态口令、keyboard-interactive 空 prompts banner 轮、OTP 输错原地重试，以及 JumpServer 风格的多轮“密码 → MFA 码”提示。
  - **ProxyJump 跳板机**：支持 `[user@]host[:port]` 跳板配置（含 IPv6），经 `direct-tcpip` 通道 + `connect_stream` 端到端加密连接目标机；支持最多 4 层嵌套跳板，跳板连接在所有克隆会话存活期间自动保活；跳板机支持独立密码/私钥/Agent 认证。
  - **代理与端口转发**：支持带认证的 `socks5://[user:pass@]host:port` / `http://[user:pass@]host:port` 代理；本地端口转发 `-L`（`8080:host:80` 或 `L:bind:port:host:port`）、远程转发 `-R`（`R:[bind:]port:local_host:local_port`）、动态 SOCKS5 代理 `-D`（`D:[bind:]port`）；**Agent 转发**在开启后通过 `auth-agent-req@openssh.com` 将本机 agent 暴露给远端会话。
  - **JumpServer 堡垒机双模式**：既可直连堡垒机地址登录后在交互式资产菜单中用键盘选机，也可配置为 ProxyJump 穿透内网目标。
- **终端与 Tab 管理**
  - `alacritty_terminal` xterm-256color VT 解析，Rune `El::grid` 渲染（宽字符/emoji 使用 pinned cells，保留背景色与文本样式；支持删除线/双下划线/点线/虚线/波浪线装饰与终端 Bell 视觉提示）。
  - **编码**：支持 UTF-8 及 GBK / GB18030 / GB2312 / Big5 / Shift_JIS 等传统编码（`encoding_rs` 流式解码输出并按编码转换输入），设置实时生效。
  - **括号粘贴与多行粘贴确认**：应用启用 DECSET 2004 时粘贴自动包裹 `ESC[200~...ESC[201~`；粘贴多行文本前弹出确认对话框展示预览与行数。
  - **滚轮回溯与滚动条**：滚轮浏览滚动缓冲历史，右侧滚动条可点击/拖动跳转，键盘输入或粘贴时自动回到底部提示符。
  - **鼠标选区**：正向/反向/多行拖拽选区，双击选词、三击选行，拖出上下边缘自动滚动；`Ctrl+Shift+C` 或右键菜单复制；`Ctrl+Shift+A` 全选可见屏幕并高亮。
  - **`Ctrl+F` 终端搜索**：覆盖可见屏幕与整个回滚缓冲，匹配高亮在输出刷新后保持，`Enter` / `Shift+Enter` / 按钮跳转并自动滚动定位。
  - **OSC 8 超链接**：带样式的超链接可用 `Ctrl/Cmd+点击` 在系统浏览器打开（仅允许 `http/https` scheme）。
  - **应用鼠标模式**：vim/tmux 等程序开启鼠标上报（DECSET 1000/1002/1003，SGR 优先）时点击/拖动/滚轮/右中键按下与松开透传给应用，按住 `Shift` 强制使用本地选区/历史滚动。
  - **分屏**：同一 SSH 会话上打开独立 channel 的左右窗格，各自搜索/滚动/选择/粘贴，点击或 `Ctrl+Shift+←/→` 切换焦点；窗格尺寸独立自适应。
  - **本地终端**：支持新建本地 shell 标签页（Windows `cmd`/PowerShell，Unix `$SHELL`）。
  - **会话恢复与重连**：设置开启“启动时恢复上次会话”后自动恢复上次标签顺序、标题、活动标签、本地终端与分屏布局；连接错误/断开时显示带原因的横幅与“重新连接”按钮（重连建立新 SSH 会话并明确提示原滚动历史不保留）。
  - **尺寸自适应**：窗口缩放、侧栏/SFTP 面板开关、字号调整等布局变化自动重算 `cols × lines`，同步调整本地 VT 并通过 `window-change` 同步远端 PTY。
  - 侧栏主机**单击仅选中高亮，双击才建立连接**。
  - Tab 头右键菜单：**重命名标签页**、**复制标签页**（新建独立 SSH 连接）、**复制会话**（在同一 SSH 连接上新建 SSH channel，免重新认证）、关闭标签页、关闭其他标签页。原 Tab 关闭后克隆会话仍可继续使用。
  - **快捷键**：`Ctrl+T` 新建连接、`Ctrl+W` 关闭标签、`Ctrl+K` 命令面板、`Ctrl+,` 设置、`Ctrl+B`/`Ctrl+\` 切换侧栏、`Ctrl+1..9` 切换标签、`Ctrl+F` 查找。
- **终端右键菜单与剪贴板**
  - **全选**（`Ctrl+Shift+A`）：选中当前可见屏幕行并高亮显示。
  - **复制**（`Ctrl+Shift+C`）：将选区（鼠标选区或全选）写入系统剪贴板。
  - **粘贴**（`Ctrl+Shift+V`）：读取剪贴板文本送入活动窗格（只粘贴文本，不自动回车）。
  - 编辑菜单的“清屏”发送 `Ctrl+L` 清屏序列。
- **设置与外观**
  - 主题、密度、界面缩放、侧栏宽度、状态栏、毛玻璃侧栏即时生效并持久化到 `~/.config/zzzterm/settings.conf`。
  - 终端字体族、字号（与网格布局测量同步）、默认前景/背景色随主题与配色实时应用到已打开标签；回滚缓冲行数可实时调整且保留当前屏幕内容；光标闪烁偏好生效。
  - 新连接默认的 Keepalive 与严格主机密钥校验由设置控制，每主机配置可覆盖。
  - 界面缩放通过全局缩放覆盖标题栏、侧栏、弹窗、状态栏与终端网格。
  - SFTP 传输并发上限（1–8，超出排队）、覆盖策略（每次询问 / 直接覆盖 / 跳过）、默认下载目录（可编辑并自动持久化）、已知主机密钥管理；SSH 配置路径、Agent 转发、严格主机密钥默认值与工作区 JSON 导出（脱敏选项）。
- **SFTP 文件管理**（独立子系统通道，不影响终端通道读循环）
  - 同一 SSH 会话上独立的 SFTP subsystem channel 与独立事件循环。
  - 远程目录浏览、面包屑导航、文件选择与多选（Ctrl/Cmd/Shift 点击）、上传 / 下载 / 取消、独立传输队列与进度显示；支持新建远程目录、重命名、**移动到…**、**递归删除目录**、**修改权限（chmod 八进制）**（确认弹窗）。
  - 上传/下载先写临时文件，完成后原子替换目标；取消或失败不会损坏已有同名文件；上传前基于远端 `try_exists` 检测覆盖，未确认时拒绝覆盖。
  - 支持**本地目录递归上传**（自动创建远端父目录）；传输并发上限生效：超出的任务显示“排队中”，按完成/失败/取消依次派发；与 ZMODEM 仍保持双向互斥。
- **ZMODEM 传输**（与 SFTP 在 UI 层互斥）
  - 在 shell 输出流中无阻塞嗅探 `ZRQINIT` / `ZRINIT` 帧头（跨 chunk 保持匹配），shell 通道本身从不因文件传输阻塞。
  - `zmodem2` sans-I/O 状态机运行在独立 Tokio 任务中，终端上方独立卡片显示进度、速度与取消操作。
  - 兼容真实 `lrzsz`（`sz` / `rz`）在 PTY 下的握手收尾行为。
  - 与 SFTP 双向互斥保护：ZMODEM 传输中拒绝 SFTP 上传/下载，SFTP 传输中拦截 ZMODEM 启动并自动暂停嗅探。
- **触发器（自动响应/通知）**
  - 终端输出正则匹配后可自动发送文本/回车并弹出通知（引擎已内置；管理界面在后续路线图中）。

## 架构设计

严格分离三层，UI 线程从不执行异步 I/O 或 `.await`：

```text
┌─────────────────────────────────────────────────────────────┐
│ UI 层 (Rune / anomaly-rune-ui)                               │
│ src/ui/*  +  src/model/*.rs                                  │
│ El::grid 渲染 GridRow · 键盘/鼠标/右键/布局事件 → channel 命令 │
└───────────────┬───────────────────────────▲─────────────────┘
                │ TransportCommand           │ TransportEvent / Waker
┌───────────────▼───────────────────────────┴─────────────────┐
│ Transport 层 (Tokio 多线程 runtime，独立后台线程)              │
│ src/transport.rs                                             │
│ russh 会话与认证 · shell channel · 独立 SFTP loop · ZMODEM 嗅探│
└───────────────┬─────────────────────────────────────────────┘
                │ SSH shell 字节流 (Output) / 键盘回写 (Input)
┌───────────────▼─────────────────────────────────────────────┐
│ VT 层 (alacritty_terminal)                                   │
│ src/vt.rs                                                    │
│ Term 字节解析 → renderable_content() → Rune GridRow           │
└─────────────────────────────────────────────────────────────┘
```

### 目录结构

| 路径 | 说明 |
|---|---|
| `src/main.rs` / `src/lib.rs` | 程序入口与库导出 |
| `src/transport.rs` | `russh` 连接、多阶段交互认证、ProxyJump 隧道、代理、端口转发、channel 克隆、shell 与 SFTP 循环 |
| `src/vt.rs` | `alacritty_terminal::Term` 封装：渲染、滚轮回溯、全缓冲搜索与高亮、鼠标选区 |
| `src/zmodem.rs` | ZMODEM 帧嗅探与 `zmodem2` sans-I/O 收发引擎任务 |
| `src/model/` | 按职责拆分的应用模型：`hosts.rs`（主机/文件夹）、`settings.rs`、`form.rs`、`dialogs.rs`、`sftp.rs`、`terminal.rs`、`app.rs`（`AppState` 迁移与 `pump`） |
| `src/store.rs` | 跨平台配置目录与主机/文件夹工作区持久化（`workspace.conf`） |
| `src/ssh_config.rs` | `~/.ssh/config` 导入解析器 |
| `src/secrets.rs` | 主机凭据库（Windows DPAPI 加密 / Unix `0600` 回退），工作区脱敏 |
| `src/known_hosts.rs` | known_hosts 校验/记录与指纹格式、Ask 待确认结果、条目列表与删除 |
| `src/local_shell.rs` | 本地 shell 进程桥接（Windows `cmd`/PowerShell、Unix `$SHELL`） |
| `src/trigger.rs` | 触发器/宏/脚本数据结构与正则匹配引擎 |
| `src/ui/` | `shell.rs`（主窗口/侧栏/Tab/终端/SFTP/状态栏）、`new_conn.rs`（连接编辑弹窗）、`settings.rs`（设置弹窗）、`prompt.rs`（名称输入弹窗）、`confirm.rs`（覆盖/删除/主机密钥确认弹窗）、`known_hosts.rs`（known_hosts 管理弹窗）、`keys.rs`（按键编码） |
| `src/theme.rs` | Tokyo Night 调色板、密度与字号指标 |
| `src/headless.rs` | 无头 CPU PNG 渲染与 element tree 导出工具 |
| `examples/grid_bench.rs` | 200×60 `El::grid` 混合 ASCII / 宽字符 / pinned 场景帧耗时基准 |
| `scripts/` | Docker/Podman 隔离测试 sshd 镜像与启动脚本（提供真实 PTY / SFTP / lrzsz） |
| `docs/roadmap.md` | 项目定位、差距矩阵、架构重构方向与分阶段路线图 |
| `docs/ui.md` | 界面布局规格 |

## 构建与运行

### 环境要求

- **Rust 工具链**：Edition 2024（`resolver = "3"`）。已在 `rustc 1.101.0` stable 上通过格式、Clippy、构建与测试验证；建议使用 1.101.0 或更新的 stable 工具链。
- **依赖拉取**：所有 Rune 相关 crate 固定在同一 git rev（`fe9b5cfd5409a32d66958d3ecad4645197ae2c75`），`anomaly-rune-ui` 固定为 `c173ff532bf40f114d5deabdd90ddb261b7c2934`，无 `[patch.crates-io]` 覆盖。首次构建需联网拉取这些 git 依赖。
- **Linux 图形运行库**：正常窗口运行需要系统具备常规 Wayland/X11、字体渲染与 GPU 后端运行库；无显示环境下可用无头测试与 CPU PNG 渲染进行完整验证。

### 克隆与运行

```bash
git clone https://github.com/zzzdong/zzzterm.git
cd zzzterm
cargo run --release
```

仅做快速类型检查或离线构建（依赖已拉取后）：

```bash
cargo check --offline
cargo build --release --offline
```

### Windows 发行包与 CI

`.github/workflows/ci.yml` 在推送 `develop`/`main`、`v*` 标签、PR 与手动触发时执行 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、Windows 离线单元测试/无头 UI 测试，以及 Linux Debian sshd 容器 + 宿主 Rust 测试的真实端到端验证（`scripts/sshd.Dockerfile` + `scripts/with-test-sshd.sh`）。

`build-windows` 作业通过 `cargo build --release --locked` 生成便携发行包 `zzzterm-<version>-windows-x86_64.zip`（含 `zzzterm.exe`、`README.md`、`LICENSE`）与 `.sha256` 校验文件，并作为 workflow artifact 上传；推送 `v*` 标签时自动发布到 GitHub Release。

0.1.2 仅提供 Windows x86_64 便携包；Linux/macOS 可按上文从源码构建，暂不提供对应发行包与安装包签名。

## 使用指南

### 基本操作

- **侧栏主机**：单击选中高亮，双击发起 SSH 连接；右键可连接/编辑/断开/删除。
- **文件夹**：侧栏顶部文件夹按钮新建文件夹；文件夹右键可重命名、新建子文件夹、删除；拖拽可移动/排序。
- **新建连接**：`Ctrl+T` 或左侧栏/Tab 栏的 `+`。密码留空会在终端内交互提示；在“高级选项”面板可填写 `ProxyJump`、代理、本地端口转发、启动命令与 Keepalive/主机密钥策略。
- **导入 SSH 配置**：菜单“文件 → 导入 SSH 配置主机…”或命令面板（`Ctrl+K`）执行“从 SSH 配置导入主机”；默认 `~/.ssh/config`，可在设置 → SSH 中自定义路径。
- **Tab 头右键**：`重命名标签页`、`复制标签页`（新开独立连接）、`复制会话`（当前 SSH 连接上新开 channel）、关闭/关闭其他。
- **终端右键**：`全选`（含高亮）、`复制`（支持鼠标选区与全选）、`粘贴`、`取消选择`。
- **终端鼠标**：拖拽选择文本（双击选词、三击选行、可拖到边缘自动滚动），`Ctrl+Shift+C` 复制；滚轮滚动回滚历史，右侧滚动条可点击/拖动跳转。
- **快速连接**：侧栏“快速连接 user@host[:port]”输入框回车即连接（不保存主机）。
- **标签重命名**：Tab 头右键“重命名标签页”或新建标签后编辑标题；标题随会话恢复保存。
- **断线重连**：错误/断开横幅显示原因并点击“重新连接”（菜单“连接”/命令面板亦可）。

### 常用快捷键

| 快捷键 | 功能 |
|---|---|
| `Ctrl+T` | 打开新建连接窗口 |
| `Ctrl+W` | 关闭当前标签页 |
| `Ctrl+K` | 打开命令面板（搜索主机、执行操作） |
| `Ctrl+,` | 打开设置窗口 |
| `Ctrl+B` / `Ctrl+\` | 切换侧栏显示 |
| `Ctrl+1` … `Ctrl+9` | 切换到对应序号的标签页 |
| `Ctrl+F` | 终端查找（全量回滚缓冲；`Enter` 下一个、`Shift+Enter` 上一个、`Esc` 关闭） |
| `Ctrl+Shift+←/→` | 切换分屏焦点 |
| `Ctrl+Shift+A` | 终端全选（选中可见屏幕并高亮） |
| `Ctrl+Shift+C` | 复制终端选区到剪贴板 |
| `Ctrl+Shift+V` | 从剪贴板粘贴到终端 |

### 配置文件位置

- 工作区（主机与文件夹）：`~/.config/zzzterm/workspace.conf`（不保存明文凭据）
- 会话恢复数据：`~/.config/zzzterm/session.conf`
- 凭据库：`~/.config/zzzterm/secrets.conf`（Windows DPAPI 加密；Unix 0600）
- 已知主机密钥管理：设置 → SSH → “管理 known_hosts…”，文件 `~/.config/zzzterm/known_hosts`（可用 `ZZZTERM_KNOWN_HOSTS` 覆盖）
- 工作区 JSON 导出：`~/.config/zzzterm/workspace-export.json`
- 应用设置：`~/.config/zzzterm/settings.conf`
- 可用 `ZZZTERM_CONFIG_DIR` 环境变量重定向配置目录。Windows 未设置 `HOME` 时回退 `USERPROFILE/.config/zzzterm` 或 `APPDATA/zzzterm`。

### ZMODEM 使用方式

1. **下载（远端 `sz`）**：在远端 shell 执行 `sz <file>`，终端自动识别 `ZRQINIT` 并弹出 ZMODEM 传输卡片自动接收，文件保存到默认下载目录（默认 `~/Downloads`，可在设置 → 传输中修改；与 SFTP 默认下载目录一致）。
2. **上传（远端 `rz`）**：在远端 shell 执行 `rz`，识别 `ZRINIT` 后卡片进入待发送状态，在输入框填入本地文件路径点击“发送文件”即可。
3. 传输过程中 SFTP 面板的上传/下载按钮自动禁用（互斥保护）。

## 测试与基准

项目测试以无头 CPU 渲染 PNG + element tree 断言 + 真实 OpenSSH/lrzsz 端到端验证为主。测试生成的截图与元素树保存在 `target/ui-verification/`。

### 运行全量测试

`tests/` 中的 `ssh_e2e`、`sftp_e2e`、`zmodem_e2e`、`interactive_auth_e2e`、`context_menu_resize_e2e` 需要连接真实 `sshd`（默认 `127.0.0.1:12222`）与 `lrzsz`（自动适配 Debian 的 `sz`/`rz` 或 Arch 的 `lrzsz-sz`/`lrzsz-rz`）。**仅支持通过 docker/podman 容器运行 sshd、在宿主运行 Rust 测试**（CI 也采用此方式，无需 `unshare` 权限，并可复用 Cargo 缓存）：

```bash
# docker 或 podman 均可；with-test-sshd.sh 会自动探测可用的容器引擎，
# 镜像不存在时自动构建
ZZZTERM_TEST_SSH_DOCKER=1 ./scripts/with-test-sshd.sh cargo test --locked
```

`scripts/sshd.Dockerfile` 是基于 `debian:bookworm-slim` 的轻量镜像，只装 `openssh-server`、`lrzsz`、`openssl`、`procps`（不含 Rust 工具链），为容器 `root` 设置测试密码 `zzzterm-test-pw` 并提供自生成 root 属主主机密钥；`scripts/with-test-sshd.sh` 把宿主生成的公钥 `authorized_keys` 只读挂载进容器，把 SFTP/ZMODEM 测试夹具根目录 `/tmp/zzzterm-sftp-e2e`、`/tmp/zzzterm-zm-e2e` 读写挂载进容器（测试以进程 PID 建子目录避免并行冲突），把容器 `12222` 映射到宿主 `127.0.0.1:12222`，导出 `ZZZTERM_TEST_SSH_*` 后执行测试命令，结束自动停掉容器。可用 `ZZZTERM_TEST_SSH_IMAGE` 覆盖镜像名；若本机只有 `podman`，脚本会自动使用 `podman` 启动容器，无需安装 `docker`。

所有测试共用 `tests/common/mod.rs` 中的驱动与隔离辅助：自动隔离每个测试进程的配置目录与 `known_hosts`（防止宿主已有主机密钥记录导致误拒），并统一解析 `ZZZTERM_TEST_SSH_HOST`/`PORT`/`USER`/`PASSWORD`/`KEY`/`ENCRYPTED_KEY` 等环境变量。

其中 `mfa_jump_e2e.rs` 和 `ui_headless.rs` 使用内存 `russh::server` 或无头离线 Tab，不依赖外部 `sshd`，可单独直接运行；`usability_headless.rs` 覆盖持久化、文件夹弹窗、滚轮/搜索/鼠标选区与剪贴板复制（在 Windows 与 Linux 上均可运行）：

```bash
cargo test --release --offline --test mfa_jump_e2e
cargo test --release --offline --test ui_headless
cargo test --release --offline --test usability_headless
```

### `El::grid` 性能基准

200×60 网格下对比纯 ASCII 与混合 ASCII + CJK/emoji pinned cells 的帧构建耗时（CPU view + layout + paint build）：

```bash
cargo run --release --example grid_bench
```

在开发环境中实测 60 行全量滚动平均约 `1.6–2.7 ms`、P95 约 `2.6–4.7 ms`（纯 CPU view + layout + paint build，不含 GPU 光栅化），远低于 60 FPS 的 `16.67 ms` 帧预算，pinned cells 数量增加也未出现性能悬崖。

## 已知限制与后续计划

详细路线图、对标差距矩阵与架构重构方向见 [`docs/roadmap.md`](docs/roadmap.md)。当前主要限制：

- **X11 转发与转发状态面板**：`-L`/`-R`/`-D`、Agent 转发与代理认证已支持；X11 转发与独立转发状态面板尚未提供。
- **光标形状**：受 Rune `El::grid` 能力限制，目前仅渲染块状光标；线/下划线光标偏好会被保存，计划在后续补齐。
- **自动重连**：当前为一次性“重新连接”按钮/命令（明确提示建立新会话），自动重试策略与重连后保留旧滚动缓冲尚未实现。
- **SFTP 进阶操作**：已支持新建目录/重命名/移动/目录递归删除/修改权限（chmod）/多选/覆盖策略/并发排队/本地目录递归上传；拖拽上传下载、本地/远端双栏浏览器、远端目录递归下载、断点续传/失败重试、内置编辑保存与远端过滤/书签计划在后续补齐。
- **应用鼠标模式**：支持左/右/中键按下与松开、滚轮与 SGR/X10 编码及左键拖动透传；更多厂商私有鼠标模式计划在后续补齐。
- **触发器管理界面**：触发器引擎与单元测试已内置，但设置/管理 UI 与持久化尚未提供。
- **键位与编码**：快捷键页面为只读；终端支持 UTF-8 与 GBK/GB18030/Big5/Shift_JIS 等 legacy 编码（通过 `encoding_rs`），设置实时生效。
- **凭据存储**：工作区文件不再保存密码/口令；勾选“保存密码到本机凭据库”的主机凭据写入 `secrets.conf`，Windows 使用 DPAPI 按用户加密，Unix/macOS 暂以 `0600` 权限文件作为回退（后续接入系统密钥链）；JSON 导出默认脱敏。

## 许可证

本项目基于 [MIT License](LICENSE) 开源。

Copyright (c) 2026 zzzdong <kuwater@163.com>
