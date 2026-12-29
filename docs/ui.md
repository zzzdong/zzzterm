# zzzterm 布局规格 v0.1

## 0. 全局约定

- **框架**：Rune + `anomaly-rune-ui`（Alpha，git pin）。所有 Rune crate 同 URL 同 rev。
- **窗口 chrome**：自绘标题栏，高 36px；左侧 app icon + 标题，右侧最小化/最大化/关闭；关闭按钮 hover 变红。
- **主题 token**：深色为默认。`bg=#1a1b26`、`bg-dark=#16161e`、`bg-panel=#1f2335`、`bg-hover=#292e42`、`bg-active=#2f3549`、`border=#3b4261`、`text=#c0caf5`、`text-muted=#565f89`、`accent=#7aa2f7`、`success=#9ece6a`、`warning=#e0af68`、`error=#f7768e`、`cyan=#7dcfff`、`magenta=#bb9af7`。
- **字体**：UI 用系统无衬线；终端用等宽栈 `JetBrains Mono / Fira Code / Cascadia Code / SF Mono / Menlo / Consolas`。
- **密度**：默认“宽松”，对应 `anomaly-rune-ui::DensityProfile::Workspace`；紧凑/标准/宽松切换 `DensityProfile`。
- **动效**：弹出层用 `anomaly-rune-ui` 的 `SWIFT/SNAP/MENU` 弹簧；Reduce Motion 下退化为 0.15s fade。按压 `tactile_press` 0.97。
- **组件来源**：优先复用 `SettingsRow`、`SettingsSection`、`Segmented`、`StatusPill`、`EmptyState`、`Callout`、`ConfirmButton`、`ActionMenu`、`CommandPalette`、`ModalPanel`、`ToastHost`、`Picker`、`CopyButton`、`field_error`。终端网格用 Rune `El::grid`，不要用逐行 text 拼。

---

## 1. 主窗口 `MainWindow`

### 1.1 区域树

```
MainWindow (El::column, 100vh)
├── TopBar (height 36, bg-dark, border-bottom)
│   ├── Left
│   │   ├── AppIcon "▚" (accent)
│   │   ├── AppName "zzzterm" (600)
│   │   └── MenuBar: [文件, 编辑, 视图, 连接, 帮助]  (ActionMenu 触发器)
│   └── Right
│       └── WindowControls: [最小化, 最大化, 关闭]
├── Workspace (flex 1, row, min-height 0)
│   ├── Sidebar (width 220, border-right)
│   │   ├── SidebarHeader: "连接" + 新建按钮(+)
│   │   ├── SearchInput (placeholder "搜索主机…")
│   │   ├── Section "收藏"
│   │   │   └── HostItem[]
│   │   └── Section "最近会话"
│   │       └── HostItem[]
│   ├── TerminalArea (flex 1, column, min-width 0)
│   │   ├── TabBar (height 34, bg-dark, border-bottom)
│   │   │   ├── Tab[] (dot + title + close)
│   │   │   ├── NewTabButton (+)
│   │   │   └── TabsRight: [SFTP 开关, 分屏]
│   │   └── TerminalBody (flex 1, padding 8/12)
│   │       └── El::grid (终端渲染)
│   └── SftpPanel (width 280, border-left, 可折叠)
│       ├── SftpHeader: "SFTP" + 关闭
│       ├── Breadcrumb: home / user / logs
│       ├── Toolbar: [上传, 下载, 刷新]
│       ├── FileList: FileItem[]
│       └── TransferQueue
│           └── TransferItem[] (name, progress, speed, eta)
└── StatusBar (height 24, bg-dark, border-top)
    ├── Left: [连接状态, user@host, 尺寸, 编码, SSH版本]
    └── Right: [ZMODEM 状态, SFTP 传输计数]
```

### 1.2 组件规格

