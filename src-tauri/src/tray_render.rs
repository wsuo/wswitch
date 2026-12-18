use crate::quota_view::{ToolSnapshot, TraySnapshot};

const COLOR_CODEX: [u8; 4] = [36, 150, 253, 255]; // #2496FD
const COLOR_CLAUDE: [u8; 4] = [240, 130, 67, 255]; // #F08243
const COLOR_GOOGLE: [u8; 4] = [22, 168, 119, 255]; // #16A877
const COLOR_ALERT: [u8; 4] = [255, 59, 48, 255]; // #FF3B30
const COLOR_TRACK: [u8; 4] = [148, 163, 184, 115];

pub const MENUBAR_PNG: &[u8] = include_bytes!("../icons/menubar.png");

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayIconGraphic {
    MinimalTemplate(&'static [u8]),
    Rgba {
        data: Vec<u8>,
        width: u32,
        height: u32,
    },
}

pub fn render_tray_graphic(snap: &TraySnapshot, is_macos: bool) -> TrayIconGraphic {
    if is_macos && snap.config.icon_style == "minimal" {
        return TrayIconGraphic::MinimalTemplate(MENUBAR_PNG);
    }
    let (data, width, height) = render_tray_icon(snap, is_macos);
    TrayIconGraphic::Rgba {
        data,
        width,
        height,
    }
}

pub fn render_tray_icon(snap: &TraySnapshot, is_macos: bool) -> (Vec<u8>, u32, u32) {
    if snap.config.icon_style == "minimal" {
        if let Ok(img) = tauri::image::Image::from_bytes(MENUBAR_PNG) {
            let mut rgba = img.rgba().to_vec();
            if !is_macos {
                for px in rgba.chunks_exact_mut(4) {
                    if px[3] > 0 {
                        px[0] = 226;
                        px[1] = 232;
                        px[2] = 240;
                    } else {
                        px[0] = 0;
                        px[1] = 0;
                        px[2] = 0;
                    }
                }
            }
            return (rgba, img.width(), img.height());
        }
    }

    let size = if is_macos { 44u32 } else { 32u32 };
    let mut buf = vec![0u8; (size * size * 4) as usize];
    let bars = collect_tool_bars(snap);
    let n = bars.len();
    let s = size as f32 / 44.0;

    if snap.config.icon_style == "columns" {
        let y = 6.0 * s;
        let h = 32.0 * s;
        let (w, xs) = match n {
            1 => (12.0 * s, vec![16.0 * s]),
            2 => (11.0 * s, vec![8.0 * s, 25.0 * s]),
            _ => (8.0 * s, vec![6.0 * s, 18.0 * s, 30.0 * s]),
        };
        let radius = (w * 0.35).min(3.5 * s);
        for (i, bar) in bars.iter().enumerate() {
            let x = xs[i];
            draw_rounded_rect(&mut buf, size, size, x, y, w, h, radius, COLOR_TRACK);
            if let Some(pct) = bar.pct {
                let frac = (pct / 100.0).clamp(0.0, 1.0) as f32;
                let fill_h = if frac > 0.0 {
                    (h * frac).max(3.0 * s).min(h)
                } else {
                    0.0
                };
                if fill_h > 0.0 {
                    let color = bar_color(&bar.tool, pct, snap.config.alert_threshold);
                    draw_clipped_rounded_rect(
                        &mut buf,
                        size,
                        size,
                        (x, y, w, h, radius),
                        (x, y + (h - fill_h), w, fill_h),
                        color,
                    );
                }
            }
        }
    } else {
        // Default: "bars" (horizontal rounded bars)
        let x = 4.0 * s;
        let w = 36.0 * s;
        let (h, ys) = match n {
            1 => (10.0 * s, vec![17.0 * s]),
            2 => (9.0 * s, vec![10.0 * s, 25.0 * s]),
            _ => (7.0 * s, vec![7.0 * s, 18.5 * s, 30.0 * s]),
        };
        let radius = h * 0.45;
        for (i, bar) in bars.iter().enumerate() {
            let y = ys[i];
            draw_rounded_rect(&mut buf, size, size, x, y, w, h, radius, COLOR_TRACK);
            if let Some(pct) = bar.pct {
                let frac = (pct / 100.0).clamp(0.0, 1.0) as f32;
                let fill_w = if frac > 0.0 {
                    (w * frac).max(3.0 * s).min(w)
                } else {
                    0.0
                };
                if fill_w > 0.0 {
                    let color = bar_color(&bar.tool, pct, snap.config.alert_threshold);
                    draw_clipped_rounded_rect(
                        &mut buf,
                        size,
                        size,
                        (x, y, w, h, radius),
                        (x, y, fill_w, h),
                        color,
                    );
                }
            }
        }
    }

    (buf, size, size)
}

pub fn format_macos_title(snap: &TraySnapshot) -> Option<String> {
    let mode = snap.config.title_mode.as_str();
    match mode {
        "off" => None,
        "lowest" => {
            let mut lowest: Option<(&str, f64)> = None;
            for t in &snap.tools {
                if let Some(pct) = active_pct(t) {
                    if lowest.is_none_or(|(_, best)| pct < best) {
                        lowest = Some((short_code(&t.tool), pct));
                    }
                }
            }
            lowest.map(|(code, pct)| format!("{code} {}%", round_pct(pct)))
        }
        "all" => {
            let parts: Vec<String> = snap
                .tools
                .iter()
                .filter_map(|t| {
                    active_pct(t).map(|pct| format!("{}{}", short_code(&t.tool), round_pct(pct)))
                })
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(" "))
            }
        }
        "codex" | "claude" | "google" => snap
            .tools
            .iter()
            .find(|t| t.tool == mode)
            .and_then(active_pct)
            .map(|pct| format!("{}%", round_pct(pct))),
        _ => None,
    }
}

