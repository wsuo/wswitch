document.querySelectorAll('[data-icon]').forEach(el => el.innerHTML = icon(el.dataset.icon));
const USAGE_PERIODS = [['h24','24 小时'],['today','今天'],['d7','近 7 天'],['week','本周'],['month','本月'],['d30','近 30 天']];
const USAGE_TOOLS = [
  ['all', '全部'],
  ['codex', 'Codex'],
  ['claude', 'Claude'],
  ['google', 'Antigravity'],
  ['workbuddy', 'WorkBuddy'],
  ['qoder', 'Qoder'],
  ['gemini_app', 'Gemini'],
];
const REQUEST_ONLY_TOOLS = new Set(['qoder', 'gemini_app']);
const TOOL_COLORS = {
  codex: '#2496fd',
  claude: '#f08243',
  google: '#16a877',
  workbuddy: '#7c6af2',
  qoder: '#e6a23a',
  gemini_app: '#e45893',
  other: '#9aa6ba',
};
const TOOL_LABELS = Object.fromEntries([...USAGE_TOOLS.filter(([k]) => k !== 'all'), ['other', '其他']]);
const STACK_ORDER = ['codex', 'claude', 'google', 'workbuddy', 'qoder', 'gemini_app', 'other'];
let usagePeriod = 'h24', usageTool = 'all', usageChartMetric = 'requests', lastUsageReport = null, usageVersion = 0;
let usageScrolling = false, usageScrollTimer, deferredUsageReport = null, usageAnimation, lastChartKey = null;
const usageCardVersions = new WeakMap();
const CHART_METRICS = [['requests','请求'],['total','总 Token'],['input','输入'],['output','输出'],['cache_read','缓存']];

