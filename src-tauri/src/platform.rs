//! 跨平台系统原语封装（macOS / Windows）。
//! 所有外部命令统一经 `cmd()` 构造，确保 Windows 后台子进程不弹出黑框。

use anyhow::{Context, Result};
use std::process::Command;
use std::time::Duration;

/// 构造外部命令；Windows 下自动设置 `CREATE_NO_WINDOW` 避免闪现控制台黑框。
#[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
pub fn cmd(program: &str) -> Command {
    let mut c = Command::new(program);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// 系统通知（被动提醒，不抢焦点）
pub fn notify(title: &str, body: &str) {
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "display notification \"{}\" with title \"{}\"",
            body.replace('\\', "\\\\").replace('"', "\\\""),
            title.replace('"', "\\\"")
        );
        let _ = cmd("osascript").args(["-e", &script]).output();
    }
    #[cfg(target_os = "windows")]
    {
        if let Err(e) = tauri_winrt_notification::Toast::new("dev.wswitch.app")
            .title(title)
            .text1(body)
            .show()
        {
            log::warn!("发送 Windows 通知失败: {e}");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (title, body);
    }
}

/// 用系统默认浏览器打开 URL
pub fn open_url(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        cmd("open").arg(url).output().context("打开浏览器失败")?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        // 不用 `cmd /C start`：OAuth URL 中的 `&` 会被 cmd 截断
        cmd("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()
            .context("打开浏览器失败")?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        cmd("xdg-open")
            .arg(url)
            .spawn()
            .context("打开浏览器失败")?;
        Ok(())
    }
}

/// 结束监听指定端口的其他进程（排除自身）
pub fn free_port(port: u16) {
    let me = std::process::id().to_string();

    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(out) = cmd("lsof")
            .args(["-nP", "-ti", &format!("tcp:{port}"), "-sTCP:LISTEN"])
            .output()
        {
            for pid in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                if pid != me {
                    log::info!("结束占用端口 {port} 的进程 {pid}");
                    let _ = cmd("kill").arg(pid).output();
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let suffix = format!(":{port}");
        if let Ok(out) = cmd("netstat").args(["-ano", "-p", "TCP"]).output() {
            let mut killed = std::collections::HashSet::new();
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                // Proto LocalAddress ForeignAddress State PID
                if cols.len() >= 5
                    && cols[1].ends_with(&suffix)
                    && cols[3].eq_ignore_ascii_case("LISTENING")
                {
                    let pid = cols[4];
                    if pid != me && pid != "0" && killed.insert(pid.to_string()) {
                        log::info!("结束占用端口 {port} 的进程 {pid}");
                        let _ = cmd("taskkill").args(["/PID", pid, "/F"]).output();
                    }
                }
            }
        }
    }

    std::thread::sleep(Duration::from_millis(500));
}

/// 结束后台运行的 `codex ... app-server` 进程
pub fn kill_codex_app_server() {
    std::thread::spawn(|| {
        #[cfg(not(target_os = "windows"))]
        {
            let _ = cmd("pkill").args(["-f", "codex.*app-server"]).output();
        }
        #[cfg(target_os = "windows")]
        {
            let ps = "Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -match 'codex.*app-server' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }";
            let _ = cmd("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", ps])
                .output();
        }
    });
}

/// 切换账号后重启对应的桌面应用（仅在应用正在运行时重启，未运行不主动拉起）。
pub fn restart_app_for_tool(tool: &str) {
    #[cfg(target_os = "macos")]
    {
        let name = match tool {
            "codex" => "ChatGPT",
            "google" => "Antigravity",
            _ => return,
        };
        restart_macos_app(name);
    }

    #[cfg(target_os = "windows")]
    {
        // 只匹配独立桌面端，不碰无关应用；内部会过滤掉无窗口的 CLI 进程（如 npm 安装的 codex.exe）
        let candidates: &'static [&'static str] = match tool {
            "google" => &["Antigravity"],
            "codex" => &["Codex"],
            _ => return,
        };
        restart_windows_app(candidates);
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = tool;
    }
}