| 组件 | 字段 | 说明 |
|---|---|---|
| `HostItem` | `status: Connected \| Disconnected \| Connecting`、`icon`、`name`、`meta`、`active: bool` | 左侧 2px 高亮条表示 active；status 点连接时绿色带 glow |
| `Tab` | `status`、`title`、`active`、`closable` | active 时底部 2px accent 下划线；connecting 时 dot 脉冲 |
| `TerminalBody` | `grid: El::grid`、`term: alacritty_terminal::Term` | 只重绘变化行；输入回写 shell 通道 |
| `FileItem` | `kind: Dir \| File`、`name`、`meta` | 目录后缀 `/`；meta 显示大小或日期 |
| `TransferItem` | `name`、`progress: 0..1`、`speed`、`eta` | 进度条 accent→cyan 渐变 |
| `StatusBar` | `connection`、`host`、`cols×rows`、`encoding`、`sshVersion`、`zmodemState`、`sftpCount` | 只读；由状态派生 |

### 1.3 状态模型

```rust
struct MainState {
    hosts: Vec<HostEntry>,
    host_filter: String,
    tabs: Vec<TabState>,
    active_tab: TabId,
    sftp: SftpState,
    transfers: Vec<TransferState>,
    status: StatusState,
    theme: ThemeMode,        // Light | Dark | System
    density: DensityProfile, // Compact | Standard | Workspace
}

struct TabState {
    id: TabId,
    title: String,
    conn: ConnectionStatus,  // Disconnected | Connecting | Connected | Error
    term: TermHandle,        // alacritty_terminal::Term
    split: bool,
}

struct SftpState {
    open: bool,
    cwd: Vec<String>,        // breadcrumb 路径段
    files: Vec<FileEntry>,
    selected: Option<usize>,
}

enum ConnectionStatus { Disconnected, Connecting, Connected, Error(String) }
enum ZmodemState { Idle, Offering, Transferring { name, progress }, Finishing, Error(String) }
```

### 1.4 事件

| 事件 | 触发 | 动作 |
|---|---|---|
| `host.select(id)` | 单击 HostItem | 仅选中该主机（高亮显示，不发起连接、不打开 tab） |
| `host.connect(id)` | 双击 HostItem | 发起 SSH 连接并在新 tab 中打开 |
| `host.new()` | 点击 SidebarHeader 的 + | 打开 `NewConnectionWindow` |
| `host.filter(q)` | 搜索框输入 | 过滤 hosts |
| `tab.select(id)` | 点击 Tab | 切换 active_tab |
| `tab.close(id)` | 点击 Tab × | 关闭连接，若为最后一个则显示 EmptyState |
| `tab.new()` | 点击 + | 打开 `NewConnectionWindow` |
| `tab.toggle_sftp()` | 点击 TabsRight "SFTP" | 切换 SftpPanel 显示 |
| `terminal.input(bytes)` | 键盘输入 | 写入 shell 通道 |
| `terminal.resize(cols, rows)` | 窗口/分屏变化 | 发送 PTY resize |
| `sftp.upload()` / `sftp.download()` | 工具栏 | 入队传输 |
| `sftp.refresh()` | 工具栏 | 重新列目录 |
| `transfer.cancel(id)` | 队列项 | 取消传输 |
| `zmodem.detect(stream)` | 终端字节流嗅探 | 切 ZmodemState，弹进度 |
| `menu.open(item)` | 顶栏菜单 | 打开 ActionMenu |

### 1.5 键盘与焦点

