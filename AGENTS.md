# wswitch 项目约定

本应用为本机日常使用的桌面工具（运行实例位于 `/Applications/wswitch.app`）。

## 交付闭环（必做）
每次在本仓库完成新功能或代码改动后，必须自动依次执行以下全部步骤，不得只停留在改源码或跑单测：
1. **测试验证**：运行 `cargo test --manifest-path src-tauri/Cargo.toml`（以及前端相关改动时运行 `node tests/ui.test.cjs`）。
2. **Git 提交**：检查 `git status`，提交本次改动（确保不误提交敏感数据或临时文件）。
3. **打包构建**：运行 `npm run build` 生成 `src-tauri/target/release/bundle/macos/wswitch.app`。
4. **替换安装**：退出正在运行的 `wswitch`，用 `ditto src-tauri/target/release/bundle/macos/wswitch.app /Applications/wswitch.app` 覆盖安装。
5. **重启应用**：执行 `open /Applications/wswitch.app`，并确认新进程已启动。

## Windows 验证（涉及跨平台改动时）
1. 同步源码到 Windows 构建环境。
2. 在 Windows 原生环境运行 `cargo test --manifest-path src-tauri/Cargo.toml` 与 `npm run build` 生成 NSIS 安装包。
3. 静默安装并启动验证托盘、悬浮窗、凭据写入与账号切换。
