const invoke = window.__TAURI__.core.invoke;
const listen = window.__TAURI__.event?.listen || (() => {});
const { esc, icon, fmtPct } = window.wswitchShared;

const KNOWN_TOOL_ICONS = new Set(['codex', 'claude', 'google']);

let currentState = {
  items: [],
  auto_switch: false,
  auto_delay: 8,
  deadline_ms: null,
  is_preview: false,
};
let progressSpanMs = 8000;
let lastDeadlineMs = null;
let countdownTimer = null;
let lastHeight = 0;
let actionInFlight = false;

function computeCountdownSec(deadlineMs, nowMs = Date.now()) {
  if (deadlineMs == null) return null;
  const target = Number(deadlineMs);
  if (!Number.isFinite(target)) return null;
  return Math.max(0, Math.ceil((target - nowMs) / 1000));
}

function computeProgressPct(state, nowMs = Date.now()) {
  if (!state?.auto_switch || state.deadline_ms == null) return 0;
  const target = Number(state.deadline_ms);
  if (!Number.isFinite(target)) return 0;
  const remaining = Math.max(0, target - nowMs);
  const span = Math.max(1000, progressSpanMs);
  return Math.max(0, Math.min(100, (remaining / span) * 100));
}

function stopCountdownTimer() {
  if (countdownTimer != null) {
    clearInterval(countdownTimer);
    countdownTimer = null;
  }
}

function tickCountdown() {
  if (currentState.deadline_ms == null) {
    stopCountdownTimer();
    return;
  }
  const now = Date.now();
  const sec = computeCountdownSec(currentState.deadline_ms, now);
  const pillEl = document.getElementById('hud-countdown');
  if (pillEl && sec !== null) {
    pillEl.textContent = `${sec}s`;
  }
  const autoTextEl = document.getElementById('hud-auto-text');
  if (autoTextEl && sec !== null) {
    autoTextEl.textContent = `${sec}s 后自动切换`;
  }
  const fillEl = document.getElementById('hud-progress-fill');
  if (fillEl) {
    fillEl.style.width = `${computeProgressPct(currentState, now).toFixed(2)}%`;
  }
  if (now >= Number(currentState.deadline_ms)) {
    stopCountdownTimer();
  }
}

function startCountdownTimer() {
  stopCountdownTimer();
  if (currentState.deadline_ms == null) return;
  countdownTimer = setInterval(tickCountdown, 100);
}

function scheduleResize() {
  requestAnimationFrame(() => {
    const hudEl = document.getElementById('hud');
    if (!hudEl || hudEl.hidden) return;
    const rect = typeof hudEl.getBoundingClientRect === 'function' ? hudEl.getBoundingClientRect() : null;
    const rawHeight = rect && rect.height > 0 ? Math.ceil(rect.height) + 8 : (document.body?.scrollHeight || 0);
    if (rawHeight > 0 && rawHeight !== lastHeight) {
      lastHeight = rawHeight;
      Promise.resolve(invoke('resize_hud', { height: rawHeight })).catch(() => {});
    }
  });
}

