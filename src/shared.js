(function (global) {
  const TOOLS = [['codex', 'Codex'], ['claude', 'Claude'], ['google', 'Antigravity']];
  const TOOL_COLORS = { codex: '#2496fd', claude: '#f08243', google: '#16a877' };

  function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, c => ({
      '&': '&amp;',
      '<': '&lt;',
      '>': '&gt;',
      '"': '&quot;',
      "'": '&#39;',
    }[c]));
  }

  function icon(name, selected = false) {
    return `<span class="app-icon${selected ? ' selected' : ''}" aria-hidden="true"><img class="icon-default" src="assets/icons/${esc(name)}-default.png" alt=""><img class="icon-selected" src="assets/icons/${esc(name)}-selected.png" alt=""></span>`;
  }

  function todayBounds(now = new Date()) {
    const start = new Date(now);
    start.setHours(0, 0, 0, 0);
    return {
      start: Math.floor(start.getTime() / 1000),
      end: Math.floor(now.getTime() / 1000) + 1,
    };
  }

  function fmtNum(n) {
    return (n || 0).toLocaleString();
  }

  function fmtTok(n) {
    n = n || 0;
    if (n >= 1e6) return (n / 1e6).toFixed(1) + 'M';
    if (n >= 1000) return (n / 1000).toFixed(1) + 'k';
    return String(n);
  }

  function fmtPct(v) {
    if (v == null || Number.isNaN(Number(v))) return '—';
    const n = Math.max(0, Math.min(100, Number(v)));
    if (n <= 0.05) return '0%';
    if (n < 10 && Math.abs(n - Math.round(n)) >= 0.05) return n.toFixed(1) + '%';
    return Math.round(n) + '%';
  }

  function fmtReset(ts, nowSec = Math.floor(Date.now() / 1000)) {
    if (!ts || ts <= nowSec) return '';
    const d = ts - nowSec;
    if (d >= 86400) return `${Math.floor(d / 86400)}天后重置`;
    if (d >= 3600) return `${Math.floor(d / 3600)}小时后重置`;
    return `${Math.max(1, Math.floor(d / 60))}分钟后重置`;
  }

  global.wswitchShared = {
    TOOLS,
    TOOL_COLORS,
    esc,
    icon,
    todayBounds,
    fmtNum,
    fmtTok,
    fmtPct,
    fmtReset,
  };
})(typeof window !== 'undefined' ? window : globalThis);
