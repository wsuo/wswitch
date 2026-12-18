const { esc, icon, TOOLS, TOOL_COLORS, todayBounds, fmtNum, fmtTok, fmtPct, fmtReset } = window.wswitchShared;

let snapshot = null;
let usageReport = null;
let usageLoading = false;
let usageError = '';
let activeTool = 'codex';
let activeTab = 'switch';
let sortMode = 'quota';
let searchQuery = '';
let refreshing = false;
let switching = false;
let panelError = '';

function tauriInvoke(cmd, args) {
  return window.__TAURI__?.core?.invoke?.(cmd, args);
}

function tauriListen(event, handler) {
  return window.__TAURI__?.event?.listen?.(event, handler);
}

function byId(id) {
  return document.getElementById(id);
}

function clampPct(v) {
  if (v == null || Number.isNaN(Number(v))) return 0;
  return Math.max(0, Math.min(100, Number(v)));
}

function quotaColor(pct, tool, threshold = 10) {
  if (pct == null || Number.isNaN(Number(pct))) return '#9aa6ba';
  const n = Number(pct);
  if (n <= threshold) return '#FF3B30';
  if (n < 30) return '#E6A23A';
  return TOOL_COLORS[tool] || '#16A877';
}

function getToolLabel(tool) {
  return TOOLS.find(([k]) => k === tool)?.[1] || tool;
}

function getToolSnapshot(tool = activeTool) {
  const found = snapshot?.tools?.find(t => t.tool === tool);
  if (found) return found;
  return { tool, label: getToolLabel(tool), active: null, accounts: [], pick: null };
}

function isAvailableAccount(acc, tool) {
  return Boolean(acc && !acc.stale && !acc.error && !(tool === 'codex' && acc.dumb));
}

function sortAccounts(accounts, mode = sortMode) {
  const list = [...(accounts || [])];
  if (mode === 'default') {
    return list.sort((a, b) => (a.sort_index ?? 0) - (b.sort_index ?? 0));
  }
  return list.sort((a, b) => {
    const aAvail = isAvailableAccount(a, a.tool || activeTool) ? 1 : 0;
    const bAvail = isAvailableAccount(b, b.tool || activeTool) ? 1 : 0;
    if (aAvail !== bAvail) return bAvail - aAvail;
    const aPct = a.effective_pct == null ? -1 : Number(a.effective_pct);
    const bPct = b.effective_pct == null ? -1 : Number(b.effective_pct);
    if (bPct !== aPct) return bPct - aPct;
    return (a.sort_index ?? 0) - (b.sort_index ?? 0);
  });
}

function renderHeader() {
  const pillsEl = byId('tool-pills');
  if (pillsEl) {
    pillsEl.innerHTML = TOOLS.map(([key, label]) => {
      const active = key === activeTool;
      return `<button type="button" class="tool-pill${active ? ' active' : ''}" data-tool="${esc(key)}" role="tab" aria-selected="${active}" style="--tool-accent:${TOOL_COLORS[key] || '#2496fd'}">${icon(key, active)}<span>${esc(label)}</span></button>`;
    }).join('');
  }

  const privacy = Boolean(snapshot?.config?.privacy);
  const privacyBtn = byId('privacy-btn');
  if (privacyBtn) {
    privacyBtn.innerHTML = icon(privacy ? 'eye-off' : 'eye', privacy);
    privacyBtn.classList.toggle('active', privacy);
    privacyBtn.setAttribute('aria-pressed', String(privacy));
    const tip = privacy ? '关闭隐私打码' : '开启隐私打码';
    privacyBtn.title = tip;
    privacyBtn.setAttribute('aria-label', tip);
  }

  const refreshBtn = byId('refresh-btn');
  if (refreshBtn) {
    refreshBtn.innerHTML = icon('refresh', refreshing);
    refreshBtn.classList.toggle('is-busy', refreshing);
    refreshBtn.disabled = refreshing;
  }

  const openMainBtn = byId('open-main-btn');
  if (openMainBtn) {
    openMainBtn.innerHTML = icon('external-link');
  }
}

function renderSubtabs() {
  const subtabsEl = byId('subtabs');
  if (subtabsEl) {
    subtabsEl.innerHTML = [['switch', '切号'], ['usage', '今日']].map(([key, label]) => {
      const active = key === activeTab;
      return `<button type="button" class="seg-btn${active ? ' active' : ''}" data-tab="${key}" role="tab" aria-selected="${active}">${label}</button>`;
    }).join('');
  }
  const switchTab = byId('tab-switch');
  const usageTab = byId('tab-usage');
  if (switchTab) switchTab.hidden = activeTab !== 'switch';
  if (usageTab) usageTab.hidden = activeTab !== 'usage';
}