pub fn format_tooltip(snap: &TraySnapshot) -> String {
    let mut lines = Vec::new();
    for t in &snap.tools {
        let Some(active) = t.active.as_ref() else {
            continue;
        };
        let mut parts = Vec::new();
        if let Some(fh) = &active.five_h {
            parts.push(format!("5h {}%", round_pct(fh.remaining)));
        }
        if let Some(wk) = &active.weekly {
            parts.push(format!("周 {}%", round_pct(wk.remaining)));
        }
        let quota_desc = if !parts.is_empty() {
            parts.join(" / ")
        } else if active.error.is_some() {
            "查询异常".to_string()
        } else if !active.summary.is_empty() {
            active.summary.clone()
        } else {
            "暂无配额".to_string()
        };
        lines.push(format!("{}: {} · {}", t.label, active.name, quota_desc));
    }
    if lines.is_empty() {
        "wswitch · 暂无激活账号".to_string()
    } else {
        lines.join("\n")
    }
}

struct ToolBar {
    tool: String,
    pct: Option<f64>,
}

fn collect_tool_bars(snap: &TraySnapshot) -> Vec<ToolBar> {
    let mut out: Vec<ToolBar> = snap
        .tools
        .iter()
        .filter(|t| !t.accounts.is_empty() || t.active.is_some())
        .take(3)
        .map(|t| ToolBar {
            tool: t.tool.clone(),
            pct: active_pct(t),
        })
        .collect();
    if out.is_empty() {
        for tool in ["codex", "claude", "google"] {
            out.push(ToolBar {
                tool: tool.to_string(),
                pct: None,
            });
        }
    }
    out
}

fn active_pct(t: &ToolSnapshot) -> Option<f64> {
    t.active.as_ref().and_then(|a| a.display_pct)
}

fn short_code(tool: &str) -> &'static str {
    match tool {
        "codex" => "Cx",
        "claude" => "Cl",
        "google" => "Ag",
        _ => "?",
    }
}

fn round_pct(pct: f64) -> i64 {
    pct.round().clamp(0.0, 100.0) as i64
}

fn bar_color(tool: &str, pct: f64, alert_threshold: i32) -> [u8; 4] {
    if pct <= alert_threshold as f64 {
        return COLOR_ALERT;
    }
    match tool {
        "codex" => COLOR_CODEX,
        "claude" => COLOR_CLAUDE,
        "google" => COLOR_GOOGLE,
        _ => [148, 163, 184, 255],
    }
}

fn sdf_rounded_box(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let hx = (w * 0.5 - r).max(0.0);
    let hy = (h * 0.5 - r).max(0.0);
    let dx = (px - cx).abs() - hx;
    let dy = (py - cy).abs() - hy;
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
}

fn sdf_box(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32) -> f32 {
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let dx = (px - cx).abs() - w * 0.5;
    let dy = (py - cy).abs() - h * 0.5;
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0)
}

fn draw_rounded_rect(
    buf: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    color: [u8; 4],
) {
    let x0 = (x.floor() as i32 - 1).max(0) as u32;
    let y0 = (y.floor() as i32 - 1).max(0) as u32;
    let x1 = ((x + w).ceil() as i32 + 1).min(width as i32) as u32;
    let y1 = ((y + h).ceil() as i32 + 1).min(height as i32) as u32;
    for py in y0..y1 {
        for px in x0..x1 {
            let d = sdf_rounded_box(px as f32 + 0.5, py as f32 + 0.5, x, y, w, h, r);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(buf, width, px, py, color, cov);
            }
        }
    }
}

