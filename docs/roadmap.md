# zzzterm 项目路线图与目标（2026-12-29 更新）

## 0. 定位与结论

**定位**：轻量、跨平台、本地优先的纯 Rust SSH 工作台 —— 功能上对齐 Tabby / Termius / WindTerm 的日常高频能力，架构上保持 Rune UI + 模型状态 + Tokio 传输 + alacritty_terminal VT 的清晰分层；不做云同步优先的重型 IDE，也不做插件运行时。

**当前阶段判断**：核心连接链路（SSH/MFA/ProxyJump/转发/代理/SFTP/ZMODEM/known_hosts）与工作区/终端/设置体验已完整；2026-12-29 的 P0 轮次补齐了安全凭据库、known_hosts 管理、主机指纹确认、`-R`/`-D`/Agent 转发、代理认证、跳板独立认证、传统编码、括号粘贴与 SFTP 目录/权限能力。下一阶段重点：SFTP 双栏/拖拽与远端目录下载、密钥管理 UI、日志审计、会话自动重连与效率工具管理界面。

---

## 1. 当前基线（已实现并验证）

### SSH 与认证
- 密码、私钥（含加密私钥口令交互）、`ssh-agent` / Windows Pageant 认证。
- 终端内联多阶段交互认证：`remaining_methods` / `partial_success` 驱动，支持密码 → 动态口令、keyboard-interactive 多轮/空 prompts banner/OTP 重试、JumpServer 风格密码 → MFA。
- ProxyJump 跳板（最多 4 层，`direct-tcpip` + `connect_stream`），跳板机支持独立密码/私钥口令/Agent 认证；导入 SSH 配置时复用 `IdentityFile`。
- 代理：`socks5://`（含 RFC 1929 用户名/密码认证）与 `http://`（含 Basic 认证），支持 `user:pass@host:port`。
- 端口转发：`-L` 本地转发（支持自定义绑定地址）、`-R` 远程转发（`tcpip_forward` + 处理服务器打开的 forwarded-tcpip 通道）、`-D` 动态本地 SOCKS5 代理；规格支持传统 `8080:host:80` 及 `L:`/`R:`/`D:` 前缀。
- Agent 转发：设置开启后在 shell 通道请求 `auth-agent-req@openssh.com`，处理远端 `auth-agent@openssh.com` 通道并桥接本机 agent（Unix `SSH_AUTH_SOCK` / Windows Pageant）。
- 每主机：Keepalive、主机密钥策略（自动接受 / 询问确认 / 严格拒绝）、连接后启动命令、代理、跳板机、端口转发。
- known_hosts 持久化，支持查看/删除条目；未知主机密钥默认弹窗展示指纹，确认后写入并重连。

### 凭据安全
- 工作区文件不再写入明文密码/口令；每个主机通过 `persist_secrets` 决定是否进入本机凭据库 `secrets.conf`。
- Windows 使用 DPAPI（`CryptProtectData`/`CryptUnprotectData`）按当前用户加密；Unix/macOS 暂以 `0600` 私有文件作为回退（待接入系统密钥链）。
- 工作区 JSON 导出默认脱敏，`persist_secrets=false` 的主机即使选择“包含敏感信息”也不会导出。

### 工作区与主机管理
- 主机与文件夹持久化到 `~/.config/zzzterm/workspace.conf`，配置目录/文件权限收紧；损坏的文件夹父指针环会在加载时清理。
- 连接编辑原地更新（保留 id、文件夹、连接状态、打开标签关联），支持 `accept_unknown_host` / `strict_host_key` 三态策略。
- 文件夹新建/子文件夹/重命名/删除/拖拽移动排序；`~/.ssh/config` 导入（跳过通配符/Match，按 host+port+user 去重）；侧栏搜索、最近连接排序、快速连接、工作区 JSON 导出。
- 设置变更在下一帧自动持久化，窗口关闭不丢设置；默认下载目录可在设置中编辑；设置数值加载带边界校验。

