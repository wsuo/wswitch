const { test } = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const vm = require('node:vm');

function loadFixture() {
  return JSON.parse(readFileSync('tests/fixtures/tray_snapshot.json', 'utf8'));
}

function createPanelHarness(overrides = {}) {
  const nodes = new Map();
  const docListeners = new Map();
  const tauriListeners = new Map();
  const calls = [];

  const makeNode = (id = '') => {
    const listeners = new Map();
    const attrs = new Map();
    const classes = new Set();
    let html = '';
    const node = {
      id,
      hidden: false,
      disabled: false,
      value: '',
      textContent: '',
      title: '',
      dataset: {},
      style: {},
      classList: {
        toggle(name, force) {
          const on = force === undefined ? !classes.has(name) : Boolean(force);
          if (on) classes.add(name);
          else classes.delete(name);
        },
        contains(name) {
          return classes.has(name);
        },
      },
      setAttribute(k, v) {
        attrs.set(k, String(v));
      },
      getAttribute(k) {
        return attrs.get(k) ?? null;
      },
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type).push(fn);
      },
      dispatch(type, event = {}) {
        const list = listeners.get(type) || [];
        for (const fn of list) fn(event);
      },
      querySelectorAll() {
        return [];
      },
      querySelector() {
        return null;
      },
      focus() {},
    };
    Object.defineProperty(node, 'innerHTML', {
      get() { return html; },
      set(v) { html = String(v); },
    });
    return node;
  };

  const fixture = loadFixture();
  const responses = {
    get_tray_snapshot: () => structuredClone(fixture),
    get_usage_report: () => ({
      start: 1800000000,
      end: 1800036000,
      granularity: 'hour',
      series: [],
      accounts: [
        { account_id: 'cx-1', name: 'alpha@example.com', tool: 'codex', usage: { input: 1200, output: 300, cache_read: 5000, requests: 12 } },
        { account_id: 'cx-2', name: 'beta@example.com', tool: 'codex', usage: { input: 2400, output: 600, cache_read: 1000, requests: 25 } },
        { account_id: 'cl-1', name: 'claude@example.com', tool: 'claude', usage: { input: 800, output: 200, cache_read: 400, requests: 5 } },
      ],
    }),
    set_statusbar_config: ({ cfg }) => cfg,
    smart_switch: ({ tool }) => `switched:${tool}`,
    switch_profile: () => null,
    refresh_quota: () => null,
    open_settings_cmd: () => null,
    hide_tray_panel: () => null,
    ...overrides,
  };

  const context = vm.createContext({
    console,
    Date,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    JSON,
    Set,
    Map,
    setTimeout,
    clearTimeout,
    window: {
      __TAURI__: {
        core: {
          invoke: async (cmd, args) => {
            calls.push([cmd, args]);
            const handler = responses[cmd];
            return typeof handler === 'function' ? handler(args) : handler;
          },
        },
        event: {
          listen: (evt, fn) => {
            if (!tauriListeners.has(evt)) tauriListeners.set(evt, []);
            tauriListeners.get(evt).push(fn);
          },
        },
      },
    },
    document: {
      getElementById(id) {
        if (!nodes.has(id)) nodes.set(id, makeNode(id));
        return nodes.get(id);
      },
      addEventListener(type, fn) {
        if (!docListeners.has(type)) docListeners.set(type, []);
        docListeners.get(type).push(fn);
      },
    },
  });
  context.window.window = context.window;

  vm.runInContext(readFileSync('src/shared.js', 'utf8'), context);
  vm.runInContext(readFileSync('src/tray.js', 'utf8'), context);

  return {
    context,
    nodes,
    calls,
    responses,
    run: code => vm.runInContext(code, context),
    emitDoc: (type, evt) => {
      for (const fn of docListeners.get(type) || []) fn(evt);
    },
    emitTauri: async (evt, payload) => {
      for (const fn of tauriListeners.get(evt) || []) await fn({ payload });
    },
    flush: () => new Promise(r => setTimeout(r, 0)),
  };
}