#[cfg(target_os = "macos")]
fn macos_app_running(name: &str) -> bool {
    cmd("pgrep")
        .arg("-x")
        .arg(name)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn restart_macos_app(name: &str) {
    let name = name.to_string();
    std::thread::spawn(move || {
        if !macos_app_running(&name) {
            return;
        }
        log::info!("重启应用: {name}");
        // 优雅退出（SIGTERM），最多等 5 秒，超时强杀。
        // 不用 AppleScript `tell app to quit`：它会触发系统「控制其他 App」授权弹窗，无人值守时没人点
        let _ = cmd("killall").arg(&name).output();
        for _ in 0..25 {
            if !macos_app_running(&name) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = cmd("killall").arg("-9").arg(&name).output();
        std::thread::sleep(Duration::from_millis(500));
        let _ = cmd("open").args(["-a", &name]).output();
    });
}

#[cfg(target_os = "windows")]
enum WinLaunchTarget {
    Exe(String),
    AppsFolder(String),
}

#[cfg(target_os = "windows")]
struct DetectedWinApp {
    pid: u32,
    target: WinLaunchTarget,
}

#[cfg(target_os = "windows")]
fn win_pid_running(pid: u32) -> bool {
    let filter = format!("PID eq {pid}");
    let pid_str = pid.to_string();
    cmd("tasklist")
        .args(["/FI", &filter, "/NH"])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|line| line.split_whitespace().nth(1) == Some(pid_str.as_str()))
        })
        .unwrap_or(false)
}

/// 自动探测正在运行的桌面 GUI 进程（排除无窗口的 CLI 进程如 npm 版 codex.exe），
/// 返回其精确 PID 及启动方式（常规 .exe 路径或 Microsoft Store MSIX AppsFolder AUMID）。
#[cfg(target_os = "windows")]
fn detect_win_gui_app(proc_name: &str) -> Option<DetectedWinApp> {
    let ps = format!(
        "$p = Get-Process -Name '{proc_name}' -ErrorAction SilentlyContinue | \
         Where-Object {{ $_.MainWindowHandle -ne 0 -and $_.Path -and $_.Path -notmatch '(\\\\npm\\\\|\\\\node_modules\\\\|\\\\vendor\\\\)' }} | \
         Select-Object -First 1; \
         if (-not $p) {{ exit 1 }}; \
         $exe = $p.Path; \
         $pidVal = $p.Id; \
         if ($exe -like '*\\WindowsApps\\*') {{ \
           $pkg = Get-AppxPackage | Where-Object {{ $_.InstallLocation -and $exe.StartsWith($_.InstallLocation, [StringComparison]::OrdinalIgnoreCase) }} | Select-Object -First 1; \
           if ($pkg) {{ \
             $appId = (Get-AppxPackageManifest $pkg).Package.Applications.Application | Select-Object -First 1 -ExpandProperty Id; \
             if ($appId) {{ Write-Output \"$pidVal|MSIX|$($pkg.PackageFamilyName)!$appId\"; exit 0 }} \
           }} \
         }}; \
         Write-Output \"$pidVal|EXE|$exe\""
    );
    let out = cmd("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|l| l.contains("|EXE|") || l.contains("|MSIX|"))?
        .trim()
        .to_string();
    let mut parts = line.splitn(3, '|');
    let pid: u32 = parts.next()?.parse().ok()?;
    let kind = parts.next()?;
    let val = parts.next()?;
    if val.is_empty() {
        return None;
    }
    let target = match kind {
        "MSIX" => WinLaunchTarget::AppsFolder(val.to_string()),
        "EXE" => WinLaunchTarget::Exe(val.to_string()),
        _ => return None,
    };
    Some(DetectedWinApp { pid, target })
}

#[cfg(target_os = "windows")]
fn restart_windows_app(candidates: &'static [&'static str]) {
    std::thread::spawn(move || {
        for &proc_name in candidates {
            let Some(app) = detect_win_gui_app(proc_name) else {
                continue;
            };
            let pid_str = app.pid.to_string();
            log::info!("重启 Windows 桌面应用: {proc_name} (PID={})", app.pid);

            // 按精确 PID 温和关闭，绝不用 /IM 误杀同名 CLI 进程；最多等 5 秒，超时强杀该进程树
            let _ = cmd("taskkill").args(["/PID", &pid_str]).output();
            for _ in 0..25 {
                if !win_pid_running(app.pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            if win_pid_running(app.pid) {
                let _ = cmd("taskkill").args(["/F", "/T", "/PID", &pid_str]).output();
            }
            std::thread::sleep(Duration::from_millis(500));

            match app.target {
                WinLaunchTarget::Exe(path) => {
                    let _ = std::process::Command::new(&path).spawn();
                }
                WinLaunchTarget::AppsFolder(aumid) => {
                    let _ = std::process::Command::new("explorer.exe")
                        .arg(format!("shell:AppsFolder\\{aumid}"))
                        .spawn();
                }
            }
        }
    });
}