// Calendar periods use local dates; rolling periods use elapsed seconds, including across DST.
function usageBounds(period, now = new Date()) {
  const end = Math.floor(now.getTime() / 1000) + 1;
  const days = { h24:1, d7:7, d30:30 }[period];
  if (days) return { start:end - 1 - days * 86400, end };
  const start = new Date(now);
  start.setHours(0,0,0,0);
  if (period === 'week') start.setDate(start.getDate() - (start.getDay() + 6) % 7);
  if (period === 'month') start.setDate(1);
  return { start:Math.floor(start.getTime() / 1000), end };
}
function renderTools() {
  $('usage-tools').innerHTML = USAGE_TOOLS.map(([key,label]) => `<button data-usage-tool="${key}" class="${key === usageTool ? 'active' : ''}" aria-pressed="${key === usageTool}">${label}</button>`).join('');
}
function renderPeriods() {
  if ($('usage-periods').children.length) {
    $('usage-periods').querySelectorAll('[data-usage-period]').forEach(button => {
      const selected = button.dataset.usagePeriod === usagePeriod;
      button.classList.toggle('active', selected);
      button.setAttribute('aria-pressed', String(selected));
    });
    return;
  }
  $('usage-periods').innerHTML = USAGE_PERIODS.map(([key,label]) => `<button data-usage-period="${key}" class="${key === usagePeriod ? 'active' : ''}" aria-pressed="${key === usagePeriod}">${label}</button>`).join('');
}
function formatRange(start, end) {
  const format = ts => new Date(ts * 1000).toLocaleString('zh-CN', { month:'2-digit', day:'2-digit', hour:'2-digit', minute:'2-digit', hour12:false });
  return `${format(start)} — ${format(end - 1)}`;
}
function metricHtml(label, n, request = false) {
  const { value, unit } = request ? { value:fmtNum(n), unit:'次' } : tokenParts(n);
  return `<span class="metric-label">${label}</span><span class="metric-value" title="${fmtNum(n)} ${request ? '次' : 'Token'}">${value}<span class="metric-unit">${unit}</span></span>`;
}
const METRICS = [['输入 Token','input'],['输出 Token','output'],['缓存读取','cache_read'],['请求数','requests']];
function replaceChanged(element, html) {
  if (element.innerHTML !== html) element.innerHTML = html;
}
function bucketUsage(point) {
  if (usageTool !== 'all') return point.by_tool?.[usageTool] || { input:0, output:0, cache_read:0, requests:0 };
  const sum = { input:0, output:0, cache_read:0, requests:0 };
  for (const u of Object.values(point.by_tool || {})) {
    sum.input += u.input || 0;
    sum.output += u.output || 0;
    sum.cache_read += u.cache_read || 0;
    sum.requests += u.requests || 0;
  }
  return sum;
}
function metricValue(u, metric) {
  return metric === 'total' ? (u.input || 0) + (u.output || 0) : (u[metric] || 0);
}
function bucketSegments(point, metric) {
  const byTool = point.by_tool || {};
  if (usageTool !== 'all') {
    const val = metricValue(byTool[usageTool] || {}, metric);
    return val > 0 ? [{ tool: usageTool, val }] : [];
  }
  const segs = [];
  for (const tool of STACK_ORDER) {
    const val = byTool[tool] ? metricValue(byTool[tool], metric) : 0;
    if (val > 0) segs.push({ tool, val });
  }
  for (const [tool, u] of Object.entries(byTool)) {
    if (STACK_ORDER.includes(tool)) continue;
    const val = metricValue(u, metric);
    if (val > 0) segs.push({ tool, val });
  }
  return segs;
}
function niceChartMax(maxVal, isReq) {
  if (maxVal <= 0) return isReq ? 4 : 1000;
  const exp = Math.pow(10, Math.floor(Math.log10(maxVal)));
  const frac = maxVal / exp;
  const nice = [1, 1.2, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].find(n => n >= frac) || 10;
  return Math.ceil(nice * exp);
}
function formatAxisTick(v, isReq) {
  if (!v) return '0';
  return isReq ? fmtNum(v) : tokenText(v);
}
function formatBucketTime(ts, granularity, full = false) {
  const d = new Date(ts * 1000);
  const mm = String(d.getMonth() + 1).padStart(2, '0');
  const dd = String(d.getDate()).padStart(2, '0');
  const hh = String(d.getHours()).padStart(2, '0');
  if (granularity === 'hour') return full ? `${mm}-${dd} ${hh}:00` : `${hh}:00`;
  return full ? `${d.getFullYear()}-${mm}-${dd}` : `${mm}-${dd}`;
}
function renderChart(report) {
  const el = $('usage-chart');
  if (!report?.series?.length || !report.accounts.length) {
    el.hidden = true;
    if (el.innerHTML) el.innerHTML = '';
    lastChartKey = null;
    return;
  }
  const chartKey = JSON.stringify([usageTool, usageChartMetric, report.granularity, report.series]);
  el.hidden = false;
  if (chartKey === lastChartKey) return;
  lastChartKey = chartKey;

  const isReq = usageChartMetric === 'requests';
  const gran = report.granularity === 'hour' ? 'hour' : 'day';
  const points = report.series.map(p => {
    const u = bucketUsage(p);
    const segs = bucketSegments(p, usageChartMetric);
    return { ts:p.ts, u, segs, val:metricValue(u, usageChartMetric) };
  });
  const activeTools = new Set();
  if (usageTool === 'all') points.forEach(p => p.segs.forEach(s => activeTools.add(s.tool)));
  const legendTools = [...STACK_ORDER, ...[...activeTools].filter(t => !STACK_ORDER.includes(t))].filter(t => activeTools.has(t));
  const maxVal = Math.max(0, ...points.map(p => p.val));
  const ceil = niceChartMax(maxVal, isReq);
  const n = points.length;
  const stride = n <= 10 ? 1 : Math.ceil(n / 8);
  const showLabel = i => i === 0 || i === n - 1 || (i % stride === 0 && (n - 1 - i) >= Math.ceil(stride / 2));

  const title = gran === 'hour' ? '每小时趋势' : '每日趋势';
  const legendHtml = legendTools.length ? `<div class="chart-legend" aria-label="工具图例">${legendTools.map(t => `<span class="chart-legend-item"><i style="background:${TOOL_COLORS[t] || TOOL_COLORS.other}"></i>${esc(TOOL_LABELS[t] || t)}</span>`).join('')}</div>` : '';
  const metricBtns = CHART_METRICS.map(([k, label]) => `<button data-chart-metric="${k}" class="${k === usageChartMetric ? 'active' : ''}" aria-pressed="${k === usageChartMetric}">${label}</button>`).join('');
  const yTicks = [ceil, Math.round(ceil / 2), 0].map(v => `<span>${esc(formatAxisTick(v, isReq))}</span>`).join('');
  const cols = points.map((p, i) => {
    const pct = ceil > 0 ? (p.val / ceil) * 100 : 0;
    const h = p.val > 0 ? Math.max(2, pct).toFixed(2) : '0';
    const tipAlign = i <= 1 ? ' tip-left' : i >= n - 2 ? ' tip-right' : '';
    const fullTime = formatBucketTime(p.ts, gran, true);
    const shortTime = formatBucketTime(p.ts, gran, false);
    const valStr = isReq ? `${fmtNum(p.val)} 次` : `${tokenText(p.val)} Token`;
    const segsHtml = p.segs.map(s => `<span class="chart-seg" style="flex:${s.val} 0 0;background:${TOOL_COLORS[s.tool] || TOOL_COLORS.other}"></span>`).join('');
    const toolTipHtml = usageTool === 'all' && p.segs.length ? `<dl class="chart-tip-tools">${[...p.segs].sort((a, b) => b.val - a.val).map(s => `<dt><i style="background:${TOOL_COLORS[s.tool] || TOOL_COLORS.other}"></i>${esc(TOOL_LABELS[s.tool] || s.tool)}</dt><dd>${esc(isReq ? `${fmtNum(s.val)} 次` : tokenText(s.val))}</dd>`).join('')}</dl>` : '';
    return `<div class="chart-col${p.val === 0 ? ' is-zero' : ''}" tabindex="0" aria-label="${esc(fullTime)} ${esc(valStr)}">
      <div class="chart-bar-wrap"><div class="chart-bar" style="height:${h}%">${segsHtml}</div></div>
      <span class="chart-x">${showLabel(i) ? esc(shortTime) : ''}</span>
      <div class="chart-tip${tipAlign}" role="tooltip">
        <div class="chart-tip-time">${esc(fullTime)}</div>
        <dl>
          <dt>输入</dt><dd>${esc(tokenText(p.u.input))}</dd>
          <dt>输出</dt><dd>${esc(tokenText(p.u.output))}</dd>
          <dt>缓存</dt><dd>${esc(tokenText(p.u.cache_read))}</dd>
          <dt>请求</dt><dd>${esc(fmtNum(p.u.requests))} 次</dd>
        </dl>${toolTipHtml}
      </div>
    </div>`;
  }).join('');

  replaceChanged(el, `<div class="chart-head"><div class="chart-title-group"><h2>${title}</h2>${legendHtml}</div><div class="period-buttons" role="group" aria-label="图表指标">${metricBtns}</div></div><div class="chart-body"><div class="chart-y" aria-hidden="true">${yTicks}</div><div class="chart-plot"><div class="chart-grid" aria-hidden="true"><span></span><span></span><span></span></div><div class="chart-bars">${cols}</div></div></div>`);
}
function renderUsage(full) {
  lastUsageReport = full;
  const report = { ...full, accounts: full.accounts.filter(a => usageTool === 'all' || a.tool === usageTool) };
  const root = $('monitor-stats');
  const openIds = new Set([...root.querySelectorAll('details[open]')].map(el => el.dataset.account));
  const total = { input:0, output:0, cache_read:0, requests:0 };
  for (const a of report.accounts) for (const [,key] of METRICS) total[key] += a.usage[key];
  $('usage-range').textContent = formatRange(report.start, report.end);
  replaceChanged($('usage-summary'), METRICS.map(([label,key]) => `<div class="summary-metric">${metricHtml(label,total[key],key === 'requests')}</div>`).join(''));
  renderChart(report);
  $('usage-accounts-count').textContent = `${report.accounts.length} 个账号 · ${fmtNum(total.requests)} 次请求`;
  if (!report.accounts.length) {
    replaceChanged(root, '<div class="empty"><strong>此时间范围内暂无请求记录</strong></div>');
    return;
  }
  const cards = new Map([...root.querySelectorAll(':scope > .usage-account')].map(card => [card.dataset.account,card]));
  for (const child of [...root.children]) if (!child.classList.contains('usage-account')) child.remove();
  report.accounts.forEach((a,index) => {
    const key = a.account_id || '';
    let card = cards.get(key);
    if (!card) {
      card = document.createElement('article');
      card.className = 'usage-account';
      card.dataset.account = key;
    }
    const fingerprint = JSON.stringify([a.name,a.tool,usageTool,a.usage]);
    if (usageCardVersions.get(card) !== fingerprint) {
      replaceChanged(card, `<h3>${esc(a.name)}${a.tool && usageTool === 'all' ? `<span class="tool-tag">${esc(USAGE_TOOLS.find(([k]) => k === a.tool)?.[1] || a.tool)}</span>` : ''}</h3><div class="usage-metrics">${METRICS.map(([label,k]) => `<div class="usage-metric">${metricHtml(label,a.usage[k],k === 'requests')}</div>`).join('')}</div><details class="metric-detail" data-account="${esc(key)}" ${openIds.has(key) ? 'open' : ''}><summary>精确数值</summary><dl>${METRICS.map(([label,k]) => `<dt>${label}</dt><dd>${fmtNum(a.usage[k])} ${k === 'requests' ? '次' : 'Token'}</dd>`).join('')}</dl></details>`);
      usageCardVersions.set(card,fingerprint);
    }
    if (root.children[index] !== card) root.insertBefore(card, root.children[index] || null);
    cards.delete(key);
  });
  cards.forEach(card => card.remove());
}
function setUsageLoading(loading) {
  $('usage-results').setAttribute('aria-busy', String(loading));
  $('usage-results').classList.toggle('is-loading', loading);
  $('usage-feedback').textContent = loading ? `正在更新${USAGE_PERIODS.find(([key]) => key === usagePeriod)[1]}…` : '';
}
function flushUsageReport() {
  if (usageScrolling || document.hidden || !deferredUsageReport) return;
  const update = deferredUsageReport;
  deferredUsageReport = null;
  requestAnimationFrame(() => {
    if (update.version !== usageVersion) return;
    if (usageScrolling) { deferredUsageReport = update; return; }
    renderUsage(update.report);
    setUsageLoading(false);
    usageAnimation?.cancel();
    if (update.animate && currentView === 'usage' && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
      usageAnimation = $('usage-results').animate([{opacity:0.65,transform:'translateY(4px)'},{opacity:1,transform:'translateY(0)'}], {duration:180,easing:'cubic-bezier(.2,.7,.2,1)'});
    }
  });
}
function queueUsageReport(report, version, animate) {
  deferredUsageReport = { report, version, animate };
  flushUsageReport();
}
document.addEventListener('scroll', () => {
  if (currentView !== 'usage') return;
  usageScrolling = true;
  clearTimeout(usageScrollTimer);
  usageScrollTimer = setTimeout(() => { usageScrolling = false; flushUsageReport(); },120);
}, {capture:true,passive:true});
document.addEventListener('visibilitychange', () => { if (!document.hidden) flushUsageReport(); });
async function loadUsageReport(quiet = false) {
  const version = ++usageVersion;
  const bounds = usageBounds(usagePeriod);
  pending.add('usage-refresh'); updateBusy();
  deferredUsageReport = null;
  if (!quiet) setUsageLoading(true);
  try {
    const report = await invoke('get_usage_report', bounds);
    if (version !== usageVersion) return;
    queueUsageReport(report, version, !quiet);
  } catch (e) {
    if (version !== usageVersion) return;
    setUsageLoading(false);
    $('usage-summary').innerHTML = '';
    $('usage-chart').hidden = true;
    $('usage-chart').innerHTML = '';
    lastChartKey = null;
    $('usage-accounts-count').textContent = '';
    $('monitor-stats').innerHTML = '<div class="empty"><strong>统计加载失败</strong><button onclick="loadUsageReport()">重新加载</button></div>';
    toast('统计加载失败：' + e);
  } finally {
    if (version === usageVersion) {
      pending.delete('usage-refresh'); updateBusy();
    }
  }
}
function loadUsage(quiet = false) { return loadUsageReport(quiet); }
$('usage-tools').addEventListener('click', e => {
  const button = e.target.closest('[data-usage-tool]');
  if (!button || button.dataset.usageTool === usageTool) return;
  usageTool = button.dataset.usageTool;
  if (REQUEST_ONLY_TOOLS.has(usageTool)) usageChartMetric = 'requests';
  renderTools();
  $('usage-tools').querySelector(`[data-usage-tool="${usageTool}"]`).focus();
  if (lastUsageReport) renderUsage(lastUsageReport);
});
$('usage-periods').addEventListener('click', e => {
  const button = e.target.closest('[data-usage-period]');
  if (!button) return;
  if (button.dataset.usagePeriod === usagePeriod) return;
  usagePeriod = button.dataset.usagePeriod;
  renderPeriods();
  $('usage-periods').querySelector(`[data-usage-period="${usagePeriod}"]`).focus();
  loadUsageReport();
});
$('usage-chart').addEventListener('click', e => {
  const button = e.target.closest('[data-chart-metric]');
  if (!button || button.dataset.chartMetric === usageChartMetric) return;
  usageChartMetric = button.dataset.chartMetric;
  if (lastUsageReport) renderUsage(lastUsageReport);
  $('usage-chart').querySelector(`[data-chart-metric="${usageChartMetric}"]`)?.focus();
});
async function syncFloatButton() {
  const btn = $('float-widget-btn');
  if (!btn) return;
  try {
    const state = await invoke('get_float_state');
    const open = Boolean(state?.open);
    btn.classList.toggle('active', open);
    btn.setAttribute('aria-pressed', String(open));
  } catch {}
}
async function toggleFloatWidget() {
  try {
    const open = await invoke('toggle_float_widget', { tool: usageTool });
    const btn = $('float-widget-btn');
    if (btn) {
      btn.classList.toggle('active', Boolean(open));
      btn.setAttribute('aria-pressed', String(Boolean(open)));
    }
  } catch (e) {
    toast('悬浮窗切换失败：' + e);
  }
}
renderTools(); renderPeriods(); syncFloatButton();
window.__TAURI__?.event?.listen?.('float-changed', () => syncFloatButton());
setInterval(() => {
  if (!document.hidden && !usageScrolling && currentView === 'usage' && !pending.has('usage-refresh') && !$('monitor-stats').contains(document.activeElement)) loadUsageReport(true);
},30000);
