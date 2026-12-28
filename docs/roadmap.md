# zzzterm 项目路线图与目标（2026-12-27 重规划）

## 0. 定位与结论

**定位**：轻量、跨平台、本地优先的纯 Rust SSH 工作台 —— 功能上对齐 Tabby / Termius / WindTerm 的日常高频能力，架构上保持 Rune UI + 模型状态 + Tokio 传输 + alacritty_terminal VT 的清晰分层；不做云同步优先的重型 IDE，也不做插件运行时。

**当前阶段判断**：核心连接与传输链路（SSH/MFA/ProxyJump/代理/端口转发/SFTP/ZMODEM/known_hosts）已经完整；本轮把“工作区持久化、连接编辑、文件夹管理、终端鼠标选择/滚轮回溯/全历史搜索、分屏输入路由、设置真实生效”等阻断日常使用的缺口补齐。下一阶段的重点从“能不能连”转向“**长时间用是否顺手、数据是否可靠、功能是否成体系**”。

---

## 1. 当前基线（已实现并验证）

### SSH 与认证
- 密码、私钥（含加密私钥口令交互）、`ssh-agent` 认证。
- 终端内联多阶段交互认证：`remaining_methods` / `partial_success` 驱动，支持密码 → 动态口令、keyboard-interactive 多轮/空 prompts banner/OTP 重试、JumpServer 风格密码 → MFA。
- ProxyJump 跳板（最多 4 层，`direct-tcpip` + `connect_stream`）；SOCKS5 / HTTP CONNECT 代理；本地端口转发 `-L`。
- 每主机：Keepalive、严格/自动接受主机密钥、连接后启动命令、代理、跳板机、端口转发。
- known_hosts 持久化，首次接受/不匹配/严格拒绝均有明确提示。

### 工作区与主机管理（本轮新增/修复）
- 主机与文件夹持久化到 `~/.config/zzzterm/workspace.conf`（跨平台目录解析：`HOME` / `USERPROFILE` / `APPDATA`）。
- 连接编辑真正原地更新（保留 id、所属文件夹、连接状态、打开标签关联），不再错误新增主机。
- 文件夹：新建、新建子文件夹、重命名、删除、拖拽移动/排序；对话框输入、回车确认、Esc 取消，全部持久化。
- 导入 `~/.ssh/config`（`Host` / `HostName` / `User` / `Port` / `IdentityFile` / `ProxyJump`，忽略通配符/`Match` 块，按 host+port+user 去重）。
- 侧栏搜索过滤、最近/收藏种子数据仅作为首次启动的演示数据（首次保存后被工作区文件取代）。

### 终端与分屏
- `alacritty_terminal` xterm-256color，宽字符/emoji pinned cells、256 色、粗体/斜体/下划线。
- 滚轮回溯滚动（历史区；输入/粘贴自动回到底部）。
- 鼠标拖拽选区（正反向、多行、跨行），`Ctrl+Shift+C` / 右键复制；`Ctrl+Shift+A` 全选；`Ctrl+Shift+V` 粘贴。
- `Ctrl+F` 全量搜索（可见屏幕 + 整个回滚缓冲），匹配高亮（当前匹配与其余匹配不同色）、`Enter` / `Shift+Enter` / 上下按钮跳转、自动滚动定位、`Esc` 关闭；输出变化时刷新匹配但不大幅跳动视图。
- 分屏：右窗格为同一 SSH 会话上的独立 channel；左右各自自适应尺寸、各自搜索/滚动/选择/粘贴；`Ctrl+Shift+←/→` 或点击切换焦点；修复了右窗格键盘输入此前错发到左窗格的问题。
- 本地终端（Windows `cmd`/PowerShell，Unix `$SHELL`）。
- 触发器引擎（正则匹配自动发送/通知），命令面板可执行常用操作。
- 搜索浮层此前未设置定位（被布局到窗口外），本轮修复为窗口右上角固定浮层。

