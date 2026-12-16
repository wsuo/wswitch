const invoke = window.__TAURI__.core.invoke;
const TOOLS = [['codex', 'Codex'], ['claude', 'Claude'], ['google', 'Antigravity']];
const LOGIN_BTN = {
  codex: ['login_chatgpt', '登录账号'],
  google: ['login_google', '登录账号'],
  claude: ['capture_claude', '保存当前登录'],
};
const DIMS = [['h24', '24 小时'], ['d7', '过去 7 天'], ['d30', '过去 30 天']];
const TYPE_LABELS = { api_key:'API Key', oauth_chatgpt:'ChatGPT', oauth_google:'Google', oauth_claude:'Claude 订阅' };
const $ = id => document.getElementById(id);
const icon = (name, selected = false) => `<span class="app-icon${selected ? ' selected' : ''}" aria-hidden="true"><img class="icon-default" src="assets/icons/${name}-default.png" alt=""><img class="icon-selected" src="assets/icons/${name}-selected.png" alt=""></span>`;
function esc(s) { return String(s).replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c])); }
const pending = new Set();
const selected = new Set();
let currentTab = 'codex', currentView = 'main', profiles = [], tokenStats = [];
let warmup = { ids:[], time:'06:00', running:false, last_at:null, last_result:null };
let usageModal = { accountId:null, dim:'h24' };
let toastTimer, menuProfileId, menuTrigger, confirmingDelete, navSignature, loadVersion = 0, loginPending = false, loginSeq = 0;

function toast(msg) {
  clearTimeout(toastTimer);
  $('toast').textContent = msg;
  $('toast').style.display = 'block';
  toastTimer = setTimeout(() => $('toast').style.display = 'none', 5000);
}
function updateBusy() {
  document.querySelectorAll('[data-busy]').forEach(b => {
    const busy = pending.has(b.dataset.busy)
      || (b.dataset.action === 'warmup' && (warmup.running || !warmup.ids.length));
    b.disabled = busy;
    b.setAttribute('aria-busy', String(busy));
  });
  const codex = currentTab === 'codex';
  const claude = currentTab === 'claude';
  $('bulk-button').hidden = !codex;
  $('bulk-button').disabled = !selected.size || pending.has('iq-batch') || warmup.running;
  $('cancel-login-button').hidden = !loginPending;
  $('cancel-login-button').disabled = pending.has('cancel-login');
  $('settings-cancel-login').hidden = !loginPending;
  $('settings-cancel-login').disabled = pending.has('cancel-login');
  $('login-button').textContent = codex ? '导入账号' : (claude && pending.has('capture')) ? '正在保存…' : '+ ' + LOGIN_BTN[currentTab][1];
  $('login-button').disabled = codex ? pending.has('import') : claude ? pending.has('capture') : false;
  $('login-button').setAttribute('aria-haspopup', codex ? 'true' : 'false');
}
async function action(key, task) {
  if (pending.has(key)) return;
  pending.add(key);
  updateBusy();
  try { await task(); }
  catch (e) { toast(String(e)); }
  finally { pending.delete(key); updateBusy(); }
}
function showView(v) {
  closeMenu();
  currentView = v;
  for (const view of ['main', 'settings', 'usage']) {
    $('view-' + view).hidden = view !== v;
    $('view-' + view).style.display = view === v ? 'block' : 'none';
  }
  for (const view of ['settings', 'usage']) {
    $(view + '-nav').classList.toggle('active', v === view);
    $(view + '-nav').setAttribute('aria-current', v === view ? 'page' : 'false');
  }
  updateNav();
  if (v === 'usage') loadUsage();
  else if (v === 'main') render();
}
function updateNav() {
  const signature = currentTab + ':' + currentView;
  if (navSignature === signature) return;
  navSignature = signature;
  $('tabs').innerHTML = TOOLS.map(([key,label]) => `<button class="nav-item${key === currentTab && currentView === 'main' ? ' active' : ''}" data-tool="${key}" aria-current="${key === currentTab && currentView === 'main' ? 'page' : 'false'}" title="${label}">${icon(key)}<span>${label}</span></button>`).join('');
}
$('tabs').addEventListener('click', e => {
  const b = e.target.closest('[data-tool]');
  if (!b) return;
  currentTab = b.dataset.tool;
  showView('main');
});
// Display quantities with Chinese units; retain full integers in the detail view.
function tokenParts(n) {
  for (const [scale, unit] of [[1e8,'亿'],[1e4,'万'],[1e3,'千']]) {
    if (n >= scale) {
      const rounded = Number((n / scale).toFixed(2));
      if (unit === '万' && rounded >= 10000) return { value:'1', unit:'亿' };
      if (unit === '千' && rounded >= 10) return { value:'1', unit:'万' };
      return { value:String(rounded), unit };
    }
  }
  return { value:String(n || 0), unit:'' };
}
function tokenText(n) { const { value, unit } = tokenParts(n); return value + (unit ? ' ' + unit : ''); }

