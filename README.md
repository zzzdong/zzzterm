# zzzterm

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)
![Rust Edition](https://img.shields.io/badge/Rust-Edition%202024-orange)

基于 [Rune](https://github.com/anomalyco/rune) 构建的现代化 SSH 终端，以 [`alacritty_terminal`](https://crates.io/crates/alacritty_terminal) 作为 VT 解析引擎、[`russh`](https://crates.io/crates/russh) 作为纯 Rust SSH 传输层，支持 **SFTP**、**ZMODEM**、**交互式登录 / MFA 二次验证** 与 **ProxyJump 跳板机**。UI 采用 `anomaly-rune-ui` 组件与 Tokyo Night 配色，终端使用 Rune `El::grid` 直接渲染宽字符、emoji 与 256 色内容。

仓库地址：<https://github.com/zzzdong/zzzterm>

## 功能特性

- **SSH 连接与认证**
  - 支持密码、私钥（含加密私钥 passphrase 提示）、`ssh-agent` 认证。
  - 终端内联**交互式登录**：密码或私钥口令留空时直接在终端界面中提示输入（密码不回显，支持 UTF-8 退格、`Ctrl+C` 取消）。
  - **MFA / 2FA / OTP 多阶段认证**：按服务端 `remaining_methods` 顺序与 `partial_success` 状态驱动；支持密码验证通过后追加动态口令、keyboard-interactive 空 prompts banner 轮、OTP 输错原地重试，以及 JumpServer 风格的多轮“密码 → MFA 码”提示。
  - **ProxyJump 跳板机**：支持 `[user@]host[:port]` 跳板配置（含 IPv6），经 `direct-tcpip` 通道 + `connect_stream` 端到端加密连接目标机；支持最多 4 层嵌套跳板，跳板连接在所有克隆会话存活期间自动保活。
  - **JumpServer 堡垒机双模式**：既可直连堡垒机地址登录后在交互式资产菜单中用键盘选机，也可配置为 ProxyJump 穿透内网目标。
- **终端与 Tab 管理**
  - `alacritty_terminal` xterm-256color VT 解析，Rune `El::grid` 渲染（宽字符/emoji 使用 pinned cells，保留背景色与文本样式）。
  - **尺寸自适应**：窗口缩放、侧栏/SFTP 面板开关等布局变化自动重算 `cols × lines`，同步调整本地 VT 并通过 `window-change` 同步远端 PTY。
  - 侧栏主机**单击仅选中高亮，双击才建立连接**。
  - Tab 头右键菜单：**复制标签页**（新建独立 SSH 连接）、**复制会话**（在同一 SSH 连接上新建 SSH channel，免重新认证）、关闭标签页、关闭其他标签页。原 Tab 关闭后克隆会话仍可继续使用。
- **终端右键菜单与剪贴板**
  - **全选**（`Ctrl+Shift+A`）：选中当前可见屏幕行并高亮显示。
  - **复制**（`Ctrl+Shift+C`）：将选区文本写入系统剪贴板。
  - **粘贴**（`Ctrl+Shift+V`）：读取剪贴板文本送入 shell（只粘贴文本，不自动回车）。
- **SFTP 文件管理**（独立子系统通道，不影响终端通道读循环）
  - 同一 SSH 会话上独立的 SFTP subsystem channel 与独立事件循环。
  - 远程目录浏览、面包屑导航、文件选择、上传 / 下载 / 取消、独立传输队列与进度显示。
- **ZMODEM 传输**（与 SFTP 在 UI 层互斥）
  - 在 shell 输出流中无阻塞嗅探 `ZRQINIT` / `ZRINIT` 帧头（跨 chunk 保持匹配），shell 通道本身从不因文件传输阻塞。
  - `zmodem2` sans-I/O 状态机运行在独立 Tokio 任务中，终端上方独立卡片显示进度、速度与取消操作。
  - 兼容真实 `lrzsz`（`sz` / `rz`）在 PTY 下的握手收尾行为。
  - 与 SFTP 双向互斥保护：ZMODEM 传输中拒绝 SFTP 上传/下载，SFTP 传输中拦截 ZMODEM 启动并自动暂停嗅探。

## 架构设计

严格分离三层，UI 线程从不执行异步 I/O 或 `.await`：

```text
┌─────────────────────────────────────────────────────────────┐
│ UI 层 (Rune / anomaly-rune-ui)                               │
│ src/ui/*  +  src/model.rs                                    │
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
| `src/transport.rs` | `russh` 连接、多阶段交互认证、ProxyJump 隧道、channel 克隆、shell 与 SFTP 循环 |
| `src/vt.rs` | `alacritty_terminal::Term` 封装，转换为 Rune `GridRow`（含宽字符 pinned 与选区高亮） |
| `src/zmodem.rs` | ZMODEM 帧嗅探与 `zmodem2` sans-I/O 收发引擎任务 |
| `src/model.rs` | `AppState`、`TabState`、SFTP/传输/ZMODEM 状态与纯状态转移逻辑 |
| `src/ui/` | `shell.rs`（主窗口/侧栏/Tab/终端/SFTP/状态栏）、`new_conn.rs`（新建连接弹窗）、`settings.rs`（设置弹窗）、`keys.rs`（按键编码） |
| `src/theme.rs` | Tokyo Night 调色板、密度与字号指标 |
| `src/headless.rs` | 无头 CPU PNG 渲染与 element tree 导出工具 |
| `examples/grid_bench.rs` | 200×60 `El::grid` 混合 ASCII / 宽字符 / pinned 场景帧耗时基准 |
| `scripts/` | 本地隔离测试 sshd 启动脚本（user + mount namespace 提供真实 PTY） |

## 构建与运行

### 环境要求

- **Rust 工具链**：Edition 2024（`resolver = "3"`）。开发验证使用 `rustc 1.103.0-nightly`，建议使用较新的 stable 或 nightly 工具链（Rune 固定 git rev 可能需要较新编译器特性）。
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

## 使用指南

### 基本操作

- **侧栏主机**：单击选中高亮，双击发起 SSH 连接。
- **新建连接**：`Ctrl+T` 或左侧栏/Tab 栏的 `+`。密码留空会在终端内交互提示；在“高级选项”面板可填写跳板机 `ProxyJump`（`[user@]host[:port]`）与跳板机密码（留空则交互输入）。
- **Tab 头右键**：`复制标签页`（新开独立连接）、`复制会话`（当前 SSH 连接上新开 channel）、关闭/关闭其他。
- **终端右键**：`全选`（含高亮）、`复制`、`粘贴`、`取消选择`。

### 常用快捷键

| 快捷键 | 功能 |
|---|---|
| `Ctrl+T` | 打开新建连接窗口 |
| `Ctrl+W` | 关闭当前标签页 |
| `Ctrl+K` | 打开命令面板（搜索主机、执行操作） |
| `Ctrl+,` | 打开设置窗口 |
| `Ctrl+B` / `Ctrl+\` | 切换侧栏显示 |
| `Ctrl+1` … `Ctrl+9` | 切换到对应序号的标签页 |
| `Ctrl+Shift+A` | 终端全选（选中可见屏幕并高亮） |
| `Ctrl+Shift+C` | 复制终端选区到剪贴板 |
| `Ctrl+Shift+V` | 从剪贴板粘贴到终端 |

### ZMODEM 使用方式

1. **下载（远端 `sz`）**：在远端 shell 执行 `sz <file>`，终端自动识别 `ZRQINIT` 并弹出 ZMODEM 传输卡片自动接收，文件保存到默认下载目录 `~/Downloads`（基于 `HOME` 环境变量解析；与 SFTP 默认下载目录一致）。
2. **上传（远端 `rz`）**：在远端 shell 执行 `rz`，识别 `ZRINIT` 后卡片进入待发送状态，在输入框填入本地文件路径点击“发送文件”即可。
3. 传输过程中 SFTP 面板的上传/下载按钮自动禁用（互斥保护）。

## 测试与基准

项目测试以无头 CPU 渲染 PNG + element tree 断言 + 真实 OpenSSH/lrzsz 端到端验证为主。测试生成的截图与元素树保存在 `target/ui-verification/`。

### 运行全量测试

`tests/` 中的 `ssh_e2e`、`sftp_e2e`、`zmodem_e2e`、`interactive_auth_e2e`、`context_menu_resize_e2e` 需要连接真实 `sshd`（默认 `127.0.0.1:12222`）与 `/usr/bin/lrzsz-*`。项目提供了自动脚本：

```bash
./scripts/with-test-sshd.sh cargo test --release --offline
```

`scripts/with-test-sshd.sh` 会在用户 + 挂载命名空间内挂载独立 `devpts`、绑定自定义 `passwd`/`group`/`shadow`（默认测试密码 `zzzterm-test-pw`）并启动测试专用 `sshd`，测试结束自动退出清理。前置要求：
- 系统已安装 OpenSSH server（`sshd`）、`ssh-keygen`、`openssl`、`python3` 与 `lrzsz`（`sz`/`rz`）。
- 当前环境允许 `unshare` 创建 user/mount namespace（无沙箱限制的本机 Linux 可直接运行）。
- 若本机 `12222` 端口已有可连接的测试 `sshd`，脚本会直接复用。

其中 `mfa_jump_e2e.rs` 和 `ui_headless.rs` 使用内存 `russh::server` 或无头离线 Tab，不依赖外部 `sshd`，可单独直接运行：

```bash
cargo test --release --offline --test mfa_jump_e2e
cargo test --release --offline --test ui_headless
```

### `El::grid` 性能基准

200×60 网格下对比纯 ASCII 与混合 ASCII + CJK/emoji pinned cells 的帧构建耗时（CPU view + layout + paint build）：

```bash
cargo run --release --example grid_bench
```

在开发环境中实测 60 行全量滚动平均约 `1.6–2.7 ms`、P95 约 `2.6–4.7 ms`（纯 CPU view + layout + paint build，不含 GPU 光栅化），远低于 60 FPS 的 `16.67 ms` 帧预算，pinned cells 数量增加也未出现性能悬崖。

## 已知限制与后续计划

- **主机密钥校验**：当前 `check_server_key` 默认接受服务端公钥（方便测试与首次接入），尚未实现 `known_hosts` 持久化与指纹确认流程；新建连接表单中的相关勾选框目前仅为 UI 状态。
- **高级选项转发字段**：新建连接高级面板中的 `代理 (SOCKS5/HTTP)` 与 `本地端口转发` 输入框目前仅保留在表单状态，尚未接入 transport 层转发逻辑（跳板机 ProxyJump 已完整接入）。代理功能实现后计划优先补齐 SOCKS5/HTTP CONNECT。
- **ProxyJump 跳板机自身配置认证**：表单中跳板机配置密码用于密码认证，留空时可交互输入密码或 OTP；暂不支持为跳板机单独指定私钥文件（若跳板机有交互式 MFA 仍可正常完成）。
- **终端全选范围**：右键“全选”当前针对可见屏幕行，尚未包含 `alacritty_terminal` 的回滚缓冲历史。

## 许可证

本项目基于 [MIT License](LICENSE) 开源。

Copyright (c) 2026 zzzdong <kuwater@163.com>