### 文件传输
- SFTP 独立子系统 channel：目录浏览、面包屑、上传/下载队列、进度/速度/ETA、取消、失败 toast。
- ZMODEM 无阻塞嗅探与独立引擎任务，接收/发送与 SFTP 双向互斥。
- 默认下载目录跨平台解析（`HOME`/`USERPROFILE` → `Downloads`，回退临时目录）。

### 设置与外观（本轮补齐生效范围）
- 主题 / 密度 / 界面缩放 / 侧栏宽度 / 状态栏 / 毛玻璃侧栏即时生效。
- 终端字体、字号（与网格布局/测量同步）、默认前景/背景色随主题与配色实时应用到已打开终端。
- 回滚缓冲行数实时调整且保留当前屏幕内容（`Grid::update_history`）。
- 光标闪烁偏好生效（块状光标；样式偏好在 Rune 网格限制下保存备用）。
- 新连接默认 Keepalive / 严格主机密钥校验受设置控制；每主机配置可覆盖。
- 配置持久化到 `~/.config/zzzterm/settings.conf`。

### 验证现状
- 单元测试 47 项通过（`cargo test --locked --lib`，覆盖 P0/P1 新增逻辑）。
- 无头 UI 测试 7 项通过（`cargo test --locked --test ui_headless`，含光标位置/闪烁与中英文混排 CPU PNG 验证）；MFA/ProxyJump 内存服务端端到端 4 项通过（`mfa_jump_e2e`）。
- 可用性无头测试 7 项通过（`usability_headless`，含 P0 交互与 P1 快速连接/重连横幅/确认弹窗/滚动条/设置分区截图）。
- Linux CI 通过 `scripts/sshd.Dockerfile` 启动轻量 Debian `sshd` 容器，在宿主侧运行 `ZZZTERM_TEST_SSH_DOCKER=1 ./scripts/with-test-sshd.sh cargo test --locked`，覆盖依赖真实 `sshd` / `lrzsz` 的全部 e2e 测试。

---

## 2. 与同类产品的差距矩阵

| 能力域 | 同类产品基线（Tabby / Termius / WindTerm） | zzzterm 现状 | 优先级 |
|---|---|---|---|
| 主机管理 | 分组、标签、编辑、导入导出、搜索、最近连接 | 分组/编辑/搜索/持久化/`~/.ssh/config` 导入已完成；缺导出、标签、快速连接 | P1/P2 |
| 终端核心 | 选区/复制粘贴、滚轮回滚、搜索（全缓冲）、超链接、鼠标上报、括号粘贴 | 选区/双击选词/三击选行/滚动条/全缓冲搜索/OSC 8 超链接/应用鼠标上报已完成；缺括号粘贴策略设置 | P2 |
| 会话管理 | 多标签、分屏、会话恢复、断线重连、重命名、多窗口 | 多标签/二分屏/会话恢复/手动重连/标签重命名/快速连接已完成；缺自动重连策略与多窗口 | P2 |
| SFTP | 浏览/上传下载/队列、新建/重命名/删除/权限、覆盖策略、拖拽 | 浏览/上传下载/队列/互斥/新建目录/重命名/删除/多选/覆盖策略/并发排队完成；缺递归删除、移动、拖拽、权限 | P2 |
| SSH 高级 | 密钥管理/生成、Agent 转发、`-R`/`-D`、X11 | 密码/密钥/Agent 认证、ProxyJump、代理、`-L` 完成；缺密钥 UI、Agent 转发、`-R`/`-D` | P2 |
| 设置 | 字体/配色/光标样式/快捷键/每主机覆盖 | 主题/字体/字号/配色/回滚/闪烁/全局 UI 缩放/SSH 配置路径/导出脱敏生效；光标形状受 Rune 网格限制，快捷键只读，缺每主机覆盖 | P2 |
| 效率 | 命令面板、快捷片段/宏、触发器 UI、翻译/编码 | 命令面板、触发器引擎、本地终端完成；缺触发器管理 UI、片段/宏 UI、编码转换 | P2/P3 |
| 稳定性与发布 | 单实例、自动更新、崩溃恢复、i18n、CI 矩阵 | 缺单实例、会话/崩溃恢复、更新机制、Linux 打包与签名 | P2/P3 |