### 终端与分屏
- `alacritty_terminal` xterm-256color，宽字符/emoji pinned cells、256 色、粗体/斜体/下划线、删除线/双下划线/点线/虚线/波浪线装饰。
- 终端编码：UTF-8 及 GBK/GB18030/GB2312/Big5/Shift_JIS 等 `encoding_rs` 编码（输出流式解码、输入按编码转换），设置实时生效。
- 滚轮回溯、鼠标拖拽选区、双击选词、三击选行、全选、复制粘贴；**括号粘贴（DECSET 2004）+ 多行粘贴确认弹窗**；应用鼠标模式透传（SGR/X10，右/中键按下与松开按键一致）；终端 Bell 视觉闪烁提示。
- `Ctrl+F` 全缓冲搜索（可见屏幕 + 回滚历史），匹配高亮在输出刷新后保持正确，当前标签切换时清理旧标签搜索状态。
- 分屏：右侧为同一 SSH 连接上的独立 channel，左右各自搜索/滚动/选择/粘贴/ZMODEM 配置与事件路由；`Ctrl+Shift+←/→` 或点击切换焦点。
- 本地终端（Windows `cmd`/PowerShell，Unix `$SHELL`）；OSC 8 超链接仅允许 `http(s)` scheme 打开；命令面板；触发器引擎（逻辑就绪，管理 UI 待补）。

### 文件传输
- SFTP 独立子系统 channel：目录浏览、面包屑、上传/下载队列、进度/速度/ETA、取消、失败 toast。
- 安全写入：下载/上传均先写临时文件，成功后原子替换目标；取消/失败不破坏已有本地/远端文件。
- 远端覆盖检测：上传前经 `try_exists` 检查，未确认覆盖则拒绝；列表响应带请求路径，忽略过期目录结果。
- 操作：新建目录、重命名、移动（路径规范化、拒绝控制字符）、删除（目录递归删除）、修改权限（chmod 八进制）、多选、覆盖策略、并发排队、本地目录递归上传（自动创建远端父目录）。
- ZMODEM 无阻塞嗅探与独立引擎任务，与 SFTP 双向互斥；默认下载目录跨平台解析。

### 设置与外观
- 主题 / 密度 / 界面缩放 / 侧栏宽度 / 状态栏 / 毛玻璃侧栏即时生效并持久化。
- 终端字体、字号、默认前景/背景色、回滚行数、光标闪烁、编码实时应用到已打开标签。
- 新连接默认 Keepalive / 严格主机密钥 / Agent 转发由设置控制；每主机可覆盖。
- 已知主机密钥管理弹窗；设置分区：通用/外观/终端/SSH/传输/快捷键/关于。

### 验证现状
- 离线测试：`lib` 100 项 + `mfa_jump_e2e` 4 项 + `ui_headless` 8 项 + `usability_headless` 7 项，全部通过。
- `cargo fmt --all -- --check` 与 `cargo clippy --all-targets --offline -- -D warnings` 干净。
- Linux CI 通过 `scripts/sshd.Dockerfile` 启动轻量 Debian `sshd` 容器，在宿主侧运行 `ZZZTERM_TEST_SSH_DOCKER=1 ./scripts/with-test-sshd.sh cargo test --locked`，覆盖依赖真实 `sshd` / `lrzsz` 的全部 e2e 测试。

---

## 2. 与同类产品的差距矩阵