function renderAlert(state, nowMs = Date.now()) {
  currentState = state || {
    items: [],
    auto_switch: false,
    auto_delay: 8,
    deadline_ms: null,
    is_preview: false,
  };

  const hudEl = document.getElementById('hud');
  if (!hudEl) return;

  const items = Array.isArray(currentState.items) ? currentState.items.slice(0, 3) : [];
  if (!items.length) {
    stopCountdownTimer();
    lastDeadlineMs = null;
    lastHeight = 0;
    hudEl.hidden = true;
    hudEl.className = 'hud';
    hudEl.innerHTML = '';
    return;
  }

  const deadline = currentState.deadline_ms != null ? Number(currentState.deadline_ms) : null;
  if (deadline != null && Number.isFinite(deadline)) {
    if (deadline !== lastDeadlineMs) {
      lastDeadlineMs = deadline;
      const delayMs = Math.max(1000, (Number(currentState.auto_delay) || 8) * 1000);
      progressSpanMs = Math.max(delayMs, deadline - nowMs);
    }
  } else {
    lastDeadlineMs = null;
  }

  const sec = computeCountdownSec(currentState.deadline_ms, nowMs);
  const isAuto = Boolean(currentState.auto_switch && sec !== null);

  hudEl.hidden = false;
  hudEl.className = isAuto ? 'hud has-auto-bar' : 'hud';

  const rowsHtml = items.map(item => {
    const tool = String(item?.tool || '');
    const iconName = KNOWN_TOOL_ICONS.has(tool) ? tool : 'warning';
    const toolLabel = esc(item?.tool_label || tool);
    const acctName = esc(item?.account_name || '');
    const remText = esc(fmtPct(item?.remaining_5h));
    const hasPick = item?.pick_name != null && item.pick_name !== '';
    const pickLine = hasPick
      ? `${acctName} → ${esc(item.pick_name)} (${esc(fmtPct(item.pick_pct))})`
      : `${acctName} · 暂无可切换账号`;
    const confirmLabel = `立即切换 ${item?.tool_label || tool} 账号（会重启对应桌面端）`;

    return `<div class="hud-row" data-tool="${esc(tool)}">
  <div class="hud-row-main">
    <span class="hud-tool-badge hud-tool-${esc(iconName)}">${icon(iconName)}</span>
    <div class="hud-row-info">
      <div class="hud-row-head">${toolLabel} 5h 剩 <span class="hud-low-pct">${remText}</span></div>
      <div class="hud-row-sub" title="${pickLine}">${pickLine}</div>
    </div>
  </div>
  <div class="hud-row-actions">
    <button type="button" class="hud-btn hud-btn-primary" data-action="confirm-tool" data-tool="${esc(tool)}"${hasPick ? '' : ' disabled'} title="${esc(confirmLabel)}" aria-label="${esc(confirmLabel)}">立即切号</button>
    <button type="button" class="hud-btn hud-btn-ghost" data-action="dismiss-tool" data-tool="${esc(tool)}" aria-label="忽略 ${toolLabel} 预警">忽略</button>
  </div>
</div>`;
  }).join('');

  const pctWidth = isAuto ? computeProgressPct(currentState, nowMs).toFixed(2) : '0';

  hudEl.innerHTML = `<div class="hud-header">
  <div class="hud-title-wrap">
    <span class="hud-warn-icon">${icon('warning')}</span>
    <span id="hud-title" class="hud-title">5h 配额预警</span>
    ${currentState.is_preview ? '<span class="hud-pill hud-pill-preview">预览</span>' : ''}
    ${sec !== null ? `<span id="hud-countdown" class="hud-pill hud-pill-countdown">${sec}s</span>` : ''}
  </div>
  <button type="button" class="hud-close" data-action="dismiss-all" aria-label="关闭预警" title="关闭预警">${icon('close')}</button>
</div>
<div class="hud-rows">${rowsHtml}</div>
<div class="hud-footer">
  <span class="hud-safety-note">切换会重启对应桌面端</span>
  ${isAuto ? `<div class="hud-auto-actions">
    <span id="hud-auto-text" class="hud-auto-text">${sec}s 后自动切换</span>
    <button type="button" class="hud-btn hud-btn-ghost hud-btn-cancel" data-action="dismiss-all">取消</button>
  </div>` : ''}
</div>
${isAuto ? `<div class="hud-progress" aria-hidden="true"><div id="hud-progress-fill" class="hud-progress-fill" style="width:${pctWidth}%"></div></div>` : ''}`;

  if (sec !== null) startCountdownTimer();
  else stopCountdownTimer();

  scheduleResize();
}

function findActionEl(target) {
  if (!target) return null;
  if (typeof target.closest === 'function') return target.closest('[data-action]');
  let cur = target;
  while (cur) {
    if (cur.dataset && cur.dataset.action) return cur;
    cur = cur.parentNode || cur.parent || null;
  }
  return null;
}

async function runAction(fn) {
  if (actionInFlight) return;
  actionInFlight = true;
  try {
    await fn();
  } catch {
    // Backend state updates will arrive via alert-changed event.
  } finally {
    actionInFlight = false;
  }
}

async function handleHudClick(e) {
  const btn = findActionEl(e?.target);
  if (!btn || btn.disabled) return;
  const action = btn.dataset?.action;
  const tool = btn.dataset?.tool || null;
  if (action === 'confirm-tool' && tool) {
    await runAction(() => invoke('alert_confirm', { tool }));
  } else if (action === 'dismiss-tool' && tool) {
    await runAction(() => invoke('alert_dismiss', { tool }));
  } else if (action === 'dismiss-all') {
    await runAction(() => invoke('alert_dismiss', { tool: null }));
  }
}

async function loadAlert() {
  try {
    const state = await invoke('get_alert');
    renderAlert(state);
  } catch {
    // Ignore transient load error.
  }
}

function initHud() {
  const hudEl = document.getElementById('hud');
  hudEl?.addEventListener('click', handleHudClick);

  document.addEventListener('keydown', e => {
    if (e.key === 'Escape' && currentState.items?.length) {
      runAction(() => invoke('alert_dismiss', { tool: null }));
    }
  });

  Promise.resolve(listen('alert-changed', event => {
    const payload = event && event.payload;
    if (payload && Array.isArray(payload.items)) renderAlert(payload);
    else loadAlert();
  })).catch(() => {});

  loadAlert();
}

initHud();