test('tray popover uses zero inline SVG and renders fixture snapshot cleanly', async () => {
  const htmlFile = readFileSync('src/tray.html', 'utf8');
  const jsFile = readFileSync('src/tray.js', 'utf8');
  assert.doesNotMatch(htmlFile, /<svg/i);
  assert.doesNotMatch(jsFile, /<svg/i);

  const h = createPanelHarness();
  await h.flush();

  const pills = h.nodes.get('tool-pills').innerHTML;
  assert.match(pills, /Codex/);
  assert.match(pills, /Claude/);
  assert.match(pills, /Antigravity/);
  assert.match(pills, /assets\/icons\/codex-selected\.png/);

  const card = h.nodes.get('active-card').innerHTML;
  assert.match(card, /alpha@example\.com/);
  assert.match(card, /ChatGPT/);
  assert.match(card, /12%/);
  assert.match(card, /75%/);
  assert.match(card, /切到 beta@example\.com · 88%/);
  assert.match(card, /切换并重启桌面端/);
  assert.doesNotMatch(card, /id="smart-switch-btn"[^>]*disabled/);

  assert.equal(h.nodes.get('available-count').textContent, '2 可用');
  assert.equal(h.nodes.get('search-wrap').hidden, true);

  const list = h.nodes.get('account-list').innerHTML;
  assert.match(list, /当前/);
  assert.match(list, /data-switch-id="cx-2"/);
  assert.match(list, /切换并重启桌面端/);
  assert.doesNotMatch(list, /<svg/i);
});

test('tray popover tool switching updates active card and disables smart-switch when pick is null', async () => {
  const h = createPanelHarness();
  await h.flush();

  h.run(`setTool('claude')`);
  const claudeCard = h.nodes.get('active-card').innerHTML;
  assert.match(claudeCard, /claude@example\.com/);
  assert.match(claudeCard, /Claude 订阅/);
  assert.match(claudeCard, /64%/);
  assert.match(claudeCard, /80%/);
  assert.match(claudeCard, /暂无可切账号/);
  assert.match(claudeCard, /id="smart-switch-btn"[^>]*disabled/);

  // Clicking disabled smart-switch does not invoke smart_switch
  const beforeCalls = h.calls.length;
  h.nodes.get('active-card').dispatch('click', {
    target: { closest: sel => (sel === '#smart-switch-btn' ? { disabled: true } : null) },
  });
  await h.flush();
  assert.equal(h.calls.length, beforeCalls);

  // Switch to Antigravity (empty)
  h.run(`setTool('google')`);
  assert.match(h.nodes.get('active-card').innerHTML, /暂无激活的 Antigravity 账号/);
  assert.match(h.nodes.get('account-list').innerHTML, /暂无 Antigravity 账号/);
});

test('tray popover shows search when >=6 accounts and filters accounts', async () => {
  const fixture = loadFixture();
  const sixAccounts = Array.from({ length: 6 }, (_, i) => ({
    id: `cx-${i + 1}`,
    tool: 'codex',
    name: i === 4 ? 'needle-target@example.com' : `user${i + 1}@example.com`,
    kind_label: 'ChatGPT',
    is_active: i === 0,
    sort_index: i,
    five_h: { remaining: 90 - i * 10, reset_at: 1800010000 },
    weekly: { remaining: 80, reset_at: 1800500000 },
    display_pct: 80,
    effective_pct: 90 - i * 10,
    summary: '',
    error: null,
    fetched_at: 1800000000,
    stale: false,
    dumb: false,
  }));
  fixture.tools[0].accounts = sixAccounts;

  const h = createPanelHarness({
    get_tray_snapshot: () => structuredClone(fixture),
  });
  await h.flush();

  assert.equal(h.nodes.get('search-wrap').hidden, false);

  h.nodes.get('search-input').value = 'needle';
  h.nodes.get('search-input').dispatch('input', { target: { value: 'needle' } });

  const listHtml = h.nodes.get('account-list').innerHTML;
  assert.match(listHtml, /needle-target@example\.com/);
  assert.doesNotMatch(listHtml, /user1@example\.com/);
});