- `⌘K` / `Ctrl+K`：打开 CommandPalette，可跳转主机、切换主题/密度、打开设置。
- `⌘T`：新建连接；`⌘W`：关闭当前 tab；`⌘,`：打开设置。
- `⌘B` / `⌘\`：切换侧栏；`⌘1..9`：切 tab。
- Tab 焦点环只在键盘导航时显示；终端区域获得焦点时，所有键直通 PTY，除 `⌘` 组合键。
- 终端用 `Cx::keyboard_focus_only`，鼠标点击不闪焦点环，Tab 始终绘制。

---

## 2. 新建连接窗口 `NewConnectionWindow`

### 2.1 区域树

```
NewConnectionWindow (ModalPanel, width 520)
├── TitleBar: "＋ 新建连接" + 关闭
├── Body (padding 20/24, column, gap 16)
│   ├── Section "连接信息"
│   │   ├── Field 连接名称 (text, 默认空)
│   │   ├── Row: Field 主机 (flex 1) + Field 端口 (narrow 90)
│   │   └── Field 用户名 (text)
│   ├── Section "认证方式"
│   │   ├── AuthTabs: [密码, 私钥, SSH Agent] (Segmented)
│   │   ├── 密码模式: Field 密码 (password) + Checkbox "保存密码到本机凭据库（加密）"
│   │   ├── 私钥模式: KeyRow (路径输入 + 浏览按钮) + Field 口令 (password, 可选)
│   │   └── Agent 模式: 提示文本 "使用 ssh-agent 中的密钥"
│   └── Section "高级选项"
│       ├── AdvancedToggle (▸ 高级选项)
│       └── AdvancedPanel (默认折叠)
│           ├── Field 跳板机 (ProxyJump) / 跳板机密码 / 跳板机私钥路径与口令
│           ├── Field 代理 (socks5/http，支持 user:pass@)
│           ├── Field 端口转发 (-L/-R/-D，多条用 ; 分隔)
│           ├── Checkbox 保持连接 (Keepalive 30s)
│           ├── Checkbox 首次连接自动接受主机密钥（不询问）
│           ├── Checkbox 严格校验主机密钥（拒绝未知主机）
│           └── Field 启动命令
└── Footer (border-top)
    ├── Left: Button "测试连接" + TestStatus
    └── Right: [取消] [仅保存] [保存并连接(primary)]
```

### 2.2 表单模型

```rust
struct NewConnectionForm {
    name: String,
    host: String,
    port: u16,               // 默认 22
    username: String,
    auth: AuthMethod,        // Password | PrivateKey | Agent
    password: String,
    save_to_keychain: bool,
    key_path: String,
    key_passphrase: String,
    advanced_open: bool,
    proxy: String,
    jump_spec: String,
    jump_password: String,
    jump_key_path: String,
    jump_key_passphrase: String,
    port_forward: String,
    keepalive: bool,
    accept_unknown_host: bool,
    strict_host_key: bool,
    startup_command: String,
    test_status: TestStatus, // Idle | Testing | Ok | Failed(String)
}

enum AuthMethod { Password, PrivateKey, Agent }
enum TestStatus { Idle, Testing, Ok, Failed(String) }
```

### 2.3 事件与校验

| 事件 | 动作 |
|---|---|
| `auth.select(method)` | 切换认证面板，保留已填值 |
| `advanced.toggle()` | 展开/折叠 AdvancedPanel |
| `test.click()` | 校验必填（host、port、username、认证字段），置 Testing，发起一次短连接测试 |
| `save.click()` | 校验后写入 `hosts`，不连接 |
| `save_and_connect.click()` | 校验后写入 `hosts` 并打开新 Tab 发起连接 |
| `cancel.click()` | 关闭窗口，丢弃未保存内容（若已修改，`ConfirmButton` 二次确认） |

**校验规则**：`host` 非空；`port` 1–65535；`username` 非空；`Password` 模式密码可留空（连接时终端内交互输入）；`PrivateKey` 模式路径支持 `~` 展开且文件存在（口令可交互输入）。主机密钥策略三态：自动接受 / 询问指纹确认（默认，通过 `ConfirmDialog` 展示指纹）/ 严格拒绝。错误用 `field_error(p, key, msg)` 在字段下方折叠展开，不抖窗口。

---

## 3. 设置窗口 `SettingsWindow`

### 3.1 区域树

```
SettingsWindow (ModalPanel, width 760, height 540)
├── TitleBar: "⚙ 设置 — zzzterm" + 窗口控制
├── Body (row, flex 1)
│   ├── SettingsNav (width 168, bg-dark, border-right)
│   │   └── NavItem[]: 通用, 外观(active), 终端, SSH, 传输, 快捷键, 关于
│   └── SettingsContent (flex 1, padding 20/24, column, gap 18)
│       ├── ContentTitle "外观" + subtitle
│       ├── SettingsSection "主题与密度"
│       │   ├── SettingsRow 主题 → Segmented [浅色, 深色(active), 跟随系统]
│       │   ├── SettingsRow 密度 → Segmented [紧凑, 标准, 宽松(active)]
│       │   ├── SettingsRow 界面缩放 → Picker [100%, 110%, 125%, 150%]
│       │   ├── SettingsRow 显示状态栏 → Switch
│       │   └── SettingsRow 毛玻璃侧栏 → Switch
│       └── SettingsSection "布局"
│           └── SettingsRow 侧栏宽度 → Picker [200, 220, 240, 260]
└── Footer (border-top, bg-dark)
    ├── Left: "zzzterm 0.1.0 · Rune <rev>"
    └── Right: [恢复默认] [完成(primary)]