---

## 3. 架构原则与重构方向

1. **严格四层**：UI（Rune 元素/事件）→ Model（纯状态迁移，无 `.await`）→ Transport（Tokio 线程，SSH/SFTP/ZMODEM）→ VT（`alacritty_terminal`）。跨层只用 channel 与纯数据结构；UI 线程从不阻塞等待网络。
2. **持久化边界**：`store.rs` 统一配置目录、工作区与转义格式；模型只调用 `persist_workspace()`，不直接散落文件 I/O。设置文件与 known_hosts 复用同一配置目录解析。
3. **窗格抽象**：`TabState` 通过 `focused_term()/focused_term_mut()`、`TermHandle` 方法暴露单窗格操作；分屏相关操作（输入、复制、搜索、滚动、尺寸）统一走活动窗格，后续扩展为任意布局树时只需替换窗格集合。
4. **终端外观由模型派生**：`SettingsState` 提供 `terminal_font_size/terminal_cell_w/terminal_cell_h`，布局测量与 `El::grid` 使用同一组数值；`TermAppearance` 一次性下发字体/颜色/搜索高亮/回滚行数，避免参数膨胀与状态不一致。
5. **模型拆分（已完成）**：原 `src/model.rs`（5600+ 行）已拆为 `src/model/{mod,hosts,terminal,sftp,settings,form,dialogs,app}.rs`，`zzzterm::model::*` 公开路径保持兼容；`app.rs` 存放 `AppState` 迁移与测试，后续新功能应新增/落入对应子模块。
6. **测试分层**：纯逻辑单测（store/vt/model/ssh_config/trigger）、无头 UI + CPU PNG/元素树（ui_headless、usability_headless）、Linux 真实 sshd/lrzsz 端到端（`scripts/with-test-sshd.sh`）。新功能至少配一项单测或 UI 测试，界面改动补截图检查。

---

## 4. 分阶段路线图

### P0（本轮，2026-12-27 已完成）
- [x] 工作区持久化（主机/文件夹/ID 计数/转义格式/跨平台目录）与加载失败回退种子数据。
- [x] 主机编辑原地更新；文件夹新建/重命名/子文件夹/删除对话框与持久化。
- [x] `~/.ssh/config` 导入（命令面板 / 文件菜单）。
- [x] 终端：滚轮回溯、输入回底、全缓冲搜索+高亮+跳转、鼠标拖拽选区+复制。
- [x] 分屏：活动窗格路由、独立尺寸测量、搜索/滚动/复制按焦点分发。
- [x] 搜索浮层定位修复；设置项（字体/字号/配色/回滚行数/闪烁/默认严格校验与 Keepalive/启动命令）真正生效。
- [x] 文档、路线图与 3 组无头测试/截图。