function renderErrorBanner() {
  const el = byId('panel-error');
  if (!el) return;
  if (panelError) {
    el.hidden = false;
    el.textContent = panelError;
  } else {
    el.hidden = true;
    el.textContent = '';
  }
}

function renderQuotaRow(label, wq, tool, threshold) {
  if (!wq) return '';
  const pct = clampPct(wq.remaining);
  const color = quotaColor(wq.remaining, tool, threshold);
  const reset = fmtReset(wq.reset_at);
  return `<div class="quota-row">
    <span class="quota-label">${esc(label)}</span>
    <div class="quota-track" aria-hidden="true"><span class="quota-fill" style="width:${pct}%;background:${color}"></span></div>
    <span class="quota-pct numeric" style="color:${color}">${esc(fmtPct(wq.remaining))}</span>
    ${reset ? `<span class="quota-reset">${esc(reset)}</span>` : ''}
  </div>`;
}

function renderActiveCard(toolSnap) {
  const el = byId('active-card');
  if (!el) return;
  const active = toolSnap.active;
  const pick = toolSnap.pick;
  const threshold = snapshot?.config?.alert_threshold ?? 10;

  let bodyHtml;
  if (active) {
    const kindHtml = active.kind_label ? `<span class="kind-pill">${esc(active.kind_label)}</span>` : '';
    const statusHtml = active.error
      ? `<span class="status-badge danger" title="${esc(active.error)}">异常</span>`
      : active.stale
        ? '<span class="status-badge warn" title="配额数据可能已过期">待刷新</span>'
        : active.dumb
          ? '<span class="status-badge danger" title="疑似降智">降智</span>'
          : '';
    const rowsHtml = [
      renderQuotaRow('5h', active.five_h, activeTool, threshold),
      renderQuotaRow('周', active.weekly, activeTool, threshold),
    ].join('');
    const fallbackHtml = !rowsHtml && active.summary
      ? `<div class="card-summary">${esc(active.summary)}</div>`
      : '';
    const errHtml = active.error
      ? `<div class="card-error">${esc(active.error)}</div>`
      : '';

    bodyHtml = `<div class="active-card-head">
      <div class="active-identity">
        <span class="active-name">${esc(active.name)}</span>
        ${kindHtml}
      </div>
      ${statusHtml}
    </div>
    ${rowsHtml ? `<div class="quota-rows">${rowsHtml}</div>` : fallbackHtml}
    ${errHtml}`;
  } else {
    bodyHtml = `<div class="empty-active">暂无激活的 ${esc(toolSnap.label)} 账号</div>`;
  }

  const pickPct = pick ? fmtPct(pick.display_pct ?? pick.effective_pct) : '';
  const disabled = !pick || switching;
  const btnText = switching
    ? '切换中…'
    : pick
      ? `切到 ${esc(pick.name)} · ${esc(pickPct)}`
      : '暂无可切账号';
  const tip = pick
    ? `切到 ${pick.name}（切换并重启桌面端）`
    : '暂无可用候选账号（切换并重启桌面端）';

  el.innerHTML = `${bodyHtml}
    <button id="smart-switch-btn" type="button" class="smart-switch-btn" ${disabled ? 'disabled' : ''} title="${esc(tip)}" aria-label="${esc(tip)}">
      ${icon('bolt', !disabled)}
      <span>${btnText}</span>
    </button>`;
}

function renderMiniMeter(label, wq, tool, threshold) {
  const hasVal = Boolean(wq && wq.remaining != null);
  const pct = hasVal ? clampPct(wq.remaining) : 0;
  const color = hasVal ? quotaColor(wq.remaining, tool, threshold) : '#9aa6ba';
  const pctText = hasVal ? fmtPct(wq.remaining) : '—';
  return `<div class="mini-meter" title="${esc(label)} ${esc(pctText)}">
    <div class="mini-meter-head">
      <span class="mini-label">${esc(label)}</span>
      <span class="mini-pct numeric" style="color:${color}">${esc(pctText)}</span>
    </div>
    <div class="mini-track" aria-hidden="true"><span class="mini-fill" style="width:${pct}%;background:${color}"></span></div>
  </div>`;
}