| 能力域 | 同类产品基线（Tabby / Termius / WindTerm / SecureCRT / PuTTY） | zzzterm 现状 | 优先级 |
|---|---|---|---|
| 主机管理 | 分组、标签、编辑、导入导出、搜索、最近连接、批量操作 | 分组/编辑/导入导出/搜索/最近排序/快速连接已完成；缺标签、批量连接、上千主机虚拟列表 | P2 |
| 终端核心 | 选区/复制粘贴、滚轮回滚、搜索、超链接、鼠标上报、括号粘贴、编码、光标形状 | 选区/搜索/超链接/鼠标/括号粘贴+多行确认/legacy 编码/装饰/响铃已完成；缺 DECSCUSR 光标形状渲染、大缓冲搜索优化、关键词高亮 | P2 |
| 会话管理 | 多标签、分屏、会话恢复、断线重连、重命名、多窗口、同步输入 | 多标签/二分屏/会话恢复/手动重连/ZMODEM 分屏路由已完成；缺自动重连退避、多窗口/单实例、多会话同步输入 | P2 |
| SFTP | 双栏本地/远端、拖拽、递归上传下载、权限、编辑、断点续传、书签 | 队列/覆盖确认/远端覆盖检测/递归删除/本地目录递归上传/移动/chmod 已完成；缺本地双栏、拖拽、远端目录递归下载、断点续传/重试、内置编辑、过滤/书签 | P2 |
| SSH 高级 | 密钥管理/生成、FIDO2/PKCS#11、Agent 转发、`-R`/`-D`、X11、转发状态面板 | 密钥/Agent 认证、ProxyJump、代理认证、`-L`/`-R`/`-D`、Agent 转发、跳板独立认证已完成；缺密钥管理 UI、X11、FIDO2/证书、转发状态面板 | P2 |
| 安全与审计 | 系统密钥链/主密码、known_hosts 管理、指纹确认、会话日志/审计 | 凭据库（Windows DPAPI；Unix 0600 回退）、known_hosts 管理、Ask 指纹确认、日志脱敏导出已完成；缺 Unix 原生密钥链、主密码、自动会话日志/审计、安全密钥/证书 | P2 |
| 设置 | 字体/配色/光标/快捷键/每主机覆盖/编码 | 主题/字体/字号/配色/回滚/闪烁/UI 缩放/编码/下载目录/自动持久化生效；缺每主机外观覆盖、快捷键可配置 | P2 |
| 效率 | 命令面板、触发器/片段/宏管理、日志、翻译 | 命令面板、触发器引擎、本地终端、编码转换完成；缺触发器/片段/宏管理 UI 与持久化、日志落盘、翻译/高亮 | P2/P3 |
| 稳定性与发布 | 单实例、自动更新、崩溃恢复、i18n、CI 矩阵、打包签名 | 缺单实例、崩溃恢复、更新机制、i18n、Linux/macOS 打包与签名 | P3 |

---

## 3. 架构原则与重构方向

1. **严格四层**：UI（Rune 元素/事件）→ Model（纯状态迁移，无 `.await`）→ Transport（Tokio 线程，SSH/SFTP/ZMODEM）→ VT（`alacritty_terminal`）。跨层只用 channel 与纯数据结构；UI 线程从不阻塞等待网络。
2. **持久化边界**：`store.rs` 统一配置目录、工作区/会话转义格式与私有文件写入；`secrets.rs` 独占凭据库；模型只调用 `persist_workspace()`，不直接散落文件 I/O。设置文件与 known_hosts 复用同一配置目录解析。
3. **窗格抽象**：`TabState` 通过 `focused_term()/focused_term_mut()`、`session_for_pane()`、`TermHandle` 方法暴露单窗格操作；分屏相关操作统一走活动窗格，后续扩展任意布局树时替换窗格集合。
4. **终端外观由模型派生**：`SettingsState` 提供 `terminal_font_size/terminal_cell_w/terminal_cell_h`，`TermAppearance` 一次性下发字体/颜色/搜索高亮/回滚行数/编码；`VtTerm` 负责流式编码解码与装饰渲染。
5. **模型拆分**：`src/model/{mod,hosts,terminal,sftp,settings,form,dialogs,app}.rs`，`zzzterm::model::*` 公开路径保持兼容；新功能应直接落到对应子模块，避免 `app.rs` 继续膨胀。
6. **测试分层**：纯逻辑单测（store/vt/model/ssh_config/trigger/secrets/transport）、无头 UI + CPU PNG/元素树（ui_headless、usability_headless）、Linux 真实 sshd/lrzsz 端到端（`scripts/with-test-sshd.sh`）。新功能至少配一项单测或 UI 测试。

---

## 4. 分阶段路线图

### P0/P1（2026-12-27 已完成）
- [x] 工作区持久化、主机编辑/文件夹、`~/.ssh/config` 导入、终端选择/搜索、分屏、设置生效。
- [x] 会话恢复/重连、标签重命名、最近排序、快速连接、SFTP 队列/新建/重命名/删除/覆盖策略、超链接/鼠标上报、全局缩放、导出脱敏。

### P0 补全（2026-12-29 已完成）
- [x] 凭据库（Windows DPAPI 加密，Unix 0600 回退）+ 工作区永不保存明文凭据。
- [x] known_hosts 管理 UI（查看/删除）与默认首次连接指纹确认（Ask 策略），严格/自动接受可选。
- [x] `-R`/`-D`/Agent 转发；代理用户名密码认证（SOCKS5/HTTP Basic）；跳板机独立私钥/Agent 认证。
- [x] GBK/GB18030/Big5/Shift_JIS 编码；括号粘贴 + 多行粘贴确认；样式装饰（删除线/双下划线/波浪线等）；Bell 视觉提示；右/中键鼠标松开修复。
- [x] SFTP 临时文件原子替换、远端覆盖检测、目录递归删除、本地目录递归上传、移动、chmod。
- [x] 设置边界校验、自动持久化、默认下载目录可编辑。