test('tray popover sort toggling switches between quota-first and default order', async () => {
  const h = createPanelHarness();
  await h.flush();

  // Default sortMode is 'quota': beta (88%) before alpha (12%)
  let listHtml = h.nodes.get('account-list').innerHTML;
  assert.ok(listHtml.indexOf('beta@example.com') < listHtml.indexOf('alpha@example.com'));
  assert.match(h.nodes.get('sort-btn').innerHTML, /额度优先/);

  h.nodes.get('sort-btn').dispatch('click');
  listHtml = h.nodes.get('account-list').innerHTML;
  assert.ok(listHtml.indexOf('alpha@example.com') < listHtml.indexOf('beta@example.com'));
  assert.match(h.nodes.get('sort-btn').innerHTML, /默认顺序/);
});

test('tray popover smart-switch and explicit row switch button invoke expected IPC without whole-row click', async () => {
  const h = createPanelHarness();
  await h.flush();

  // Clicking row background (no [data-switch-id] ancestor) must NOT switch
  h.nodes.get('account-list').dispatch('click', {
    target: { closest: () => null },
  });
  await h.flush();
  assert.ok(!h.calls.some(([cmd]) => cmd === 'switch_profile'));

  // Clicking explicit row switch button invokes switch_profile
  h.nodes.get('account-list').dispatch('click', {
    target: { closest: sel => (sel === '[data-switch-id]' ? { dataset: { switchId: 'cx-2' }, disabled: false } : null) },
  });
  await h.flush();
  const switchCall = h.calls.find(([cmd]) => cmd === 'switch_profile');
  assert.deepEqual(JSON.parse(JSON.stringify(switchCall)), ['switch_profile', { id: 'cx-2' }]);

  // Clicking enabled smart-switch button invokes smart_switch
  h.nodes.get('active-card').dispatch('click', {
    target: { closest: sel => (sel === '#smart-switch-btn' ? { disabled: false } : null) },
  });
  await h.flush();
  const smartCall = h.calls.find(([cmd]) => cmd === 'smart_switch');
  assert.deepEqual(JSON.parse(JSON.stringify(smartCall)), ['smart_switch', { tool: 'codex' }]);
});

test('tray popover 今日 tab fetches today usage and renders top 5 escaped accounts for active tool', async () => {
  const accounts = Array.from({ length: 7 }, (_, i) => ({
    account_id: `cx-${i + 1}`,
    name: i === 0 ? 'top<img src=x onerror=xss>@example.com' : `acct-${i + 1}@example.com`,
    tool: 'codex',
    usage: { input: 1000 * (7 - i), output: 500, cache_read: 200, requests: (7 - i) * 10 },
  }));
  accounts.push({
    account_id: 'cl-1',
    name: 'claude-only@example.com',
    tool: 'claude',
    usage: { input: 9999, output: 1111, cache_read: 500, requests: 99 },
  });

  const h = createPanelHarness({
    get_usage_report: () => ({
      start: 1800000000,
      end: 1800036000,
      granularity: 'hour',
      series: [],
      accounts,
    }),
  });
  await h.flush();

  h.run(`setTab('usage')`);
  await h.flush();

  const reportCall = h.calls.find(([cmd]) => cmd === 'get_usage_report');
  assert.ok(reportCall);
  assert.equal(typeof reportCall[1].start, 'number');
  assert.equal(typeof reportCall[1].end, 'number');
  assert.ok(reportCall[1].end > reportCall[1].start);
  assert.equal(reportCall[1].privacy, false);

  const html = h.nodes.get('usage-content').innerHTML;
  assert.match(html, /今日全部工具/);
  assert.match(html, /Codex 今日/);
  assert.match(html, /Codex Top 5 账号/);
  // Top 5 present, 6th/7th codex accounts excluded, claude excluded from codex top 5
  assert.match(html, /top&lt;img src=x onerror=xss&gt;@example\.com/);
  assert.doesNotMatch(html, /<img src=x/);
  assert.match(html, /acct-5@example\.com/);
  assert.doesNotMatch(html, /acct-6@example\.com/);
  assert.doesNotMatch(html, /acct-7@example\.com/);
  assert.doesNotMatch(html, /claude-only@example\.com/);
});