function fmtNum(n) { return (n || 0).toLocaleString(); }
function fmtTok(n) {
  n = n || 0;
  if (n >= 1e6) return (n / 1e6).toFixed(1) + 'M';
  if (n >= 1000) return (n / 1000).toFixed(1) + 'k';
  return String(n);
}
// Only render known complete quota formats; preserve other backend summaries verbatim.
function quotaHtml(p) {
  if (p.quota_error) return `<div class="quota-error">${icon('warning')}<span>查询失败</span><button class="link" data-action="refresh" data-id="${esc(p.id)}" data-busy="refresh-${esc(p.id)}">重试</button><details><summary>原因</summary>${esc(p.quota_error)}</details></div>`;
  const text = p.quota_summary;
  if (!text) return '<span class="muted">—</span>';
  const windows = [...text.matchAll(/(5h|周)(?:-| 剩 )(\d+(?:\.\d+)?)%(?:【([^】]+)】|（([^）]+)）)?/g)];
  const rest = text.replace(/(5h|周)(?:-| 剩 )(\d+(?:\.\d+)?)%(?:【([^】]+)】|（([^）]+)）)?/g, '').replace(/[\s·]/g, '');
  if (windows.length && !rest) return windows.map(([,period,number,compact,human]) => {
    const pct = Number(number);
    return `<div class="quota-line"><span class="quota-period">${period}</span><span class="quota-track" aria-hidden="true"><span class="quota-fill${pct < 20 ? ' low' : ''}" style="width:${Math.min(100, pct)}%"></span></span><span class="quota-number numeric">${number}%</span><span class="reset">${esc(compact || human || '')}</span></div>`;
  }).join('');
  const balance = text.match(/^剩余 ([\d.]+) USD$/);
  if (balance) return `<span class="numeric">${esc(balance[1])}</span> <span class="muted">USD</span>`;
  return `<span class="quota-text">${esc(text)}</span>`;
}
function speedHtml(stat) {
  const sp = stat && stat.speed;
  if (!sp) return '<span class="muted">—</span>';
  const t = new Date(sp.as_of * 1000).toLocaleTimeString('zh-CN', { hour:'2-digit', minute:'2-digit' });
  const tip = sp.live ? `实时（${t}）` : `最近监测于 ${t}`;
  return `<span class="numeric ${sp.live ? 'speed-live' : ''}" title="${tip}">${sp.live ? '' : '~'}${fmtTok(sp.tokens_per_sec)}<span class="muted"> /s</span></span>`;
}
function iqHtml(p) {
  if (p.kind !== 'oauth_chatgpt') return '<span class="muted">—</span>';
  const m = p.iq;
  const id = esc(p.id);
  const testing = pending.has('iq-' + p.id) || pending.has('iq-batch');
  const label = testing ? '检测中…' : !m ? '未测' : m.dumb ? '降智' : '正常';
  const cls = !m ? 'unknown' : m.dumb ? 'dumb' : 'ok';
  const when = m ? new Date(m.at * 1000).toLocaleString('zh-CN', { month:'numeric', day:'numeric', hour:'2-digit', minute:'2-digit' }) : '';
  const tip = m ? `检测于 ${when}${m.sample ? '\n回答：' + m.sample : ''}\n点击重新检测` : '点击检测智力';
  return `<button class="iq-badge ${cls}" data-action="iq" data-id="${id}" data-busy="iq-${id}" data-focus="iq-${id}" title="${esc(tip)}">${label}</button>`;
}
function warmupBarHtml() {
  const on = warmup.ids.length > 0;
  if (!on && !warmup.running) return '';
  const st = warmup.running ? '正在预热…'
    : on ? (warmup.last_at ? `上次 ${warmup.last_at} · ${warmup.last_result || ''}` : `每天预热 ${warmup.ids.length} 个账号`)
    : '';
  return `<div class="warmup-bar"><span class="warmup-label">${icon('clock')}5h 预热</span>
    <span class="time-field">${icon('clock')}<input id="warmup-time" data-focus="warmup-time" aria-label="每日预热时间，24小时制，格式 HH:mm" type="text" inputmode="numeric" maxlength="5" value="${esc(warmup.time)}" ${warmup.running ? 'disabled' : ''}></span>
    <button data-action="warmup" data-busy="warmup" ${warmup.running || !on || pending.has('warmup') ? 'disabled' : ''}>${warmup.running ? '预热中…' : '立即预热'}</button>
    <span class="warmup-status" role="status">${esc(st)}</span></div>`;
}
// ---- 排序：规则叠加（按启用顺序决定优先级）+ 无规则时手动拖动 ----
const SORT_RULES = [['quota','额度最多在前'],['iq','不降智在前']];
let sortRules = {}, dragId = null;
try { sortRules = JSON.parse(localStorage.getItem('sortRules') || '{}') || {}; } catch { sortRules = {}; }
// 可用额度 = 各窗口剩余百分比的最小值（最先见底的那个决定能不能用）；查询失败/无数据排最后
function quotaScore(p) {
  if (p.quota_error || !p.quota_summary) return -1;
  const w = [...p.quota_summary.matchAll(/(?:5h|周)(?:-| 剩 )(\d+(?:\.\d+)?)%/g)].map(m => Number(m[1]));
  return w.length ? Math.min(...w) : -1;
}
// 0 正常 < 1 未测/非 ChatGPT OAuth < 2 降智
function iqRank(p) { return p.kind !== 'oauth_chatgpt' || !p.iq ? 1 : p.iq.dumb ? 2 : 0; }
const SORT_KEYS = { quota: p => -quotaScore(p), iq: iqRank };
const sortAvailable = tool => SORT_RULES.filter(([k]) => k !== 'iq' || tool === 'codex');
function activeRules(tool) { return (sortRules[tool] || []).filter(k => sortAvailable(tool).some(([a]) => a === k)); }
function sortedList(list, tool) {
  const rules = activeRules(tool);
  if (!rules.length) return list;
  return list.map((p, i) => [p, i]).sort((a, b) => {
    for (const k of rules) { const d = SORT_KEYS[k](a[0]) - SORT_KEYS[k](b[0]); if (d) return d; }
    return a[1] - b[1];
  }).map(x => x[0]);
}
function sortBarHtml() {
  const rules = activeRules(currentTab);
  return `<div class="sort-bar" role="group" aria-label="自动排序"><span class="sort-label">自动排序</span>${sortAvailable(currentTab).map(([k,label]) => {
    const n = rules.indexOf(k) + 1;
    return `<button class="sort-chip${n ? ' active' : ''}" data-sort="${k}" aria-pressed="${!!n}">${n ? `<b>${n}</b>` : ''}${label}</button>`;
  }).join('')}</div>`;
}
function toggleSort(key) {
  const cur = activeRules(currentTab);
  sortRules[currentTab] = cur.includes(key) ? cur.filter(k => k !== key) : [...cur, key];
  try { localStorage.setItem('sortRules', JSON.stringify(sortRules)); } catch {}
  render();
}
async function reorderProfiles(fromId, toId, after) {
  const current = profiles.filter(p => p.tool === currentTab).map(p => p.id);
  if (fromId === toId || !current.includes(fromId) || !current.includes(toId)) return;
  const ids = [...current];
  ids.splice(ids.indexOf(fromId), 1);
  ids.splice(ids.indexOf(toId) + (after ? 1 : 0), 0, fromId);
  if (ids.every((id, i) => id === current[i])) return;
  const byId = new Map(profiles.map(p => [p.id, p]));
  let cursor = 0;
  profiles = profiles.map(p => p.tool === currentTab ? byId.get(ids[cursor++]) : p);
  render();
  try { await invoke('reorder_profiles', { tool: currentTab, ids }); }
  catch (e) { toast('排序失败：' + e); }
  await load(); render();
}
function canSelect(p) { return p.kind === 'oauth_chatgpt'; }
function interactionOpen() {
  return dragId !== null || $('profile-menu').matches(':popover-open') || $('import-menu').matches(':popover-open') || $('usage-dialog').open || $('content').contains(document.activeElement);
}
function render() {
  updateNav();
  $('page-title').textContent = TOOLS.find(([key]) => key === currentTab)[1];
  const list = profiles.filter(p => p.tool === currentTab);
  const ordered = sortedList(list, currentTab);
  const drag = !activeRules(currentTab).length && list.length > 1;
  for (const id of [...selected]) if (!profiles.some(p => p.id === id)) selected.delete(id);
  $('account-count').textContent = `${list.length} 个账号` + (selected.size ? ` · 已选 ${selected.size}` : '');
  const isCodex = currentTab === 'codex';
  const root = $('content');
  const focusKey = document.activeElement?.dataset.focus;
  root.innerHTML = (isCodex ? warmupBarHtml() : '') + (list.length > 1 ? sortBarHtml() : '');
  root.setAttribute('aria-busy', 'false');
  if (!list.length) {
    root.innerHTML += `<div class="empty">${icon(currentTab)}<strong>暂无账号</strong><button onclick="showView('settings')">导入或手动添加</button></div>`;
  } else {
    root.innerHTML += `<div class="table-scroll"><table class="accounts${isCodex ? ' codex' : ''}" aria-label="${esc($('page-title').textContent)} 账号">
      <thead><tr>${drag ? '<th class="drag-col" scope="col"></th>' : ''}${isCodex ? `<th class="sel-col" scope="col"><input type="checkbox" data-selall aria-label="全选 ChatGPT 账号" ${list.some(canSelect) && list.filter(canSelect).every(p => selected.has(p.id)) ? 'checked' : ''}></th>` : ''}<th class="name-col" scope="col">账号</th><th class="quota-col" scope="col">剩余额度</th><th class="token-col" scope="col">24h Token ↗</th><th class="speed-col" scope="col">速度</th>${isCodex ? '<th class="iq-col" scope="col">智力</th>' : ''}<th class="action-col" scope="col"><span class="muted">操作</span></th></tr></thead>
      <tbody>${ordered.map(p => {
        const stat = p.account_id ? tokenStats.find(s => s.account_id === p.account_id) : null;
        const id = esc(p.id);
        const stats = `<td>${stat ? `<button class="link token-link numeric" data-action="usage" data-id="${id}" data-focus="usage-${id}" aria-label="查看 ${esc(p.name)} 用量详情"><span title="${fmtNum(stat.h24.input)} Token">${tokenText(stat.h24.input)}<span class="token-unit">入</span></span><span title="${fmtNum(stat.h24.output)} Token">${tokenText(stat.h24.output)}<span class="token-unit">出</span></span></button>` : '<span class="muted">—</span>'}</td><td>${speedHtml(stat)}</td>${isCodex ? `<td>${iqHtml(p)}</td>` : ''}`;
        const sel = !isCodex ? '' : `<td class="sel-col">${canSelect(p) ? `<input type="checkbox" data-select="${id}" data-focus="sel-${id}" aria-label="选择 ${esc(p.name)}" ${selected.has(p.id) ? 'checked' : ''}>` : ''}</td>`;
        return `<tr class="${p.is_active ? 'active' : ''}"${drag ? ` draggable="true" data-row="${id}"` : ''}>${drag ? '<td class="drag-col"><span class="grip" title="拖动排序" aria-hidden="true">⋮⋮</span></td>' : ''}${sel}<td><span class="account-name" title="${esc(p.name)}">${esc(p.name)}</span><div class="account-meta">${p.is_active ? `<span class="current-badge">${icon('check')}当前使用</span>` : ''}<span>${esc((p.kind === 'oauth_google' && p.payload && p.payload.plan) || TYPE_LABELS[p.kind] || p.kind)}</span>${warmup.ids.includes(p.id) ? '<span class="warm-tag">预热</span>' : ''}</div></td>
          <td>${quotaHtml(p)}</td>${stats}<td><div class="row-actions">${p.is_active ? '<span class="using-label">使用中</span>' : `<button data-action="switch" data-id="${id}" data-busy="switch" data-focus="switch-${id}">${pending.has('switch') ? '切换中…' : '切换'}</button>`}<button class="icon-button" data-action="menu" data-id="${id}" data-focus="menu-${id}" aria-label="${esc(p.name)} 的更多操作" aria-haspopup="true" aria-expanded="false">⋯</button></div></td></tr>`;
      }).join('')}</tbody></table></div>`;
  }
  updateBusy();
  // Running is also a backend state, not only an in-flight command.
  const run = root.querySelector('[data-action="warmup"]');
  if (run) run.disabled = warmup.running || !warmup.ids.length || pending.has('warmup');
  if (focusKey) [...root.querySelectorAll('[data-focus]')].find(el => el.dataset.focus === focusKey)?.focus();
}
$('content').addEventListener('click', e => {
  const chip = e.target.closest('[data-sort]');
  if (chip) { toggleSort(chip.dataset.sort); return; }
  const b = e.target.closest('[data-action]');
  if (!b) return;
  const id = b.dataset.id;
  switch (b.dataset.action) {
    case 'switch': sw(id); break;
    case 'refresh': refreshOne(id); break;
    case 'usage': openUsage(profiles.find(p => p.id === id).account_id); break;
    case 'menu': toggleMenu(b, id); break;
    case 'warmup': runWarmup(); break;
    case 'iq': testIq([id]); break;
  }
});
function dragRow(target) {
  const el = target && target.nodeType === 1 ? target : target?.parentElement;
  return el?.closest('tr[data-row]') || null;
}
function clearDropMarks() {
  $('content').querySelectorAll('tr.drop-before,tr.drop-after,tr.dragging').forEach(r => r.classList.remove('drop-before','drop-after','dragging'));
}
$('content').addEventListener('dragstart', e => {
  const row = dragRow(e.target);
  if (!row) return;
  dragId = row.dataset.row;
  e.dataTransfer.effectAllowed = 'move';
  e.dataTransfer.setData('text/plain', dragId);
  row.classList.add('dragging');
});
$('content').addEventListener('dragenter', e => {
  if (dragId !== null && dragRow(e.target)) e.preventDefault();
});
$('content').addEventListener('dragover', e => {
  const row = dragRow(e.target);
  if (dragId === null || !row) return;
  e.preventDefault();
  e.dataTransfer.dropEffect = 'move';
  const r = row.getBoundingClientRect(), after = e.clientY > r.top + r.height / 2;
  clearDropMarks();
  if (row.dataset.row !== dragId) row.classList.add(after ? 'drop-after' : 'drop-before');
  else row.classList.add('dragging');
});
$('content').addEventListener('drop', e => {
  const row = dragRow(e.target);
  if (dragId === null || !row) return;
  e.preventDefault();
  const r = row.getBoundingClientRect(), after = e.clientY > r.top + r.height / 2;
  const from = dragId;
  dragId = null; clearDropMarks();
  reorderProfiles(from, row.dataset.row, after);
});
$('content').addEventListener('dragend', () => { dragId = null; clearDropMarks(); });
$('content').addEventListener('keydown', e => {
  if (e.target.id === 'warmup-time' && e.key === 'Enter') { e.preventDefault(); e.target.blur(); }
});
$('content').addEventListener('change', e => {
  if (e.target.dataset.select) { e.target.checked ? selected.add(e.target.dataset.select) : selected.delete(e.target.dataset.select); render(); return; }
  if (e.target.dataset.selall !== undefined) {
    for (const p of profiles.filter(p => p.tool === currentTab && canSelect(p))) e.target.checked ? selected.add(p.id) : selected.delete(p.id);
    render(); return;
  }
  if (e.target.id === 'warmup-time') saveWarmupTime(e.target.value);
});
async function loadWarmup() { warmup = await invoke('get_warmup_status'); }
async function saveWarmupTime(time) {
  if (!/^(?:[01]\d|2[0-3]):[0-5]\d$/.test(time)) {
    toast('请输入 24 小时制时间，例如 06:00');
    $('warmup-time').value = warmup.time;
    return;
  }
  await action('time', async () => {
    try { await invoke('set_warmup_time', { time }); toast(`预热时间：每天 ${time}`); }
    catch (e) { toast('保存失败：' + e); }
    await loadWarmup(); render();
  });
}
async function runWarmup() {
  await action('warmup', async () => {
    try { await invoke('run_warmup_now'); toast('开始预热：逐个账号发送一次降智探测'); }
    catch (e) { toast('预热失败：' + e); }
    await loadWarmup(); render();
  });
}
async function load() {
  const version = ++loadVersion;
  try {
    const [nextProfiles, nextStats, nextWarmup] = await Promise.all([
      invoke('list_profiles'), invoke('get_token_stats'), invoke('get_warmup_status'),
    ]);
    if (version !== loadVersion) return;
    profiles = nextProfiles; tokenStats = nextStats; warmup = nextWarmup;
    if (!interactionOpen()) render();
  } catch (e) {
    $('content').setAttribute('aria-busy', 'false');
    if (!profiles.length && !interactionOpen()) $('content').innerHTML = '<div class="empty"><strong>账号加载失败</strong><button onclick="load()">重新加载</button></div>';
    toast('加载失败：' + e);
  }
}
async function sw(id) {
  await action('switch', async () => {
    try { await invoke('switch_profile', { id }); toast('已切换'); }
    catch (e) { toast('切换失败：' + e); }
    await load(); render();
  });
  render();
}
async function refreshOne(id) {
  closeMenu();
  await action('refresh-' + id, async () => {
    try { await invoke('refresh_quota', { id }); }
    catch (e) { toast('刷新失败：' + e); }
    await load(); render();
  });
}
async function testIq(ids) {
  const key = ids.length === 1 ? 'iq-' + ids[0] : 'iq-batch';
  await action(key, async () => {
    toast(ids.length === 1 ? '正在检测智力…' : `正在逐个检测 ${ids.length} 个账号的智力…`);
    render();
    try {
      const msgs = [];
      for (const id of ids) msgs.push(await invoke('test_iq', { id }));
      toast(msgs.join('\n'));
    } catch (e) { toast('检测失败：' + e); }
    await load(); render();
  });
}
async function setWarmup(ids, on) {
  await action('warm-batch', async () => {
    try {
      for (const id of ids) await invoke('set_warmup_account', { id, on });
      toast(`${on ? '已加入' : '已移出'}预热：${ids.length} 个账号`);
    } catch (e) { toast('保存失败：' + e); }
    await loadWarmup(); render();
  });
}
function toggleBulkMenu(trigger) {
  const menu = $('profile-menu');
  if (menu.matches(':popover-open') && menuProfileId === 'bulk') { closeMenu(); return; }
  closeMenu();
  menuProfileId = 'bulk'; menuTrigger = trigger; confirmingDelete = null;
  menu.innerHTML = '<button data-menu="bulk-iq">检测智力</button><button data-menu="bulk-warm-on">加入预热</button><button data-menu="bulk-warm-off">移出预热</button><button data-menu="bulk-clear">取消选择</button>';
  menu.showPopover();
  trigger.setAttribute('aria-expanded', 'true');
  positionMenu(menu, trigger);
}
async function refreshAll() {
  await action('refresh', async () => {
    toast('正在刷新额度…');
    try { await invoke('refresh_quota', { id:null }); toast('额度已刷新'); }
    catch (e) { toast('刷新失败：' + e); }
    await load();
  });
}
function closeMenu() {
  for (const id of ['profile-menu', 'import-menu']) {
    if ($(id).matches(':popover-open')) $(id).hidePopover();
  }
}
function positionMenu(menu, trigger) {
  const rect = trigger.getBoundingClientRect();
  const box = menu.getBoundingClientRect();
  menu.style.left = Math.max(8, Math.min(rect.right - box.width, innerWidth - box.width - 8)) + 'px';
  menu.style.top = (rect.bottom + box.height + 8 < innerHeight ? rect.bottom + 5 : Math.max(8, rect.top - box.height - 5)) + 'px';
  menu.querySelector('button').focus();
}
function addAccount() {
  if (currentTab !== 'codex') return login(LOGIN_BTN[currentTab][0]);
  const menu = $('import-menu');
  if (menu.matches(':popover-open')) { closeMenu(); return; }
  closeMenu();
  menu.showPopover();
  $('login-button').setAttribute('aria-expanded', 'true');
  positionMenu(menu, $('login-button'));
}
$('import-menu').addEventListener('toggle', e => {
  if (e.newState === 'closed') $('login-button').setAttribute('aria-expanded', 'false');
});
$('import-menu').addEventListener('click', e => {
  const b = e.target.closest('button');
  if (!b) return;
  closeMenu();
  if (b.dataset.source) doImport(b.dataset.source);
  else login('login_chatgpt');
});
function toggleMenu(trigger, id) {
  const menu = $('profile-menu');
  if (menu.matches(':popover-open') && menuProfileId === id) { closeMenu(); return; }
  closeMenu();
  menuProfileId = id; menuTrigger = trigger; confirmingDelete = null;
  const p = profiles.find(p => p.id === id);
  const cmd = { oauth_chatgpt:'login_chatgpt', oauth_google:'login_google', oauth_claude:'capture_claude' }[p.kind];
  menu.innerHTML = `<button data-menu="refresh">刷新额度</button>${p.kind === 'oauth_chatgpt' ? `<button data-menu="iq">检测智力</button><button data-menu="warm">${warmup.ids.includes(p.id) ? '移出预热' : '加入预热'}</button>` : ''}${cmd ? `<button data-menu="login" data-cmd="${cmd}">${cmd === 'capture_claude' ? '更新登录' : '重新登录'}</button>` : ''}<button class="danger" data-menu="delete">删除账号</button>`;
  menu.showPopover();
  trigger.setAttribute('aria-expanded', 'true');
  positionMenu(menu, trigger);
}
$('profile-menu').addEventListener('toggle', e => {
  if (e.newState === 'closed') { menuTrigger?.setAttribute('aria-expanded', 'false'); confirmingDelete = null; }
});
$('profile-menu').addEventListener('click', async e => {
  const b = e.target.closest('[data-menu]');
  if (!b) return;
  const id = menuProfileId;
  if (id === 'bulk') {
    const ids = [...selected];
    closeMenu();
    switch (b.dataset.menu) {
      case 'bulk-iq': return testIq(ids);
      case 'bulk-warm-on': return setWarmup(ids, true);
      case 'bulk-warm-off': return setWarmup(ids, false);
      case 'bulk-clear': selected.clear(); return render();
    }
    return;
  }
  if (b.dataset.menu === 'refresh') return refreshOne(id);
  if (b.dataset.menu === 'warm') { closeMenu(); return setWarmup([id], !warmup.ids.includes(id)); }
  if (b.dataset.menu === 'iq') { closeMenu(); return testIq([id]); }
  if (b.dataset.menu === 'login') { closeMenu(); return login(b.dataset.cmd, id); }
  if (confirmingDelete !== id) {
    confirmingDelete = id; b.textContent = '确认删除账号？'; b.classList.add('confirming'); return;
  }
  closeMenu();
  await action('delete', async () => {
    try { await invoke('delete_profile', { id }); toast('账号已删除'); }
    catch (e) { toast('删除失败：' + e); }
    await load(); render();
  });
});
async function login(cmd, profileId = null) {
  if (cmd === 'capture_claude') {
    return action('capture', async () => {
      try {
        const name = await invoke(cmd, { profileId });
        toast(`已保存登录：${name}`);
        currentTab = 'claude';
        await load(); showView('main');
      } catch (e) { toast('保存失败：' + e); }
    });
  }
  const seq = ++loginSeq;
  loginPending = true;
  updateBusy();
  toast('请在浏览器完成授权，最长等待 3 分钟');
  try {
    const name = await invoke(cmd, { profileId });
    if (seq !== loginSeq) return;
    toast(`已登录：${name}`);
    currentTab = { login_chatgpt:'codex', login_google:'google' }[cmd];
    await load(); showView('main');
  } catch (e) {
    if (seq !== loginSeq) return;
    const msg = String(e);
    if (!msg.includes('已取消登录')) toast('登录失败：' + msg);
  } finally {
    if (seq === loginSeq) {
      loginPending = false;
      updateBusy();
    }
  }
}
async function cancelLogin() {
  if (!loginPending || pending.has('cancel-login')) return;
  loginSeq++;
  loginPending = false;
  await action('cancel-login', async () => {
    try { await invoke('cancel_login'); } catch {}
    toast('已取消登录');
  });
}
async function doImport(source) {
  await action('import', async () => {
    try {
      const r = await invoke('import_pick', { source });
      toast(`导入完成：新增 ${r.imported}，更新 ${r.updated}，跳过 ${r.skipped}` + (r.notes.length ? '\n' + r.notes.join('\n') : ''));
      if (source === 'sub2api' && r.imported + r.updated > 0) {
        currentTab = 'codex';
        showView('main');
      }
      await load();
    } catch (e) { if (e !== '已取消') toast('导入失败：' + e); }
  });
}
function openUsage(accountId) {
  usageModal = { accountId, dim:'h24' };
  $('um-title').textContent = profiles.find(p => p.account_id === accountId)?.name || '账号用量';
  renderUsageModal(); $('usage-dialog').showModal();
}
function closeUsage() { $('usage-dialog').close(); }
function renderUsageModal() {
  const stat = tokenStats.find(s => s.account_id === usageModal.accountId);
  $('um-tabs').innerHTML = DIMS.map(([key,label]) => `<button class="tab${usageModal.dim === key ? ' active' : ''}" data-dim="${key}" aria-pressed="${usageModal.dim === key}">${label}</button>`).join('');
  const w = stat?.[usageModal.dim];
  $('um-body').innerHTML = w ? [['输入',w.input],['输出',w.output],['缓存读',w.cache_read],['请求数',w.requests]].map(([label,n]) => `<div><span>${label}</span><b title="${fmtNum(n)}${label === '请求数' ? ' 次' : ' Token'}">${label === '请求数' ? fmtNum(n) + ' 次' : tokenText(n) + ' Token'}</b></div>`).join('') : '<div><span>暂无用量记录</span></div>';
  $('um-exact').innerHTML = w ? '<summary>精确数值</summary><dl>' + [['输入',w.input],['输出',w.output],['缓存读',w.cache_read]].map(([label,n]) => `<dt>${label}</dt><dd>${fmtNum(n)} Token</dd>`).join('') + '</dl>' : '';
}
$('um-tabs').addEventListener('click', e => {
  const dim = e.target.dataset.dim;
  if (dim) { usageModal.dim = dim; renderUsageModal(); $('um-tabs').querySelector(`[data-dim="${dim}"]`).focus(); }
});
$('usage-dialog').addEventListener('click', e => {
  if (e.target !== $('usage-dialog')) return;
  const r = e.target.getBoundingClientRect();
  if (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom) closeUsage();
});
document.addEventListener('keydown', e => {
  if (e.key === 'Escape' && $('profile-menu').matches(':popover-open')) { closeMenu(); menuTrigger?.focus(); }
});
// Event updates and polling defer table replacement while a user is interacting.
window.__TAURI__.event.listen('state-changed', () => { if (currentView === 'usage') loadUsage(true); else load(); });
load();
setInterval(() => { if (!document.hidden && currentView === 'main' && !interactionOpen()) load(); }, 5000);