```

### 3.2 设置项模型

```rust
struct SettingsState {
    active_section: Section, // General | Appearance | Terminal | Ssh | Transfer | Shortcuts | About
    theme: ThemeMode,
    density: DensityProfile,
    ui_scale: f32,           // 1.0 / 1.1 / 1.25 / 1.5
    show_status_bar: bool,
    frosted_sidebar: bool,
    sidebar_width: u32,
    // 其余 section 的状态按需扩展
}

enum Section { General, Appearance, Terminal, Ssh, Transfer, Shortcuts, About }
```

### 3.3 各 section 的默认内容

- **通用**：启动时恢复上次会话、关闭行为、默认 shell、更新检查。
- **外观**：主题、密度、缩放、状态栏、毛玻璃侧栏、侧栏宽度。
- **终端**：字体族、字号、行高、光标样式（块/线/下划线，Rune 网格当前仅渲染块状）、闪烁、滚动缓冲行数、配色方案、编码（UTF-8/GBK/GB18030/Big5 等）、本地终端 Shell。
- **SSH**：默认密钥路径、known_hosts 策略与“管理 known_hosts…”弹窗、Keepalive 间隔、默认端口、Agent 转发。
- **传输**：SFTP 并发数、ZMODEM 启用开关、默认下载目录（可编辑）、覆盖策略。
- **快捷键**：只读表格，`kbd` 样式展示；后续可加录制（复用 `ShortcutRecorder`）。
- **关于**：app mark、版本、build、更新状态（`StatusPill`）、链接。

### 3.4 事件

| 事件 | 动作 |
|---|---|
| `nav.select(section)` | 切换 `active_section`，右侧内容整体替换 |
| `setting.change(key, value)` | 立即写入 `SettingsState`，按需触发重绘/重建 kit |
| `reset.click()` | 恢复当前 section 默认值；用 `ConfirmButton` 二次确认 |
| `done.click()` | 持久化设置并关闭窗口 |

**重要**：外观变更（主题、密度、缩放）应**即时生效**到主窗口，而不是等“完成”。`Paint` 从 `SettingsState` 派生，`rune_kit::Kit` 按 `(appearance, profile, color_space)` 缓存，变更时失效重建。

---

## 4. 跨窗口约束

- **单实例**：新建连接和设置都是模态窗口，同一时间只开一个；打开时主窗口不可交互，用 `ModalPanel` 的 focus shield。
- **状态归属**：`SettingsState` 和 `MainState` 都在应用根状态里；`NewConnectionForm` 是临时状态，关闭即丢弃。
- **窗口尺寸**：新建连接 520 宽，高度随内容（高级选项折叠时约 460）；设置 760×540 固定。
- **关闭确认**：新建连接有未保存修改时，关闭用 `ConfirmButton` 问一次；设置无未保存概念（即时生效），直接关。
- **错误呈现**：连接失败用主窗口 `Callout`（danger tone）+ 状态栏；表单校验错误用 `field_error`；脚本/传输错误用 `ToastHost`。
- **空态**：无 tab 时终端区显示 `EmptyState`（emblem + “还没有连接” + 动作“新建连接” + 键帽 `⌘T`）；SFTP 未连接时显示 `EmptyState`。

---

## 5. Agent 实施顺序建议

1. `MainWindow` 骨架：TopBar + Sidebar + TabBar + 空 TerminalBody + StatusBar，全部静态数据，先能无头渲染 PNG。
2. `NewConnectionWindow`：表单 + 校验 + 保存到 `hosts`，不发起真实连接。
3. `SettingsWindow`：导航 + 外观 section + 即时生效的主题/密度切换。
4. 接 `russh` + `alacritty_terminal` + `El::grid`，跑通 `echo hello` 闭环。
5. 接 `russh-sftp`，实现 SftpPanel 文件列表与上传下载队列。
6. 接 `zmodem2` sans-I/O，在终端流上嗅探，状态栏与 TransferQueue 显示进度。
