# wswitch 状态栏与顶部预警 HUD 设计方案

> 来源：结合参考项目 [zxfccmm4/AntigravityManager](https://github.com/zxfccmm4/AntigravityManager) 的状态栏架构与 `claude-opus-5-5` (`high`) 独立方案，经代码逐条核实与用户拍板定稿。

## 1. 用户拍板结论
1. **去掉“隐藏/关闭状态栏图标”开关**：`wswitch` 在 macOS 上采用 `ActivationPolicy::Accessory`（无 Dock 图标），保留状态栏常驻作为唯一主入口，设置页仅提供样式与标题模式选择。
2. **状态栏图标样式（方案 A）**：提供 `bars`（三工具横向进度条，默认）、`columns`（三工具竖柱）、`minimal`（Nano Banana 3 生成的透明剪影图标，macOS 作为 template 图标），纯 Rust 矩形像素绘制，不引入 `tiny-skia`。
3. **默认主配额显示周期**：`min`（即 `min(5h, 周)`，反映真实可用瓶颈；低配额 HUD 仍固定监测 `5h` 窗口）。
4. **顶部预警 HUD 位置**：水平居中紧贴菜单栏下沿（`work_area.y + 8`），跨平台一致，不修改原生菜单栏窗口层级。
5. **macOS 透明磨砂**：`src-tauri/Cargo.toml` 启用 `tauri` 的 `macos-private-api` feature，`src-tauri/tauri.conf.json` 启用 `"macOSPrivateApi": true`。
6. **现有桌面悬浮窗共存**：保留 `float.rs` / `float.html` 及其独立开关。

## 2. 模块划分与文件所有权
- **Phase 0（集成者基座）**：
  - `docs/statusbar-plan.md`
  - `src-tauri/src/main.rs`（注册 7 个新模块与全部 Tauri commands）
  - `src/shared.js`（`esc`、`icon`、`TOOLS`、`todayBounds`、`fmtPct`、`fmtNum`、`fmtTok`）
  - `tests/fixtures/tray_snapshot.json`、`tests/fixtures/alert.json`
  - `tests/ui.test.cjs`（引入 `statusbar-{panel,hud,prefs}.test.cjs`）
- **W1 (`rust-core`)**：`src-tauri/src/{privacy,prefs,quota_view,alert}.rs`、`src-tauri/src/db.rs`（新增 `list_quota_rows`）、`src-tauri/src/quota.rs`（抽出 `google::gemini_buckets`）。
- **W2 (`rust-shell`)**：`src-tauri/src/{tray,tray_render,panel,hud}.rs`、`src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json`。
- **W3 (`ui-popover`)**：`src/tray.{html,js,css}`、`tests/statusbar-panel.test.cjs`。
- **W4 (`ui-hud`)**：`src/hud.{html,js,css}`、`tests/statusbar-hud.test.cjs`。
- **W5 (`ui-prefs`)**：`src/index.html`（新增状态栏与低配额提醒设置区）、`src/prefs.js`、`src/settings.css`（追加样式）、`tests/statusbar-prefs.test.cjs`、`tests/ui.test.cjs`（同步第 253 行测试标题与断言）。
- **W6 (`icons`)**：Nano Banana 3 生图、`scripts/crop_statusbar_icons.py`、`src/assets/icons/*`、`src-tauri/icons/menubar.png`、`docs/design-assets/generated-icons/README.md`。

## 3. 冻结的 Tauri Command 与数据结构契约
- `StatusbarConfig`: `{ icon_style: "bars"|"columns"|"minimal", title_mode: "off"|"lowest"|"all"|"codex"|"claude"|"google", window: "5h"|"7d"|"min", privacy: bool, alert_enabled: bool, alert_threshold: i32, auto_switch: bool, auto_delay: i32 }`
- `TraySnapshot`: `{ tools: Vec<ToolSnapshot>, config: StatusbarConfig, platform: String }`
  - `ToolSnapshot`: `{ tool, label, active: Option<AccountCard>, accounts: Vec<AccountCard>, pick: Option<AccountCard> }`
  - `AccountCard`: `{ id, tool, name, kind_label, is_active, sort_index, five_h: Option<WindowQuota>, weekly: Option<WindowQuota>, display_pct: Option<f64>, effective_pct: Option<f64>, summary, error: Option<String>, fetched_at: Option<i64>, stale: bool, dumb: bool }`
  - `WindowQuota`: `{ remaining: f64, reset_at: Option<i64> }`
- `AlertState`: `{ items: Vec<AlertItem>, auto_switch: bool, auto_delay: i32, deadline_ms: Option<i64>, is_preview: bool }`
  - `AlertItem`: `{ fingerprint, tool, tool_label, account_id, account_name, remaining_5h, reset_at: Option<i64>, pick_id: Option<String>, pick_name: Option<String>, pick_pct: Option<f64> }`
- Commands:
  - `get_tray_snapshot() -> TraySnapshot`
  - `smart_switch(tool: String) -> String`
  - `hide_tray_panel()`
  - `get_statusbar_config() -> StatusbarConfig`
  - `set_statusbar_config(cfg: StatusbarConfig) -> StatusbarConfig`
  - `get_alert() -> AlertState`
  - `alert_confirm(tool: Option<String>)`
  - `alert_dismiss(tool: Option<String>)`
  - `alert_preview()`
  - `resize_hud(height: f64)`
- Events: `state-changed`（复用）、`panel-shown`、`alert-changed`。
