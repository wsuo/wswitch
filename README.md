# wswitch

跨平台（**macOS & Windows**）轻量级 AI CLI / 桌面端账号与供应商切换工具，基于 Tauri 2 + Rust 构建。

聚焦三件核心事：**一键切换账号、切换中转/API 供应商、实时查看额度与本地用量统计**。无广告、无统计上报、所有数据仅存于本地。

---

## 下载与安装

前往 [Releases 页面](https://github.com/wsuo/wswitch/releases) 下载对应平台安装包：

### Windows 10 / 11 (x64)
1. 下载 `wswitch_x.y.z_x64-setup.exe` 并双击安装（支持当前用户安装，无需管理员权限；若系统缺少 WebView2 Runtime 会自动补装）。
2. 启动后常驻系统托盘，左键弹出快速切号与今日遥测面板，右键提供精简原生菜单与悬浮窗开关。
3. *注：安装包尚未做商业代码签名，若 Windows Defender SmartScreen 提示“未知发布者”，点击「更多信息 → 仍要运行」即可。*

### macOS (Apple Silicon)
1. 下载 `wswitch_x.y.z_aarch64_macos.zip`，解压后将 `wswitch.app` 拖入 `/Applications`。
2. 如首次打开提示来自身份不明开发者，可在「系统设置 → 隐私与安全性」中点击「仍要打开」，或执行：
   ```bash
   xattr -cr /Applications/wswitch.app
   ```

---

## 核心特性

- **系统托盘常驻与实时状态栏**：macOS 为纯菜单栏 Accessory 模式（不占 Dock），支持实时三工具配额图标与菜单栏百分比文字；Windows 支持单实例唤起，深色/浅色任务栏自适应图标与关闭主窗口保留托盘运行。
- **左键 Popover 面板与顶部低配额预警 HUD**：左键托盘弹出切号与今日遥测面板（支持同工具最高配额一键智能切号、搜索、排序与隐私打码）；5h 配额触及阈值时在屏幕顶部弹出预警 HUD（默认手动确认，支持可选倒计时自动切号）。
- **多工具统一管理**：支持 **Codex（ChatGPT 官方 OAuth & 第三方 API Key）**、**Claude（官方订阅 & 第三方 API Key）**、**Antigravity（Google OAuth）**。
- **直接写原生配置 + 自动备份**：切换账号直接写入各工具原生配置文件与系统凭据库，CLI 与桌面端直连；每次覆盖前自动备份到 `~/.wswitch/backups/`（每个文件保留最新 10 份）。
- **OAuth 登录与多来源导入**：内置 ChatGPT / Antigravity 浏览器 OAuth 登录；支持导入 **Sub2API**、**Codex-Manager**、**cc-switch**、**Antigravity** 导出文件及快照当前 Claude Code 官方登录态。
- **额度查询与自动刷新**：支持 5h/周窗口剩余百分比及重置时间查询、第三方中转站余额查询；后台每 5 分钟自动刷新并同步托盘菜单。
- **Codex 降智检测与 5h 窗口预热**：支持手动/批量探测 Codex 账号路由状态，并可定时在每日指定时刻自动预热选中账号的 5h 窗口（不切换当前账号、不重启桌面端）。
- **本地用量统计与透明悬浮窗**：直接读取本地会话/日志记录入账（不经代理、不需要证书），支持 24h / 今天 / 近 7 天 / 本周 / 本月 / 近 30 天维度与分工具堆叠趋势图，附带可拖拽的桌面今日请求悬浮窗。
- **切换后智能重启桌面端**：仅在目标应用正在运行时重启（Windows 下自动探测运行中桌面进程的 `.exe` 路径或 Store MSIX 启动标识，精准按 PID 重启，不误杀正在运行的 `codex` CLI 会话）。

---

## 支持的工具与凭据写入位置

| 分组 | 切换时写入位置 |
|---|---|
| **Claude（第三方 Key）** | `~/.claude/settings.json` |
| **Claude（官方订阅）** | macOS：系统 Keychain（`Claude Code-credentials`）<br>Windows：`~/.claude/.credentials.json`<br>同步更新 `~/.claude.json` 的 `oauthAccount` 并清理 `settings.json` 残留 `ANTHROPIC_*` 环境变量 |
| **Codex** | `~/.codex/auth.json`；包含自定义配置时同步写入 `~/.codex/config.toml`（自动处理 `openai_base_url` 与 `model_provider`） |
| **Antigravity（Google）** | macOS：系统 Keychain（`gemini/antigravity`）<br>Windows：Windows Credential Manager（`gemini:antigravity`）<br>同步写入 `~/.gemini/oauth_creds.json`、`google_accounts.json`、`antigravity-cli/antigravity-oauth-token` |

> 本地数据库位于 `~/.wswitch/wswitch.db`（Windows 为 `%USERPROFILE%\.wswitch\wswitch.db`）。

---

## 命令行模式

支持无界面命令行导入与查看：

```bash
wswitch --import cc-switch <export.sql>       # 导入 cc-switch SQLite 导出
wswitch --import codex-manager <accounts.json>
wswitch --import sub2api <sub2api-export.json>
wswitch --import antigravity <accounts.json>
wswitch --capture-claude                      # 快照当前 claude /login 官方登录态
wswitch --list                                # 列出所有已保存账号
```

---

## 本地用量统计数据来源

全部读取本机落盘日志/会话，不拦截流量：

| 工具 | 本地数据源 |
|---|---|
| Codex | `~/.codex/sessions/**/rollout-*.jsonl` |
| Claude | `~/.claude/projects/**/*.jsonl` |
| Antigravity | `~/.gemini/antigravity/conversations/*.db` |
| WorkBuddy | `~/.workbuddy/projects/**/*.jsonl` |
| Qoder | `~/.qoder-cn/projects/**/*.jsonl` / `~/.qoder/projects/**/*.jsonl` |
| Gemini 桌面端（macOS） | `~/Library/Caches/com.google.GeminiMacOS/Logs/diagnostic*.log` |

---

## 从源码构建

### 环境要求
- Node.js 18+
- Rust 1.80+（`rustup`）
- **macOS**：Xcode Command Line Tools
- **Windows**：Visual Studio 2022 Build Tools（勾选「使用 C++ 的桌面开发」与 Windows SDK）

### 常用命令

```bash
npm install
npm run dev                     # 启动开发模式
npm run build                   # 构建当前平台安装包
                                # macOS: src-tauri/target/release/bundle/macos/wswitch.app
                                # Windows: src-tauri/target/release/bundle/nsis/wswitch_*_x64-setup.exe
node --test tests/ui.test.cjs   # 前端状态与渲染单元测试
cargo test --manifest-path src-tauri/Cargo.toml
```

> 如需在 macOS 本地签名打包，可通过环境变量传入证书身份：`APPLE_SIGNING_IDENTITY="Apple Development: ..." npm run build`。

---

## 隐私与安全说明

- 所有账号凭据、Token 与统计记录仅保存在本机 SQLite（`~/.wswitch/wswitch.db`）和系统凭据库中，不上传任何第三方服务器。
- 网络请求仅直连对应 AI 服务商官方接口或你自行配置的 API Base URL。

## License

[MIT](./LICENSE)
