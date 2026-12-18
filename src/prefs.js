(function (root, win) {
  const S = root.wswitchShared || win.wswitchShared || {
    TOOLS: [['codex', 'Codex'], ['claude', 'Claude'], ['google', 'Antigravity']],
    esc: s => String(s ?? ''),
    fmtPct: v => `${Math.round(Number(v) || 0)}%`,
  };

  const DEFAULT_PREFS = {
    icon_style: 'bars',
    title_mode: 'lowest',
    window: 'min',
    privacy: false,
    alert_enabled: true,
    alert_threshold: 10,
    auto_switch: false,
    auto_delay: 8,
  };

  const VALID_ICON_STYLES = new Set(['bars', 'columns', 'minimal']);
  const VALID_TITLE_MODES = new Set(['off', 'lowest', 'all', ...S.TOOLS.map(([k]) => k)]);
  const VALID_WINDOWS = new Set(['min', '5h', '7d']);

  let prefsState = { ...DEFAULT_PREFS };
  let prefsPlatform = 'macos';
  let loadSeq = 0;
  let saveSeq = 0;
  let bound = false;

  const $ = id => document.getElementById(id);
  const invoke = (cmd, args) => win.__TAURI__.core.invoke(cmd, args);

  function notifyError(msg) {
    const fn = typeof root.toast === 'function' ? root.toast : win.toast;
    if (typeof fn === 'function') fn(msg);
  }

  function clampInt(value, min, max, fallback) {
    if (value === '' || value === null || value === undefined) return fallback;
    const n = Number(value);
    if (!Number.isFinite(n)) return fallback;
    return Math.min(max, Math.max(min, Math.round(n)));
  }

  function clampConfig(raw = {}) {
    const src = raw || {};
    return {
      icon_style: VALID_ICON_STYLES.has(src.icon_style) ? src.icon_style : DEFAULT_PREFS.icon_style,
      title_mode: VALID_TITLE_MODES.has(src.title_mode) ? src.title_mode : DEFAULT_PREFS.title_mode,
      window: VALID_WINDOWS.has(src.window) ? src.window : DEFAULT_PREFS.window,
      privacy: Boolean(src.privacy),
      alert_enabled: src.alert_enabled !== undefined ? Boolean(src.alert_enabled) : DEFAULT_PREFS.alert_enabled,
      alert_threshold: clampInt(src.alert_threshold, 1, 50, prefsState.alert_threshold ?? DEFAULT_PREFS.alert_threshold),
      auto_switch: Boolean(src.auto_switch),
      auto_delay: clampInt(src.auto_delay, 3, 60, prefsState.auto_delay ?? DEFAULT_PREFS.auto_delay),
    };
  }

  function syncPills(groupId, key, currentVal) {
    const group = $(groupId);
    if (!group) return;
    group.querySelectorAll(`[data-pref-key="${key}"]`).forEach(btn => {
      const active = btn.dataset.prefVal === currentVal;
      btn.classList.toggle('active', active);
      btn.setAttribute('aria-checked', String(active));
    });
  }

  function renderPrefs() {
    syncPills('pref-icon-style', 'icon_style', prefsState.icon_style);
    syncPills('pref-title-mode', 'title_mode', prefsState.title_mode);
    syncPills('pref-window', 'window', prefsState.window);

    const titleRow = $('pref-row-title-mode');
    if (titleRow) titleRow.hidden = prefsPlatform !== 'macos';

    const privacy = $('pref-privacy');
    if (privacy) privacy.checked = prefsState.privacy;

    const preview = $('pref-privacy-preview');
    if (preview) {
      preview.textContent = prefsState.privacy ? 'z***@g***.com' : 'zhangsan@gmail.com';
      preview.dataset.masked = String(prefsState.privacy);
    }

    const alertEnabled = $('pref-alert-enabled');
    if (alertEnabled) alertEnabled.checked = prefsState.alert_enabled;

    const threshold = $('pref-alert-threshold');
    if (threshold) {
      threshold.value = String(prefsState.alert_threshold);
      threshold.setAttribute('aria-valuetext', S.fmtPct(prefsState.alert_threshold));
    }

    const autoSwitch = $('pref-auto-switch');
    if (autoSwitch) autoSwitch.checked = prefsState.auto_switch;

    const delayRow = $('pref-row-auto-delay');
    if (delayRow) delayRow.hidden = !prefsState.auto_switch;

    const autoDelay = $('pref-auto-delay');
    if (autoDelay) autoDelay.value = String(prefsState.auto_delay);
  }

  async function loadStatusbarPrefs() {
    const seq = ++loadSeq;
    try {
      const [cfg, snap] = await Promise.all([
        invoke('get_statusbar_config'),
        invoke('get_tray_snapshot').catch(() => null),
      ]);
      if (seq !== loadSeq) return prefsState;
      if (snap && typeof snap.platform === 'string' && snap.platform) {
        prefsPlatform = snap.platform;
      }
      prefsState = clampConfig(cfg || snap?.config || DEFAULT_PREFS);
      renderPrefs();
    } catch (e) {
      if (seq === loadSeq) notifyError('加载状态栏设置失败：' + e);
    }
    return prefsState;
  }

  async function saveStatusbarPrefs(patch) {
    prefsState = clampConfig({ ...prefsState, ...patch });
    renderPrefs();
    const seq = ++saveSeq;
    try {
      const saved = await invoke('set_statusbar_config', { cfg: prefsState });
      if (seq === saveSeq && saved) {
        prefsState = clampConfig(saved);
        renderPrefs();
      }
    } catch (e) {
      notifyError('保存状态栏设置失败：' + e);
      await loadStatusbarPrefs();
    }
    return prefsState;
  }

  function handleSegKeydown(e) {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
    const btn = e.target.closest?.('[data-pref-key][data-pref-val]');
    const group = btn?.closest?.('[role="radiogroup"]');
    if (!btn || !group) return;
    const items = [...group.querySelectorAll('[data-pref-key][data-pref-val]')];
    const idx = items.indexOf(btn);
    if (idx < 0 || !items.length) return;
    e.preventDefault();
    const next = items[(idx + (e.key === 'ArrowRight' ? 1 : -1) + items.length) % items.length];
    next.focus?.();
    saveStatusbarPrefs({ [next.dataset.prefKey]: next.dataset.prefVal });
  }

  function bindPrefsEvents() {
    if (bound) return;
    bound = true;

    const settingsView = $('view-settings');
    if (settingsView) {
      settingsView.addEventListener('click', e => {
        const pill = e.target.closest?.('[data-pref-key][data-pref-val]');
        if (!pill) return;
        saveStatusbarPrefs({ [pill.dataset.prefKey]: pill.dataset.prefVal });
      });
      settingsView.addEventListener('keydown', handleSegKeydown);
    }

    const switches = [
      ['pref-privacy', 'privacy'],
      ['pref-alert-enabled', 'alert_enabled'],
      ['pref-auto-switch', 'auto_switch'],
    ];
    for (const [id, key] of switches) {
      $(id)?.addEventListener('change', e => saveStatusbarPrefs({ [key]: Boolean(e.target.checked) }));
    }

    $('pref-alert-threshold')?.addEventListener('change', e => {
      saveStatusbarPrefs({ alert_threshold: e.target.value });
    });
    $('pref-auto-delay')?.addEventListener('change', e => {
      saveStatusbarPrefs({ auto_delay: e.target.value });
    });

    $('pref-alert-preview')?.addEventListener('click', async () => {
      try {
        await invoke('alert_preview');
      } catch (e) {
        notifyError('预览 HUD 失败：' + e);
      }
    });

    const host = typeof root.showView === 'function' ? root : (typeof win.showView === 'function' ? win : null);
    if (host) {
      const prevShowView = host.showView;
      host.showView = function (v) {
        prevShowView(v);
        if (v === 'settings') loadStatusbarPrefs();
      };
    }

    win.__TAURI__?.event?.listen?.('state-changed', () => {
      const view = root.currentView ?? win.currentView;
      if (view === undefined || view === 'settings') {
        loadStatusbarPrefs();
      }
    });
  }

  bindPrefsEvents();
  renderPrefs();

  root.loadStatusbarPrefs = loadStatusbarPrefs;
  root.wswitchPrefs = {
    DEFAULT_PREFS,
    clampConfig,
    loadStatusbarPrefs,
    saveStatusbarPrefs,
    renderPrefs,
    getState: () => ({ ...prefsState }),
    getPlatform: () => prefsPlatform,
  };
})(globalThis, typeof window !== 'undefined' ? window : globalThis);