### P1（已完成，2026-12-27 第二轮）
- [x] **会话恢复与重连**：`session.conf` 保存标签顺序、标题、本地/SSH 来源、活动标签与分屏标记；`restore_session` 开启时启动恢复（主机重连、本地终端重新拉起、分屏在连接建立后自动补开）；断线/错误横幅显示原因与“重新连接”按钮，重连建立新会话并明确提示原滚动历史不保留。
- [x] **标签与会话体验**：标签右键“重命名标签页”（弹窗）；`HostEntry.last_used` 记录最近连接时间，设置中可选“侧栏按最近连接排序”；侧栏显示已连接数量；侧栏快速连接输入框（支持 `[user@]host[:port]`，不落地主机）。
- [x] **SFTP 文件操作**：新建目录、重命名、删除（确认弹窗）、多选（Ctrl/Cmd/Shift 点击，下载/删除作用于全部选中项）、覆盖策略（每次询问/直接覆盖/跳过，下载按本地存在、上传按当前目录已知条目判断）、传输队列与并发上限（Queued→Running 调度，完成/失败/取消后自动派发下一个）。
- [x] **终端交互补齐**：双击选词（Semantic）、三击选行（Lines）、拖出上下边缘逐行自动滚动、右侧滚动条指示与点击/拖动跳转、OSC 8 超链接样式与 Ctrl/Cmd+点击用系统浏览器打开、应用鼠标模式（DECSET 1000/1002/1003，SGR 优先 + X10 回退）透传点击/拖动/滚轮并支持 Shift 强制走本地选区/历史。
- [x] **模型拆分重构**：`src/model.rs` 拆为 `src/model/{mod,hosts,terminal,sftp,settings,form,dialogs,app}.rs`，`zzzterm::model::*` 公开路径保持兼容，全部现有与新增测试通过。
- [x] **设置补完**：快捷键表补全；SSH 配置路径可配置；工作区 JSON 导出（默认脱敏、可选包含敏感信息）；界面缩放改为全局 `cx.zoom`，覆盖标题栏/侧栏/弹窗/状态栏/终端全部控件与网格。

### P2（下一阶段：能力深度）
- 密钥管理：列出/生成 ed25519 密钥、导入密钥、known_hosts 可视化管理（查看/删除条目）。
- SSH 转发与高级：`-R`/`-D` 转发配置与状态展示、Agent 转发（若 russh 能力与安全模型允许）、跳板机独立密钥/Agent 认证。
- SFTP 进阶：递归删除/移动、拖拽上传下载、多文件覆盖队列统一确认、基于远端元数据的上传覆盖检测。
- 终端外观与输入：Rune 网格支持后实现线/下划线光标形状；每主机字体/配色覆盖；终端内链接与搜索快捷键可配置。
- 会话体验：断线自动重连策略设置、恢复会话时保留旧滚动历史提示/快照、多窗口/单实例、崩溃恢复与配置迁移。
- 触发器/片段/宏管理界面（当前引擎已具备逻辑，缺 UI 与持久化）。

### P3（生态与发布）
- 加密同步/备份（本地优先，可选 WebDAV/对象存储），端到端加密。
- 主题包/配色导入、i18n、Linux 打包（deb/rpm/AppImage）、Windows 安装包与签名、自动更新。
- 性能与大规模工作区（上千主机虚拟列表、超大回滚搜索优化）。

---

## 5. 本轮改动清单（2026-12-27）

| 文件 | 变更 |
|---|---|
| `src/store.rs`（新） | 跨平台配置目录、Workspace 文本格式读写与字段转义、单元测试 |
| `src/ssh_config.rs`（新） | `~/.ssh/config` 解析与单元测试 |
| `src/vt.rs` | 回滚滚动/定位、全缓冲搜索、搜索高亮、鼠标选区渲染、`TermAppearance`、动态回滚行数、单测 |
| `src/model.rs` | 主机新字段与编辑、文件夹提示与持久化、导入 SSH 配置、活动窗格路由、搜索/选区/滚动 API、外观实时同步、默认设置联动、单测 |
| `src/transport.rs` | `SshTarget` 启动命令透传、跨平台默认下载目录 |
| `src/ui/mod.rs` | 命令面板新增命令、搜索浮层定位与键盘操作、活动窗格输入、提示弹窗挂载 |
| `src/ui/shell.rs` | 侧栏文件夹按钮/菜单、终端网格尺寸与闪烁、滚轮/拖拽选区、分屏焦点与布局测量、菜单清屏/分屏/查找 |
| `src/ui/settings.rs` | 字体/字号/回滚实时应用、准确的功能说明与当前下载目录 |
| `src/ui/new_conn.rs` | 编辑模式标题 |
| `src/ui/prompt.rs`（新） | 文件夹名称单行弹窗 |
| `tests/usability_headless.rs`（新） | 文件夹弹窗、滚轮+搜索浮层+跳转、鼠标选区+复制快捷键；输出 PNG 便于目视检查 |