function renderAccountList(toolSnap) {
  const accounts = toolSnap.accounts || [];
  const threshold = snapshot?.config?.alert_threshold ?? 10;
  const availableCount = accounts.filter(a => isAvailableAccount(a, activeTool)).length;

  const countEl = byId('available-count');
  if (countEl) {
    countEl.textContent = accounts.length > availableCount
      ? `${availableCount} / ${accounts.length} 可用`
      : `${availableCount} 可用`;
  }

  const sortBtn = byId('sort-btn');
  if (sortBtn) {
    const sortLabel = sortMode === 'quota' ? '额度优先' : '默认顺序';
    sortBtn.innerHTML = `${icon('sort')}<span>${sortLabel}</span>`;
    sortBtn.dataset.sort = sortMode;
    sortBtn.title = `当前：${sortLabel}，点击切换`;
  }

  const showSearch = accounts.length >= 6;
  const searchWrap = byId('search-wrap');
  const searchInput = byId('search-input');
  const searchClear = byId('search-clear');
  if (searchWrap) searchWrap.hidden = !showSearch;
  if (!showSearch && searchQuery) {
    searchQuery = '';
    if (searchInput) searchInput.value = '';
  }
  if (searchClear) {
    searchClear.hidden = !searchQuery;
    searchClear.innerHTML = icon('close');
  }

  const q = showSearch ? searchQuery.trim().toLowerCase() : '';
  const sorted = sortAccounts(accounts, sortMode);
  const filtered = q
    ? sorted.filter(a =>
      String(a.name || '').toLowerCase().includes(q)
      || String(a.kind_label || '').toLowerCase().includes(q))
    : sorted;

  const listEl = byId('account-list');
  if (!listEl) return;

  if (!accounts.length) {
    listEl.innerHTML = `<div class="list-empty">暂无 ${esc(toolSnap.label)} 账号</div>`;
    return;
  }
  if (!filtered.length) {
    listEl.innerHTML = '<div class="list-empty">未找到匹配账号</div>';
    return;
  }

  listEl.innerHTML = filtered.map(a => {
    const statusBadge = a.error
      ? `<span class="row-badge danger" title="${esc(a.error)}">异常</span>`
      : a.stale
        ? '<span class="row-badge warn" title="配额数据已过期">过期</span>'
        : a.dumb
          ? '<span class="row-badge danger" title="疑似降智">降智</span>'
          : '';
    const errLine = a.error ? `<div class="row-error" title="${esc(a.error)}">${esc(a.error)}</div>` : '';
    const actionHtml = a.is_active
      ? `<span class="active-badge" aria-label="当前使用中">${icon('check', true)}<span>当前</span></span>`
      : `<button type="button" class="row-switch-btn" data-switch-id="${esc(a.id)}" ${switching ? 'disabled' : ''} aria-label="切换到 ${esc(a.name)}，切换并重启桌面端" title="切换并重启桌面端">切换</button>`;

    return `<div class="account-row${a.is_active ? ' is-active' : ''}" role="listitem" data-account-id="${esc(a.id)}">
      <div class="row-main">
        <div class="row-title">
          <span class="row-name">${esc(a.name)}</span>
          ${statusBadge}
        </div>
        ${errLine}
      </div>
      <div class="row-right">
        <div class="mini-meters">
          ${renderMiniMeter('5h', a.five_h, activeTool, threshold)}
          ${renderMiniMeter('周', a.weekly, activeTool, threshold)}
        </div>
        <div class="row-action">${actionHtml}</div>
      </div>
    </div>`;
  }).join('');
}

function sumUsage(accounts) {
  const total = { requests: 0, input: 0, output: 0, cache_read: 0 };
  for (const a of accounts || []) {
    const u = a.usage || {};
    total.requests += u.requests || 0;
    total.input += u.input || 0;
    total.output += u.output || 0;
    total.cache_read += u.cache_read || 0;
  }
  return total;
}

function renderUsageSummaryGrid(total) {
  return `<div class="usage-grid">
    <div class="usage-stat"><span class="usage-stat-label">请求</span><span class="usage-stat-val numeric">${esc(fmtNum(total.requests))}</span></div>
    <div class="usage-stat"><span class="usage-stat-label">输入</span><span class="usage-stat-val numeric">${esc(fmtTok(total.input))}</span></div>
    <div class="usage-stat"><span class="usage-stat-label">输出</span><span class="usage-stat-val numeric">${esc(fmtTok(total.output))}</span></div>
    <div class="usage-stat"><span class="usage-stat-label">缓存</span><span class="usage-stat-val numeric">${esc(fmtTok(total.cache_read))}</span></div>
  </div>`;
}

