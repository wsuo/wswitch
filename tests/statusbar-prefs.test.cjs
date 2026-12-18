const { test } = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const vm = require('node:vm');

function createPrefsHarness(overrides = {}) {
  const html = readFileSync('src/index.html', 'utf8');
  const nodes = new Map();
  const listeners = new Map();
  const calls = [];

  function makeNode(tag, id = '', attrs = {}) {
    const classes = new Set();
    const evs = new Map();
    const node = {
      tagName: tag.toUpperCase(),
      id,
      hidden: false,
      checked: false,
      disabled: false,
      value: attrs.value ?? '',
      textContent: '',
      dataset: { ...(attrs.dataset || {}) },
      attrs: { ...attrs },
      children: [],
      parent: null,
      style: {},
      classList: {
        add(c) { classes.add(c); },
        remove(c) { classes.delete(c); },
        toggle(c, force) {
          if (force === undefined) {
            if (classes.has(c)) { classes.delete(c); return false; }
            classes.add(c); return true;
          }
          if (force) classes.add(c); else classes.delete(c);
          return !!force;
        },
        contains(c) { return classes.has(c); },
      },
      setAttribute(k, v) { this.attrs[k] = String(v); },
      getAttribute(k) { return this.attrs[k] ?? null; },
      addEventListener(type, fn) {
        if (!evs.has(type)) evs.set(type, []);
        evs.get(type).push(fn);
      },
      dispatchEvent(ev) {
        ev.target = ev.target || node;
        ev.preventDefault = ev.preventDefault || (() => {});
        let cur = node;
        while (cur) {
          for (const fn of (cur._evs?.get(ev.type) || [])) fn(ev);
          cur = cur.parent;
        }
      },
      closest(sel) {
        let cur = node;
        while (cur) {
          if (sel === '[data-pref-key][data-pref-val]' && cur.dataset.prefKey && cur.dataset.prefVal) return cur;
          if (sel === '[role="radiogroup"]' && cur.attrs?.role === 'radiogroup') return cur;
          cur = cur.parent;
        }
        return null;
      },
      querySelectorAll(sel) {
        const out = [];
        const walk = n => {
          for (const child of n.children) {
            if (sel === '[data-pref-key][data-pref-val]' && child.dataset.prefKey && child.dataset.prefVal) out.push(child);
            else if (sel.startsWith('[data-pref-key="')) {
              const key = sel.slice('[data-pref-key="'.length, -2);
              if (child.dataset.prefKey === key) out.push(child);
            }
            walk(child);
          }
        };
        walk(node);
        return out;
      },
      appendChild(child) {
        child.parent = node;
        node.children.push(child);
        return child;
      },
      focus() {},
      _evs: evs,
    };
    if (id) nodes.set(id, node);
    return node;
  }

  const settingsView = makeNode('section', 'view-settings');
  const statusSection = makeNode('section', 'settings-statusbar');
  const alertSection = makeNode('section', 'settings-alert');
  settingsView.appendChild(statusSection);
  settingsView.appendChild(alertSection);

  const groups = {
    icon_style: makeNode('div', 'pref-icon-style', { role: 'radiogroup' }),
    title_mode: makeNode('div', 'pref-title-mode', { role: 'radiogroup' }),
    window: makeNode('div', 'pref-window', { role: 'radiogroup' }),
  };
  const titleRow = makeNode('div', 'pref-row-title-mode');
  titleRow.appendChild(groups.title_mode);
  statusSection.appendChild(groups.icon_style);
  statusSection.appendChild(titleRow);
  statusSection.appendChild(groups.window);

  // Extract pill buttons directly from src/index.html so tests verify real markup.
  const pillRe = /data-pref-key="([^"]+)"\s+data-pref-val="([^"]+)"[^>]*>([^<]+)</g;
  const pills = [];
  for (const m of html.matchAll(pillRe)) {
    const [, key, val, label] = m;
    const btn = makeNode('button', '', { dataset: { prefKey: key, prefVal: val } });
    btn.textContent = label;
    groups[key].appendChild(btn);
    pills.push(btn);
  }

  const privacy = makeNode('input', 'pref-privacy');
  const privacyPreview = makeNode('code', 'pref-privacy-preview');
  statusSection.appendChild(privacyPreview);
  statusSection.appendChild(privacy);

  const alertEnabled = makeNode('input', 'pref-alert-enabled');
  const alertPreview = makeNode('button', 'pref-alert-preview');
  const alertThreshold = makeNode('input', 'pref-alert-threshold', { value: '10' });
  const autoSwitch = makeNode('input', 'pref-auto-switch');
  const autoDelayRow = makeNode('div', 'pref-row-auto-delay');
  autoDelayRow.hidden = true;
  const autoDelay = makeNode('input', 'pref-auto-delay', { value: '8' });
  autoDelayRow.appendChild(autoDelay);
  alertSection.appendChild(alertEnabled);
  alertSection.appendChild(alertPreview);
  alertSection.appendChild(alertThreshold);
  alertSection.appendChild(autoSwitch);
  alertSection.appendChild(autoDelayRow);

  const snapshot = JSON.parse(readFileSync('tests/fixtures/tray_snapshot.json', 'utf8'));
  const responses = {
    get_statusbar_config: { ...snapshot.config },
    get_tray_snapshot: { ...snapshot },
    set_statusbar_config: ({ cfg }) => ({ ...cfg }),
    alert_preview: null,
    ...overrides,
  };

  const toasts = [];
  const context = vm.createContext({
    console,
    setTimeout,
    clearTimeout,
    currentView: 'main',
    showView(v) { context.currentView = v; },
    toast(msg) { toasts.push(msg); },
    window: {
      __TAURI__: {
        core: {
          invoke: async (cmd, args) => {
            calls.push([cmd, args]);
            const r = responses[cmd];
            return typeof r === 'function' ? r(args) : r;
          },
        },
        event: {
          listen(ev, fn) {
            if (!listeners.has(ev)) listeners.set(ev, []);
            listeners.get(ev).push(fn);
          },
        },
      },
    },
    document: {
      getElementById(id) { return nodes.get(id) || null; },
      querySelectorAll() { return []; },
    },
  });
  context.window.window = context.window;

  vm.runInContext(readFileSync('src/shared.js', 'utf8'), context);
  vm.runInContext(readFileSync('src/prefs.js', 'utf8'), context);

  return {
    html,
    nodes,
    pills,
    calls,
    responses,
    toasts,
    context,
    emit(ev) { for (const fn of (listeners.get(ev) || [])) fn({}); },
    flush() { return new Promise(r => setTimeout(r, 0)); },
  };
}

test('settings HTML includes statusbar & alert sections without native select or hide-icon toggle', () => {
  const html = readFileSync('src/index.html', 'utf8');
  assert.match(html, /<script src="shared\.js" defer><\/script>/);
  assert.match(html, /<script src="prefs\.js" defer><\/script>/);
  assert.match(html, /id="settings-statusbar"/);
  assert.match(html, /id="settings-alert"/);
  assert.doesNotMatch(html, /<select\b/i);
  assert.doesNotMatch(html, /hide[-_]?statusbar|disable[-_]?statusbar/i);
  assert.match(html, /开启后倒计时结束将自动切号并重启桌面端/);
});

test('opening settings loads config + snapshot and hides title_mode on non-macOS and auto_delay when auto_switch=false', async () => {
  const h = createPrefsHarness({
    get_statusbar_config: {
      icon_style: 'columns',
      title_mode: 'all',
      window: '5h',
      privacy: true,
      alert_enabled: true,
      alert_threshold: 15,
      auto_switch: false,
      auto_delay: 12,
    },
    get_tray_snapshot: { platform: 'windows', tools: [], config: {} },
  });

  h.context.showView('settings');
  await h.flush();

  assert.ok(h.calls.some(([c]) => c === 'get_statusbar_config'));
  assert.ok(h.calls.some(([c]) => c === 'get_tray_snapshot'));
  assert.equal(h.nodes.get('pref-row-title-mode').hidden, true);
  assert.equal(h.nodes.get('pref-row-auto-delay').hidden, true);
  assert.equal(h.nodes.get('pref-privacy').checked, true);
  assert.equal(h.nodes.get('pref-privacy-preview').textContent, 'z***@g***.com');
  assert.equal(h.nodes.get('pref-alert-threshold').value, '15');

  const activePills = h.pills.filter(p => p.classList.contains('active')).map(p => `${p.dataset.prefKey}=${p.dataset.prefVal}`);
  assert.deepEqual(activePills.sort(), ['icon_style=columns', 'title_mode=all', 'window=5h']);
});

test('title_mode is visible on macOS and segmented pill clicks persist immediately via set_statusbar_config', async () => {
  const h = createPrefsHarness();
  h.context.showView('settings');
  await h.flush();

  assert.equal(h.nodes.get('pref-row-title-mode').hidden, false);
  assert.equal(h.nodes.get('pref-privacy-preview').textContent, 'zhangsan@gmail.com');

  const minimalPill = h.pills.find(p => p.dataset.prefKey === 'icon_style' && p.dataset.prefVal === 'minimal');
  minimalPill.dispatchEvent({ type: 'click' });
  await h.flush();

  const saves = h.calls.filter(([c]) => c === 'set_statusbar_config');
  assert.equal(saves.length, 1);
  assert.equal(saves[0][1].cfg.icon_style, 'minimal');
  assert.equal(minimalPill.classList.contains('active'), true);
  assert.equal(minimalPill.getAttribute('aria-checked'), 'true');
});

test('numeric inputs clamp alert_threshold (1..=50) and auto_delay (3..=60)', async () => {
  const h = createPrefsHarness({
    get_statusbar_config: {
      icon_style: 'bars',
      title_mode: 'lowest',
      window: 'min',
      privacy: false,
      alert_enabled: true,
      alert_threshold: 10,
      auto_switch: true,
      auto_delay: 8,
    },
  });
  h.context.showView('settings');
  await h.flush();

  assert.equal(h.nodes.get('pref-row-auto-delay').hidden, false);

  const th = h.nodes.get('pref-alert-threshold');
  th.value = '0';
  th.dispatchEvent({ type: 'change' });
  await h.flush();
  assert.equal(th.value, '1');

  th.value = '99';
  th.dispatchEvent({ type: 'change' });
  await h.flush();
  assert.equal(th.value, '50');

  const dl = h.nodes.get('pref-auto-delay');
  dl.value = '1';
  dl.dispatchEvent({ type: 'change' });
  await h.flush();
  assert.equal(dl.value, '3');

  dl.value = '120';
  dl.dispatchEvent({ type: 'change' });
  await h.flush();
  assert.equal(dl.value, '60');

  const savedConfigs = h.calls.filter(([c]) => c === 'set_statusbar_config').map(([, a]) => a.cfg);
  assert.deepEqual(savedConfigs.map(c => c.alert_threshold), [1, 50, 50, 50]);
  assert.deepEqual(savedConfigs.map(c => c.auto_delay), [8, 8, 3, 60]);
});

test('auto_switch toggle shows auto_delay and alert_preview button invokes alert_preview', async () => {
  const h = createPrefsHarness();
  h.context.showView('settings');
  await h.flush();

  assert.equal(h.nodes.get('pref-row-auto-delay').hidden, true);
  const sw = h.nodes.get('pref-auto-switch');
  sw.checked = true;
  sw.dispatchEvent({ type: 'change' });
  await h.flush();

  assert.equal(h.nodes.get('pref-row-auto-delay').hidden, false);
  const saveCall = h.calls.find(([c]) => c === 'set_statusbar_config');
  assert.equal(saveCall[1].cfg.auto_switch, true);

  h.nodes.get('pref-alert-preview').dispatchEvent({ type: 'click' });
  await h.flush();
  assert.ok(h.calls.some(([c]) => c === 'alert_preview'));
});

test('state-changed refreshes settings when settings view is active', async () => {
  const h = createPrefsHarness();
  h.context.showView('settings');
  await h.flush();
  assert.equal(h.nodes.get('pref-privacy').checked, false);

  h.responses.get_statusbar_config = { ...h.responses.get_statusbar_config, privacy: true };
  h.emit('state-changed');
  await h.flush();
  assert.equal(h.nodes.get('pref-privacy').checked, true);
  assert.equal(h.nodes.get('pref-privacy-preview').textContent, 'z***@g***.com');
});