---

## 6. 风险与技术债

- **Rune 网格限制**：`El::grid` 当前只提供块状 caret，光标形状偏好仅保存；若需线/下划线光标要在上层叠加绘制或等待 Rune 能力。
- **拖拽命中语义**：`on_drag` 只接收按下目标自身的处理器，父容器无法自动接管从子元素开始的拖拽；本轮在 grid 自身挂载拖拽处理器解决，后续其它可拖拽子元素需注意同一规则。
- **`model.rs` 拆分已完成**：现分为 `src/model/{mod,hosts,terminal,sftp,settings,form,dialogs,app}.rs`；`app.rs` 仍包含 `AppState` 迁移与测试（~3.8k 行），后续新增功能应直接落到对应子模块/新子模块，避免回流成单体。
- **Linux 端到端验证**：Windows 环境无法运行依赖真实 sshd/lrzsz 的 e2e 测试；Linux CI 使用 `scripts/sshd.Dockerfile` 构建轻量 Debian sshd 容器（不含 Rust 工具链），宿主侧设置 `ZZZTERM_TEST_SSH_DOCKER=1` 后运行 `./scripts/with-test-sshd.sh cargo test --locked` 覆盖全部测试目标（避免 GH runner 禁止 `unshare` 的问题，并复用 `rust-cache`），Windows CI 运行 lib + mfa_jump + 无头 UI 测试。
- **敏感信息存储**：工作区、会话文件与设置当前以明文保存在用户配置目录；Unix 下配置目录与凭据/known_hosts 文件权限收紧为 `0700`/`0600`，Windows 下依赖用户目录 ACL；JSON 导出默认脱敏，后续考虑系统密钥链/加密存储。

---

## 7. P1 实现补充（2026-12-27 第二轮）

| 模块 | 变更 |
|---|---|
| `src/model/{mod,hosts,settings,form,dialogs,sftp,terminal,app}.rs` | 从原 `model.rs` 拆分；新增会话恢复/重连、最近排序、快速连接、标签重命名、SFTP 队列/覆盖/操作、滚动条/鼠标/Hyperlink 模型 API、设置新字段与导出 |
| `src/store.rs` | `session.conf` 读写、`HostEntry.last_used` 持久化、工作区 JSON 导出（脱敏/包含密钥） |
| `src/transport.rs` | SFTP `Mkdir/Rename/Remove` 命令与 `OperationOk` 事件；测试会话句柄 |
| `src/vt.rs` | 双击词/三击行选区、选区模式、OSC 8 超链接样式与查询、鼠标上报模式检测与 SGR/X10 编码、直接设置显示偏移 |
| `src/ui/shell.rs` | 连接横幅+重连按钮、滚动条叠加与点击/拖动、拖拽自动滚动、Shift 覆盖鼠标模式、Ctrl 点击超链接、侧栏计数/快速连接/排序、标签重命名菜单、SFTP 多选/工具栏/右键菜单、Queued 状态显示 |
| `src/ui/confirm.rs`（新） | 删除/覆盖确认弹窗 |
| `src/ui/settings.rs` | 恢复会话/最近排序/导出脱敏/导出按钮、SSH 配置路径、覆盖策略、并发 1–8 选项 |
| `src/ui/mod.rs` | 全局 `cx.zoom(ui_scale)`；确认弹窗挂载与快捷键屏蔽；命令面板新增导出/重连 |
| `tests/*` | 新增 15 项模型/终端测试、4 项无头 UI 测试；e2e 配置目录清理避免会话恢复污染复用运行 |