function renderUsageTab() {
  const el = byId('usage-content');
  if (!el) return;
  if (usageLoading && !usageReport) {
    el.innerHTML = '<div class="usage-empty">正在加载今日统计…</div>';
    return;
  }
  if (usageError && !usageReport) {
    el.innerHTML = `<div class="usage-empty">统计加载失败：${esc(usageError)}</div>`;
    return;
  }
  if (!usageReport) {
    el.innerHTML = '<div class="usage-empty">暂无今日统计</div>';
    return;
  }

  const allAccounts = usageReport.accounts || [];
  const allTotal = sumUsage(allAccounts);
  const toolAccounts = allAccounts.filter(a => a.tool === activeTool);
  const toolTotal = sumUsage(toolAccounts);
  const toolLabel = getToolLabel(activeTool);

  const top5 = [...toolAccounts]
    .sort((a, b) =>
      ((b.usage?.requests || 0) - (a.usage?.requests || 0))
      || (((b.usage?.input || 0) + (b.usage?.output || 0)) - ((a.usage?.input || 0) + (a.usage?.output || 0))))
    .slice(0, 5);

  const topListHtml = top5.length
    ? `<div class="usage-top-list">${top5.map((a, i) => {
      const req = fmtNum(a.usage?.requests || 0);
      const tok = fmtTok((a.usage?.input || 0) + (a.usage?.output || 0));
      return `<div class="usage-top-row">
        <div class="usage-top-left">
          <span class="usage-rank numeric">${i + 1}</span>
          <span class="usage-top-name">${esc(a.name)}</span>
        </div>
        <div class="usage-top-vals numeric">
          <span class="usage-top-req">${esc(req)} 次</span>
          <span>${esc(tok)}</span>
        </div>
      </div>`;
    }).join('')}</div>`
    : `<div class="usage-empty">今日暂无 ${esc(toolLabel)} 请求</div>`;

  el.innerHTML = `
    <section class="usage-card" aria-label="今日总计">
      <div class="usage-card-title"><span>今日全部工具</span><span>${esc(fmtNum(allAccounts.length))} 账号</span></div>
      ${renderUsageSummaryGrid(allTotal)}
    </section>
    <section class="usage-card" aria-label="当前工具今日统计">
      <div class="usage-card-title"><span>${esc(toolLabel)} 今日</span><span>${esc(fmtNum(toolAccounts.length))} 账号</span></div>
      ${renderUsageSummaryGrid(toolTotal)}
    </section>
    <section class="usage-card" aria-label="Top 5 账号">
      <div class="usage-card-title"><span>${esc(toolLabel)} Top 5 账号</span><span>请求 / Token</span></div>
      ${topListHtml}
    </section>`;
}

function render() {
  renderHeader();
  renderSubtabs();
  renderErrorBanner();
  const toolSnap = getToolSnapshot(activeTool);
  renderActiveCard(toolSnap);
  renderAccountList(toolSnap);
  if (activeTab === 'usage') renderUsageTab();
}

async function loadSnapshot() {
  try {
    const data = await tauriInvoke('get_tray_snapshot');
    if (data) {
      snapshot = data;
      if (snapshot.tools?.length && !snapshot.tools.some(t => t.tool === activeTool)) {
        activeTool = snapshot.tools[0].tool;
      }
      render();
    }
  } catch (e) {
    panelError = String(e || '加载状态失败');
    renderErrorBanner();
  }
}

async function loadUsage() {
  usageLoading = true;
  usageError = '';
  if (activeTab === 'usage' && !usageReport) renderUsageTab();
  try {
    usageReport = await tauriInvoke('get_usage_report', {
      ...todayBounds(),
      privacy: Boolean(snapshot?.config?.privacy),
    });
  } catch (e) {
    usageError = String(e || '统计加载失败');
  } finally {
    usageLoading = false;
    if (activeTab === 'usage') renderUsageTab();
  }
}

function setTool(tool) {
  if (!tool || tool === activeTool) return;
  activeTool = tool;
  searchQuery = '';
  const searchInput = byId('search-input');
  if (searchInput) searchInput.value = '';
  render();
}