test('tray popover escapes XSS in account names, kind labels, and errors', async () => {
  const fixture = loadFixture();
  fixture.tools[0].active.name = '<img src=x onerror=bad>';
  fixture.tools[0].active.kind_label = '<script>evil()</script>';
  fixture.tools[0].active.error = '<svg onload=boom>';
  fixture.tools[0].accounts[0].name = '<img src=x onerror=bad>';
  fixture.tools[0].accounts[0].error = '<script>err()</script>';

  const h = createPanelHarness({
    get_tray_snapshot: () => structuredClone(fixture),
  });
  await h.flush();

  const card = h.nodes.get('active-card').innerHTML;
  assert.match(card, /&lt;img src=x onerror=bad&gt;/);
  assert.match(card, /&lt;script&gt;evil\(\)&lt;\/script&gt;/);
  assert.match(card, /&lt;svg onload=boom&gt;/);
  assert.doesNotMatch(card, /<img src=x|<script>|<svg/i);

  const list = h.nodes.get('account-list').innerHTML;
  assert.match(list, /&lt;img src=x onerror=bad&gt;/);
  assert.match(list, /&lt;script&gt;err\(\)&lt;\/script&gt;/);
  assert.doesNotMatch(list, /<img src=x|<script>/i);
});

test('tray popover handles Escape key, panel-shown/state-changed events, privacy, refresh, and open main', async () => {
  const h = createPanelHarness();
  await h.flush();

  h.emitDoc('keydown', { key: 'Escape' });
  assert.ok(h.calls.some(([cmd]) => cmd === 'hide_tray_panel'));

  h.nodes.get('privacy-btn').dispatch('click');
  await h.flush();
  const cfgCall = h.calls.find(([cmd]) => cmd === 'set_statusbar_config');
  assert.ok(cfgCall);
  assert.equal(cfgCall[1].cfg.privacy, true);

  h.nodes.get('refresh-btn').dispatch('click');
  await h.flush();
  const refreshCall = h.calls.find(([cmd]) => cmd === 'refresh_quota');
  assert.deepEqual(JSON.parse(JSON.stringify(refreshCall)), ['refresh_quota', { id: null }]);

  h.nodes.get('open-main-btn').dispatch('click');
  assert.ok(h.calls.some(([cmd]) => cmd === 'open_settings_cmd'));

  const beforeEvents = h.calls.length;
  h.run(`setTab('usage')`);
  await h.flush();
  const afterTab = h.calls.length;
  await h.emitTauri('panel-shown');
  await h.flush();
  const eventCmds = h.calls.slice(afterTab).map(([cmd]) => cmd);
  assert.ok(eventCmds.includes('get_tray_snapshot'));
  assert.ok(eventCmds.includes('get_usage_report'));
  assert.ok(beforeEvents < h.calls.length);
});

test('tray popover passes privacy=true to get_usage_report when privacy is enabled and reloads usage on toggle/state-changed', async () => {
  const fixture = loadFixture();
  let privacyState = true;
  const h = createPanelHarness({
    get_tray_snapshot: () => {
      const snap = structuredClone(fixture);
      snap.config.privacy = privacyState;
      return snap;
    },
    set_statusbar_config: ({ cfg }) => {
      privacyState = cfg.privacy;
      return cfg;
    },
  });
  await h.flush();

  h.run(`setTab('usage')`);
  await h.flush();

  const firstUsage = h.calls.filter(([cmd]) => cmd === 'get_usage_report').at(-1);
  assert.ok(firstUsage);
  assert.equal(firstUsage[1].privacy, true);

  // Toggle privacy off while on 今日 tab -> invalidates usageReport and reloads with privacy: false
  const beforeToggle = h.calls.length;
  h.nodes.get('privacy-btn').dispatch('click');
  await h.flush();
  const afterToggleUsage = h.calls.slice(beforeToggle).filter(([cmd]) => cmd === 'get_usage_report').at(-1);
  assert.ok(afterToggleUsage);
  assert.equal(afterToggleUsage[1].privacy, false);

  // state-changed reloads snapshot then usage with latest privacy state
  privacyState = true;
  const beforeStateChanged = h.calls.length;
  await h.emitTauri('state-changed');
  await h.flush();
  const afterStateUsage = h.calls.slice(beforeStateChanged).filter(([cmd]) => cmd === 'get_usage_report').at(-1);
  assert.ok(afterStateUsage);
  assert.equal(afterStateUsage[1].privacy, true);
});