fn draw_clipped_rounded_rect(
    buf: &mut [u8],
    width: u32,
    height: u32,
    clip: (f32, f32, f32, f32, f32),
    fill: (f32, f32, f32, f32),
    color: [u8; 4],
) {
    let (cx, cy, cw, ch, cr) = clip;
    let (fx, fy, fw, fh) = fill;
    let x0 = (fx.floor() as i32 - 1).max(0) as u32;
    let y0 = (fy.floor() as i32 - 1).max(0) as u32;
    let x1 = ((fx + fw).ceil() as i32 + 1).min(width as i32) as u32;
    let y1 = ((fy + fh).ceil() as i32 + 1).min(height as i32) as u32;
    for py in y0..y1 {
        for px in x0..x1 {
            let px_c = px as f32 + 0.5;
            let py_c = py as f32 + 0.5;
            let d_clip = sdf_rounded_box(px_c, py_c, cx, cy, cw, ch, cr);
            let d_fill = sdf_box(px_c, py_c, fx, fy, fw, fh);
            let cov = (0.5 - d_clip.max(d_fill)).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(buf, width, px, py, color, cov);
            }
        }
    }
}

fn blend_pixel(buf: &mut [u8], width: u32, px: u32, py: u32, color: [u8; 4], cov: f32) {
    let idx = ((py * width + px) * 4) as usize;
    let src_a = (color[3] as f32 / 255.0) * cov;
    if src_a <= 0.0 {
        return;
    }
    let dst_a = buf[idx + 3] as f32 / 255.0;
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let src_c = color[c] as f32;
        let dst_c = buf[idx + c] as f32;
        let out_c = (src_c * src_a + dst_c * dst_a * (1.0 - src_a)) / out_a;
        buf[idx + c] = out_c.round().clamp(0.0, 255.0) as u8;
    }
    buf[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::StatusbarConfig;
    use crate::quota_view::{AccountCard, ToolSnapshot, TraySnapshot, WindowQuota};

    fn card(tool: &str, name: &str, pct: Option<f64>, fh: Option<f64>, wk: Option<f64>) -> AccountCard {
        AccountCard {
            id: format!("{tool}-1"),
            tool: tool.to_string(),
            name: name.to_string(),
            kind_label: "OAuth".to_string(),
            is_active: true,
            sort_index: 0,
            five_h: fh.map(|r| WindowQuota { remaining: r, reset_at: None }),
            weekly: wk.map(|r| WindowQuota { remaining: r, reset_at: None }),
            display_pct: pct,
            effective_pct: pct,
            summary: String::new(),
            error: None,
            fetched_at: Some(1800000000),
            stale: false,
            dumb: false,
        }
    }

    fn snap_with(tools: Vec<ToolSnapshot>, cfg: StatusbarConfig) -> TraySnapshot {
        TraySnapshot {
            tools,
            config: cfg,
            platform: "macos".to_string(),
        }
    }

    fn tool_snap(tool: &str, label: &str, active: Option<AccountCard>, count: usize) -> ToolSnapshot {
        let accounts = if let Some(ref a) = active {
            vec![a.clone(); count.max(1)]
        } else {
            vec![]
        };
        ToolSnapshot {
            tool: tool.to_string(),
            label: label.to_string(),
            active,
            accounts,
            pick: None,
        }
    }

    fn count_color(buf: &[u8], rgb: [u8; 3]) -> usize {
        buf.chunks_exact(4)
            .filter(|px| px[3] > 200 && px[0] == rgb[0] && px[1] == rgb[1] && px[2] == rgb[2])
            .count()
    }

    #[test]
    fn dimensions_and_empty_fallback_draw_tracks_only() {
        let snap = snap_with(
            vec![
                tool_snap("codex", "Codex", None, 0),
                tool_snap("claude", "Claude", None, 0),
                tool_snap("google", "Antigravity", None, 0),
            ],
            StatusbarConfig::default(),
        );
        let (mac_buf, mw, mh) = render_tray_icon(&snap, true);
        assert_eq!((mw, mh, mac_buf.len()), (44, 44, 44 * 44 * 4));
        let (win_buf, ww, wh) = render_tray_icon(&snap, false);
        assert_eq!((ww, wh, win_buf.len()), (32, 32, 32 * 32 * 4));

        // Track pixels exist, no solid fill pixels
        let non_empty = mac_buf.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(non_empty > 100);
        assert_eq!(count_color(&mac_buf, [36, 150, 253]), 0);
        assert_eq!(count_color(&mac_buf, [255, 59, 48]), 0);
    }

    #[test]
    fn pixel_fill_widths_scale_with_percentage_and_red_threshold() {
        let mut cfg = StatusbarConfig::default();
        cfg.alert_threshold = 10;

        let high = snap_with(
            vec![tool_snap("codex", "Codex", Some(card("codex", "a@x.com", Some(80.0), Some(80.0), None)), 1)],
            cfg.clone(),
        );
        let low = snap_with(
            vec![tool_snap("codex", "Codex", Some(card("codex", "a@x.com", Some(8.0), Some(8.0), None)), 1)],
            cfg.clone(),
        );

        let (high_buf, _, _) = render_tray_icon(&high, true);
        let (low_buf, _, _) = render_tray_icon(&low, true);

        let high_blue = count_color(&high_buf, [36, 150, 253]);
        let low_red = count_color(&low_buf, [255, 59, 48]);
        assert!(high_blue > 150);
        assert!(low_red > 10);
        assert!(high_blue > low_red * 3);
        assert_eq!(count_color(&low_buf, [36, 150, 253]), 0);
    }

    #[test]
    fn columns_and_tool_count_selection() {
        let mut cfg = StatusbarConfig::default();
        cfg.icon_style = "columns".to_string();
        let snap = snap_with(
            vec![
                tool_snap("codex", "Codex", Some(card("codex", "a", Some(50.0), None, None)), 1),
                tool_snap("claude", "Claude", Some(card("claude", "b", Some(50.0), None, None)), 1),
                tool_snap("google", "Antigravity", None, 0),
            ],
            cfg,
        );
        let (buf, w, h) = render_tray_icon(&snap, true);
        assert_eq!((w, h), (44, 44));
        assert!(count_color(&buf, [36, 150, 253]) > 20);
        assert!(count_color(&buf, [240, 130, 67]) > 20);
        assert_eq!(count_color(&buf, [22, 168, 119]), 0);
    }

    #[test]
    fn title_and_tooltip_formatting() {
        let tools = vec![
            tool_snap("codex", "Codex", Some(card("codex", "a***@x.com", Some(62.0), Some(62.0), Some(80.0))), 1),
            tool_snap("claude", "Claude", Some(card("claude", "c***@x.com", Some(12.0), Some(12.0), Some(40.0))), 1),
            tool_snap("google", "Antigravity", Some(card("google", "g***@x.com", Some(90.0), Some(90.0), None)), 1),
        ];

        let mut cfg = StatusbarConfig::default();
        cfg.title_mode = "off".to_string();
        assert_eq!(format_macos_title(&snap_with(tools.clone(), cfg.clone())), None);

        cfg.title_mode = "lowest".to_string();
        assert_eq!(
            format_macos_title(&snap_with(tools.clone(), cfg.clone())).as_deref(),
            Some("Cl 12%")
        );

        cfg.title_mode = "all".to_string();
        assert_eq!(
            format_macos_title(&snap_with(tools.clone(), cfg.clone())).as_deref(),
            Some("Cx62 Cl12 Ag90")
        );

        cfg.title_mode = "codex".to_string();
        assert_eq!(
            format_macos_title(&snap_with(tools.clone(), cfg.clone())).as_deref(),
            Some("62%")
        );

        let tip = format_tooltip(&snap_with(tools, cfg));
        assert!(tip.contains("Codex: a***@x.com · 5h 62% / 周 80%"));
        assert!(tip.contains("Claude: c***@x.com · 5h 12% / 周 40%"));
        assert!(tip.contains("Antigravity: g***@x.com · 5h 90%"));
    }

    #[test]
    fn minimal_icon_uses_template_on_macos_and_light_mask_on_non_macos() {
        let mut cfg = StatusbarConfig::default();
        cfg.icon_style = "minimal".to_string();
        let snap = snap_with(vec![], cfg);

        assert!(matches!(
            render_tray_graphic(&snap, true),
            TrayIconGraphic::MinimalTemplate(_)
        ));

        match render_tray_graphic(&snap, false) {
            TrayIconGraphic::Rgba {
                data,
                width,
                height,
            } => {
                assert!(width > 0 && height > 0);
                let visible_pixels: Vec<&[u8]> =
                    data.chunks_exact(4).filter(|px| px[3] > 0).collect();
                assert!(!visible_pixels.is_empty());
                assert!(visible_pixels
                    .iter()
                    .all(|px| px[0] == 226 && px[1] == 232 && px[2] == 240));
            }
            TrayIconGraphic::MinimalTemplate(_) => panic!("expected Rgba on non-macOS"),
        }
    }
}
