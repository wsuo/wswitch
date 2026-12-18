const { test } = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const vm = require('node:vm');

function createHudHarness(initialAlert) {
  const nodes = new Map();
  const calls = [];
  const listeners = new Map();
  const docListeners = new Map();
  let fakeNow = 1_700_000_000_000;
  const intervals = [];

  const makeNode = (id = '') => {
    const ev = new Map();
    const node = {
      id,
      innerHTML: '',
      textContent: '',
      className: '',
      hidden: false,
      disabled: false,
      style: {},
      dataset: {},
      addEventListener(type, fn) {
        if (!ev.has(type)) ev.set(type, []);
        ev.get(type).push(fn);
      },
      dispatch(type, event) {
        for (const fn of ev.get(type) || []) return fn(event);
      },
      getBoundingClientRect() {
        return node.hidden || !node.innerHTML ? { height: 0 } : { height: 124 };
      },
    };
    return node;
  };

  for (const id of ['hud', 'hud-countdown', 'hud-auto-text', 'hud-progress-fill']) {
    nodes.set(id, makeNode(id));
  }

  let currentAlert = initialAlert;

  class FakeDate extends Date {
    constructor(...args) {
      super(...(args.length ? args : [fakeNow]));
    }
    static now() {
      return fakeNow;
    }
  }

  const context = vm.createContext({
    console,
    Date: FakeDate,
    setTimeout,
    clearTimeout,
    setInterval(fn, ms) {
      const handle = { fn, ms };
      intervals.push(handle);
      return handle;
    },
    clearInterval(handle) {
      const idx = intervals.indexOf(handle);
      if (idx >= 0) intervals.splice(idx, 1);
    },
    requestAnimationFrame(fn) {
      fn();
    },
    window: {
      __TAURI__: {
        core: {
          invoke: async (cmd, args) => {
            calls.push({ cmd, args });
            if (cmd === 'get_alert') return currentAlert;
            return null;
          },
        },
        event: {
          listen: (event, fn) => {
            listeners.set(event, fn);
            return Promise.resolve(() => {});
          },
        },
      },
    },
    document: {
      body: { scrollHeight: 132 },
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
  vm.runInContext(readFileSync('src/hud.js', 'utf8'), context);

  return {
    run: code => vm.runInContext(code, context),
    nodes,
    calls,
    listeners,
    docListeners,
    intervals,
    setNow(ms) { fakeNow = ms; },
    setAlert(next) { currentAlert = next; },
    async flush() {
      await new Promise(r => setImmediate(r));
    },
  };
}

test('HUD renders single-row alert from fixture with safety notice, icons, and resize_hud', async () => {
  const fixture = JSON.parse(readFileSync('tests/fixtures/alert.json', 'utf8'));
  const h = createHudHarness(fixture);
  await h.flush();

  const html = h.nodes.get('hud').innerHTML;
  assert.equal(h.nodes.get('hud').hidden, false);
  assert.match(html, /5h 配额预警/);
  assert.match(html, /Codex 5h 剩 <span class="hud-low-pct">6%<\/span>/);
  assert.match(html, /alpha@example\.com → beta@example\.com \(88%\)/);
  assert.match(html, /立即切号/);
  assert.match(html, /忽略/);
  assert.match(html, /切换会重启对应桌面端/);
  assert.match(html, /assets\/icons\/warning-default\.png/);
  assert.match(html, /assets\/icons\/close-default\.png/);
  assert.match(html, /assets\/icons\/codex-default\.png/);
  assert.doesNotMatch(html, /<svg/i);
  assert.doesNotMatch(html, /hud-pill-preview/);
  assert.doesNotMatch(html, /hud-pill-countdown/);
  assert.ok(h.calls.some(c => c.cmd === 'resize_hud' && c.args.height > 0));
});

test('HUD renders multi-row aggregation (up to 3 rows) and disables confirm when pick is missing', async () => {
  const h = createHudHarness({
    items: [
      {
        fingerprint: 'codex|1',
        tool: 'codex',
        tool_label: 'Codex',
        account_id: '1',
        account_name: 'a@example.com',
        remaining_5h: 4.2,
        pick_id: '2',
        pick_name: 'b@example.com',
        pick_pct: 91,
      },
      {
        fingerprint: 'claude|1',
        tool: 'claude',
        tool_label: 'Claude',
        account_id: 'c1',
        account_name: 'c@example.com',
        remaining_5h: 9.0,
        pick_id: 'c2',
        pick_name: 'd@example.com',
        pick_pct: 75,
      },
      {
        fingerprint: 'google|1',
        tool: 'google',
        tool_label: 'Antigravity',
        account_id: 'g1',
        account_name: 'g@example.com',
        remaining_5h: 0,
        pick_id: null,
        pick_name: null,
        pick_pct: null,
      },
      {
        fingerprint: 'extra|1',
        tool: 'codex',
        tool_label: 'Overflow',
        account_id: 'x',
        account_name: 'x@example.com',
        remaining_5h: 1,
        pick_id: null,
        pick_name: null,
        pick_pct: null,
      },
    ],
    auto_switch: false,
    auto_delay: 8,
    deadline_ms: null,
    is_preview: true,
  });
  await h.flush();

  const html = h.nodes.get('hud').innerHTML;
  assert.equal((html.match(/class="hud-row"/g) || []).length, 3);
  assert.match(html, /hud-pill-preview">预览</);
  assert.match(html, /Codex 5h 剩/);
  assert.match(html, /Claude 5h 剩/);
  assert.match(html, /Antigravity 5h 剩/);
  assert.doesNotMatch(html, /Overflow/);
  assert.match(html, /g@example\.com · 暂无可切换账号/);
  assert.match(html, /data-action="confirm-tool" data-tool="google" disabled/);
});

test('HUD computes countdown from deadline_ms and updates auto-switch progress bar', async () => {
  const fixture = JSON.parse(readFileSync('tests/fixtures/alert.json', 'utf8'));
  const now = 1_700_000_000_000;
  const h = createHudHarness({
    ...fixture,
    auto_switch: true,
    auto_delay: 8,
    deadline_ms: now + 7400,
    is_preview: false,
  });
  await h.flush();

  const html = h.nodes.get('hud').innerHTML;
  assert.match(html, /id="hud-countdown" class="hud-pill hud-pill-countdown">8s</);
  assert.match(html, /id="hud-auto-text" class="hud-auto-text">8s 后自动切换</);
  assert.match(html, /取消/);
  assert.match(html, /id="hud-progress-fill"/);

  h.setNow(now + 3400);
  h.run('tickCountdown()');
  assert.equal(h.nodes.get('hud-countdown').textContent, '4s');
  assert.equal(h.nodes.get('hud-auto-text').textContent, '4s 后自动切换');
  assert.equal(h.nodes.get('hud-progress-fill').style.width, '50.00%');
});

test('HUD invokes alert_confirm and alert_dismiss for row actions, close, Escape, and alert-changed', async () => {
  const fixture = JSON.parse(readFileSync('tests/fixtures/alert.json', 'utf8'));
  const h = createHudHarness(fixture);
  await h.flush();

  h.calls.length = 0;

  await h.nodes.get('hud').dispatch('click', {
    target: { dataset: { action: 'confirm-tool', tool: 'codex' } },
  });
  await h.nodes.get('hud').dispatch('click', {
    target: { dataset: { action: 'dismiss-tool', tool: 'codex' } },
  });
  await h.nodes.get('hud').dispatch('click', {
    target: { dataset: { action: 'dismiss-all' } },
  });
  for (const fn of h.docListeners.get('keydown') || []) {
    fn({ key: 'Escape' });
  }
  await h.flush();

  assert.deepEqual(JSON.parse(JSON.stringify(h.calls)), [
    { cmd: 'alert_confirm', args: { tool: 'codex' } },
    { cmd: 'alert_dismiss', args: { tool: 'codex' } },
    { cmd: 'alert_dismiss', args: { tool: null } },
    { cmd: 'alert_dismiss', args: { tool: null } },
  ]);

  // Empty alert-changed payload clears & hides HUD
  h.listeners.get('alert-changed')({
    payload: { items: [], auto_switch: false, auto_delay: 8, deadline_ms: null, is_preview: false },
  });
  assert.equal(h.nodes.get('hud').hidden, true);
  assert.equal(h.nodes.get('hud').innerHTML, '');
});

test('HUD escapes HTML in tool labels, account names, and pick names', async () => {
  const h = createHudHarness({
    items: [
      {
        fingerprint: 'codex|xss',
        tool: 'codex" onclick="bad()',
        tool_label: '<script>evil()</script>',
        account_id: '1',
        account_name: '<img src=x onerror=alert(1)>',
        remaining_5h: 3,
        pick_id: '2',
        pick_name: '<b>pick</b>',
        pick_pct: 80,
      },
    ],
    auto_switch: false,
    auto_delay: 8,
    deadline_ms: null,
    is_preview: false,
  });
  await h.flush();

  const html = h.nodes.get('hud').innerHTML;
  assert.match(html, /&lt;script&gt;evil\(\)&lt;\/script&gt;/);
  assert.match(html, /&lt;img src=x onerror=alert\(1\)&gt;/);
  assert.match(html, /&lt;b&gt;pick&lt;\/b&gt;/);
  assert.doesNotMatch(html, /<script>|<img src=x|<b>pick<\/b>|" onclick="bad\(\)/);
});