### P2（下一阶段：能力深度）
- 密钥管理：列出/生成 ed25519 密钥、导入密钥与 PuTTY `.ppk`、FIDO2/智能卡/证书、转发状态面板。
- SSH 高级：X11 转发、跳板机链多跳配置 UI、socks5h 等代理扩展。
- SFTP 进阶：本地/远端双栏浏览器、拖拽上传下载、远端目录递归下载、断点续传/失败重试、多文件覆盖统一确认、内置编辑保存、远端过滤/书签。
- 终端外观与输入：Rune 网格支持后实现线/下划线光标形状；每主机字体/配色覆盖；快捷键与 keymap 可配置；大回滚搜索性能优化；关键词高亮。
- 会话体验：断线自动重连退避、恢复会话保留旧输出快照提示、多窗口/单实例、多会话同步输入、崩溃恢复与配置迁移。
- 运维效率：会话日志落盘（时间戳/ANSI 清理/脱敏/旋转）、触发器/片段/宏管理界面与持久化。
- 安全：Unix/macOS 系统密钥链、主密码保护凭据库、自动日志审计。

### P3（生态与发布）
- 加密同步/备份（本地优先，可选 WebDAV/对象存储），端到端加密。
- 主题包/配色导入、i18n、Linux 打包（deb/rpm/AppImage）、Windows 安装包与签名、自动更新。
- 性能与大规模工作区（上千主机虚拟列表、超大回滚搜索优化）。

---

## 5. 风险与技术债

- **Rune 网格限制**：`El::grid` 当前只提供块状 caret；DECSCUSR 的线/下划线光标偏好已保存但无法直接绘制，需上层叠加或等待 Rune 能力。
- **凭据库平台差异**：Windows 走 DPAPI；Unix/macOS 仍为 `0600` 私有文件回退，尚未接入系统密钥链或主密码。
- **SFTP 剩余缺口**：尚无本地双栏浏览/拖拽、远端目录递归下载、断点续传与内置编辑；上传覆盖确认基于 `try_exists`（单次检查，竞态时以拒绝覆盖为准）。
- **`model/app.rs` 体量**：已超过 5k 行，后续新功能应优先落入独立子模块；`app.rs` 中测试占比大。
- **Linux 端到端验证**：Windows 本地无法运行依赖真实 sshd/lrzsz 的 e2e 测试；Linux CI 使用 Docker/Podman 容器 + 宿主 Rust 测试（`ZZZTERM_TEST_SSH_DOCKER=1 ./scripts/with-test-sshd.sh cargo test --locked`），Windows CI 运行 lib + mfa_jump + 无头 UI 测试。
- **敏感信息存储**：工作区/会话文件不保存凭据；凭据库 Windows 为 DPAPI 密文（`secrets.conf`），Unix 为 0600 明文回退；JSON 导出默认脱敏。

---

## 6. 近期实现补充（2026-12-29）

| 模块 | 变更 |
|---|---|
| `src/secrets.rs`（新） | 主机凭据库：Windows DPAPI 保护、Unix 0600 回退、按 `persist_secrets` 过滤、脱敏应用 |
| `src/known_hosts.rs` | Ask 策略返回待确认、指纹确认记录、条目列表/删除 API、IPv6 括号规范化 |
| `src/transport.rs` | `-L`/`-R`/`-D` 规格解析与转发实现、Agent 转发通道、代理认证、SFTP 原子替换/递归删除/覆盖检测/chmod、SOCKS5 请求解析 |
| `src/model/{hosts,form,store,settings,app}.rs` | 主机密钥三态策略、跳板独立认证、凭据库持久化、设置自动落盘、多行粘贴确认、SFTP 移动/权限/目录上传、分屏 ZMODEM 路由、多标签主机聚合 |
| `src/vt.rs` | legacy 编码流式转码、样式装饰、Bell、括号粘贴模式查询、搜索高亮刷新修复 |
| `src/ui/*` | known_hosts 管理弹窗、主机密钥确认、编码/严格校验/Agent 转发说明、新连接表单字段 |
| `tests/*` | 新增编码/转发/代理/known_hosts/凭据库/粘贴确认/装饰/SFTP 等回归测试；离线测试总数 119 |
