const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const currentWindow = window.__TAURI__.window?.getCurrentWindow?.();

const TOOL_LABELS = {
  all: '今日',
  codex: 'Codex',
  claude: 'Claude',
  google: 'Antigravity',
  workbuddy: 'WorkBuddy',
  qoder: 'Qoder',
  gemini_app: 'Gemini',
};

const pill = document.getElementById('pill');
const labelEl = document.getElementById('float-label');
const countEl = document.getElementById('float-count');

let activeTool = 'all';
let lastSizeKey = '';
let refreshInFlight = false;
let dragStart = null;
let dragging = false;

function todayBounds(now = new Date()) {
  const start = new Date(now);
  start.setHours(0, 0, 0, 0);
  return {
    start: Math.floor(start.getTime() / 1000),
    end: Math.floor(now.getTime() / 1000) + 1,
  };
}

function fitWindow() {
  const rect = pill.getBoundingClientRect();
  const w = Math.ceil(rect.width) + 6;
  const h = Math.ceil(rect.height) + 6;
  const key = `${w}x${h}`;
  if (key === lastSizeKey) return;
  lastSizeKey = key;
  invoke('resize_float_widget', { width: w, height: h }).catch(() => {});
}

function render(requests, tool) {
  const label = TOOL_LABELS[tool] || '今日';
  const countText = (requests || 0).toLocaleString();
  if (labelEl.textContent !== label) labelEl.textContent = label;
  if (countEl.textContent !== countText) countEl.textContent = countText;
  const desc = tool === 'all' ? `今日请求 ${countText} 次` : `${label} 今日请求 ${countText} 次`;
  pill.setAttribute('aria-label', `${desc}，点击打开主界面`);
  pill.title = `${desc} · 点击打开主界面 · 拖动移动 · 右键切换`;
  requestAnimationFrame(fitWindow);
}

async function refresh() {
  if (refreshInFlight) return;
  refreshInFlight = true;
  try {
    const state = await invoke('get_float_state');
    activeTool = state?.tool || 'all';
    const report = await invoke('get_usage_report', todayBounds());
    const accounts = (report?.accounts || []).filter(
      a => activeTool === 'all' || a.tool === activeTool
    );
    const total = accounts.reduce((sum, a) => sum + (a.usage?.requests || 0), 0);
    render(total, activeTool);
  } catch {
    // Keep last visible count if a transient refresh fails.
  } finally {
    refreshInFlight = false;
  }
}

pill.addEventListener('pointerdown', e => {
  if (e.button !== 0) return;
  dragStart = { x: e.screenX, y: e.screenY };
  dragging = false;
});

window.addEventListener('pointermove', e => {
  if (!dragStart || dragging) return;
  if (Math.hypot(e.screenX - dragStart.x, e.screenY - dragStart.y) > 4) {
    dragging = true;
    dragStart = null;
    pill.classList.add('is-dragging');
    currentWindow?.startDragging?.().finally(() => {
      pill.classList.remove('is-dragging');
      dragging = false;
    });
  }
});

window.addEventListener('pointerup', e => {
  if (e.button !== 0) return;
  const shouldOpen = Boolean(dragStart && !dragging);
  dragStart = null;
  dragging = false;
  pill.classList.remove('is-dragging');
  if (shouldOpen) invoke('open_settings_cmd').catch(() => {});
});

window.addEventListener('pointercancel', () => {
  dragStart = null;
  dragging = false;
  pill.classList.remove('is-dragging');
});

pill.addEventListener('keydown', e => {
  if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault();
    invoke('open_settings_cmd').catch(() => {});
  }
});

pill.addEventListener('contextmenu', e => {
  e.preventDefault();
  invoke('show_float_menu').catch(() => {});
});

listen('state-changed', () => refresh());
listen('float-changed', () => refresh());

refresh();
setInterval(() => refresh(), 10000);