function setTab(tab) {
  if (!tab || tab === activeTab) return;
  activeTab = tab;
  renderSubtabs();
  if (activeTab === 'usage') {
    loadUsage();
  }
}

async function togglePrivacy() {
  if (!snapshot?.config) return;
  panelError = '';
  const nextCfg = { ...snapshot.config, privacy: !snapshot.config.privacy };
  try {
    const saved = await tauriInvoke('set_statusbar_config', { cfg: nextCfg });
    if (saved) snapshot = { ...snapshot, config: saved };
    usageReport = null;
    await loadSnapshot();
    if (activeTab === 'usage') await loadUsage();
  } catch (e) {
    panelError = '隐私模式切换失败：' + e;
    renderErrorBanner();
  }
}

async function refreshAll() {
  if (refreshing) return;
  refreshing = true;
  panelError = '';
  renderHeader();
  try {
    await tauriInvoke('refresh_quota', { id: null });
    await loadSnapshot();
    if (activeTab === 'usage') await loadUsage();
  } catch (e) {
    panelError = '刷新失败：' + e;
    renderErrorBanner();
  } finally {
    refreshing = false;
    renderHeader();
  }
}

async function handleSmartSwitch() {
  if (switching) return;
  const pick = getToolSnapshot(activeTool).pick;
  if (!pick) return;
  switching = true;
  panelError = '';
  render();
  try {
    await tauriInvoke('smart_switch', { tool: activeTool });
    await loadSnapshot();
  } catch (e) {
    panelError = '切换失败：' + e;
    renderErrorBanner();
  } finally {
    switching = false;
    render();
  }
}

async function handleRowSwitch(id) {
  if (!id || switching) return;
  switching = true;
  panelError = '';
  render();
  try {
    await tauriInvoke('switch_profile', { id });
    await loadSnapshot();
  } catch (e) {
    panelError = '切换失败：' + e;
    renderErrorBanner();
  } finally {
    switching = false;
    render();
  }
}

function toggleSort() {
  sortMode = sortMode === 'quota' ? 'default' : 'quota';
  renderAccountList(getToolSnapshot(activeTool));
}

function bindEvents() {
  byId('tool-pills')?.addEventListener('click', e => {
    const btn = e.target?.closest?.('[data-tool]');
    if (btn) setTool(btn.dataset.tool);
  });

  byId('subtabs')?.addEventListener('click', e => {
    const btn = e.target?.closest?.('[data-tab]');
    if (btn) setTab(btn.dataset.tab);
  });

  byId('privacy-btn')?.addEventListener('click', () => togglePrivacy());
  byId('refresh-btn')?.addEventListener('click', () => refreshAll());
  byId('open-main-btn')?.addEventListener('click', () => {
    tauriInvoke('open_settings_cmd')?.catch?.(() => {});
    tauriInvoke('hide_tray_panel')?.catch?.(() => {});
  });

  byId('active-card')?.addEventListener('click', e => {
    const btn = e.target?.closest?.('#smart-switch-btn');
    if (btn && !btn.disabled) handleSmartSwitch();
  });

  byId('sort-btn')?.addEventListener('click', () => toggleSort());

  byId('search-input')?.addEventListener('input', e => {
    searchQuery = e.target?.value || '';
    renderAccountList(getToolSnapshot(activeTool));
  });

  byId('search-clear')?.addEventListener('click', () => {
    searchQuery = '';
    const input = byId('search-input');
    if (input) {
      input.value = '';
      input.focus?.();
    }
    renderAccountList(getToolSnapshot(activeTool));
  });

  byId('account-list')?.addEventListener('click', e => {
    const btn = e.target?.closest?.('[data-switch-id]');
    if (btn && !btn.disabled) handleRowSwitch(btn.dataset.switchId);
  });

  document.addEventListener('keydown', e => {
    if (e.key === 'Escape') {
      tauriInvoke('hide_tray_panel')?.catch?.(() => {});
    }
  });

  tauriListen('state-changed', async () => {
    usageReport = null;
    await loadSnapshot();
    if (activeTab === 'usage') await loadUsage();
  });

  tauriListen('panel-shown', async () => {
    panelError = '';
    await loadSnapshot();
    if (activeTab === 'usage') await loadUsage();
  });
}

function initTrayPanel() {
  bindEvents();
  loadSnapshot();
}

initTrayPanel();
