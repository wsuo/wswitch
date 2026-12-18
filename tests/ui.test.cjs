const { test } = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const vm = require('node:vm');
// Run the actual frontend with a small DOM stub; no browser, network or credentials.
function ui() {
  const nodes = new Map();
  const make = () => {
    let html = '';
    const node = { children:[], textContent:'', style:{}, dataset:{}, disabled:false, className:'', writes:0,
      setAttribute() {}, addEventListener() {}, matches() { return false; }, contains() { return false; },
      querySelector() { return null; }, hasAttribute() { return false; }, focus() {},
      animate() { return { cancel() {} }; },
      querySelectorAll(selector) { return selector === ':scope > .usage-account' ? this.children.filter(n => n.className === 'usage-account') : []; },
      insertBefore(child, before) {
        child.remove(); const index = before ? this.children.indexOf(before) : this.children.length;
        this.children.splice(index,0,child);child.parent=this;
      },
      remove() { if (this.parent) { this.parent.children.splice(this.parent.children.indexOf(this),1);this.parent=null; } },
    };
    node.classList = {toggle() {}, contains(name) { return node.className.split(' ').includes(name); }};
    Object.defineProperty(node,'innerHTML',{get(){return html + this.children.map(n => n.innerHTML).join('');},set(value){html=value;this.children=[];this.writes++;}});
    return node;
  };
  const responses = { list_profiles:[], get_token_stats:[], get_warmup_status:{ids:[],time:'06:00'} };
  const context = vm.createContext({ responses, console, setTimeout, clearTimeout, setInterval() {}, requestAnimationFrame(fn) { fn(); }, matchMedia() { return {matches:false}; },
    window:{ __TAURI__:{ core:{ invoke:async (cmd, args) => typeof responses[cmd] === 'function' ? responses[cmd](args) : responses[cmd] }, event:{ listen() {} } } },
    document:{ createElement() { return make(); }, getElementById(id) { if (!nodes.has(id)) nodes.set(id, make()); return nodes.get(id); },
      querySelectorAll() { return []; }, querySelector() { return make(); }, addEventListener() {}, activeElement:null },
  });
  const source = readFileSync('src/app.js','utf8').split('// Event updates and polling')[0];
  vm.runInContext(source, context);
  vm.runInContext(readFileSync('src/usage.js','utf8'), context);
  return { run:code => vm.runInContext(code, context), nodes };
}
test('quota windows retain distinct periods and reset times, including zero', () => {
  const { run } = ui();
  const html = run(`quotaHtml({quota_summary:'5h-0%【30分钟重置】 周-68%【4号重置】'})`);
  assert.match(html, /0%/); assert.match(html, /68%/);
  assert.match(html, /30分钟重置/); assert.match(html, /4号重置/);
  assert.match(html, /quota-fill low/);
  assert.equal((html.match(/quota-line/g) || []).length, 2);
});
test('Google quotas are supported; unknown or partial summaries are never discarded', () => {
  const { run } = ui();
  assert.match(run(`quotaHtml({quota_summary:'5h 剩 67%（3小时后重置） · 周 剩 79%（4天后重置）'})`), /quota-track/);
  const unknown = run(`quotaHtml({quota_summary:'5h-67% 额外窗口未识别'})`);
  assert.match(unknown, /额外窗口未识别/); assert.doesNotMatch(unknown, /quota-track/);
  assert.match(run(`quotaHtml({quota_summary:'剩余 5.00 USD'})`), /5.00/);
});
test('quota errors stay actionable and escape server text and profile identifiers', () => {
  const { run } = ui();
  const html = run(`quotaHtml({id:'a" onclick="bad',quota_error:'<img src=x onerror=bad>'})`);
  assert.match(html, /重试/); assert.match(html, /&lt;img/);
  assert.doesNotMatch(html, /<img src=x|data-id="a" onclick=/);
});
test('empty Codex hides warmup toolbar and offers import', () => {
  const { run, nodes } = ui(); run('render()');
  assert.doesNotMatch(nodes.get('content').innerHTML, /warmup-bar|未启用/);
  assert.match(nodes.get('content').innerHTML, /暂无账号/);
  assert.equal(nodes.get('login-button').textContent, '导入账号');
  assert.doesNotMatch(nodes.get('tabs').innerHTML, /Gemini|gemini/);
});
test('warmup toolbar follows account selection and retains running progress', () => {
  const { run, nodes } = ui();
  run("profiles=[{id:'a',tool:'codex',kind:'oauth_chatgpt',name:'A'}]; render()");
  assert.doesNotMatch(nodes.get('content').innerHTML, /warmup-bar/);
  run("warmup.ids=['a'];render()");
  assert.match(nodes.get('content').innerHTML, /warmup-bar/);
  assert.match(nodes.get('content').innerHTML, /每天预热 1 个账号/);
  run('warmup.ids=[];render()');
  assert.doesNotMatch(nodes.get('content').innerHTML, /warmup-bar/);
  run('warmup.running=true;render()');
  assert.match(nodes.get('content').innerHTML, /正在预热/);
  assert.match(nodes.get('content').innerHTML, /data-action="warmup"[^>]*disabled/);
});
test('Codex import button opens all supported sources and ChatGPT login', () => {
  const { run, nodes } = ui();
  run('render()');
  const menu = nodes.get('import-menu');
  let opened = false;
  menu.matches = () => opened;
  menu.showPopover = () => { opened = true; };
  menu.hidePopover = () => { opened = false; };
  menu.getBoundingClientRect = () => ({width:180,height:180});
  menu.querySelector = () => ({focus(){}});
  nodes.get('login-button').getBoundingClientRect = () => ({right:900,bottom:60,top:30});
  run('innerWidth=1100;innerHeight=680;addAccount()');
  assert.equal(opened, true);
  run('addAccount()');
  assert.equal(opened, false);
  const html = readFileSync('src/index.html', 'utf8');
  for (const source of ['sub2api','codex-manager','cc-switch','antigravity']) {
    assert.ok(html.includes(`data-source="${source}"`));
  }
  assert.match(html, /onclick="addAccount\(\)"/);
});
test('active account, usage drilldown and API rows retain their distinct operations', () => {
  const { run, nodes } = ui();
  run(`profiles = [
    {id:'one',tool:'codex',kind:'oauth_chatgpt',name:'<script>long@example.com',is_active:true,account_id:'acct'},
    {id:'two',tool:'codex',kind:'api_key',name:'API',is_active:false}
  ]; tokenStats=[{account_id:'acct',h24:{input:1234,output:0}}]; render()`);
  const html = nodes.get('content').innerHTML;
  assert.match(html, /当前使用/); assert.match(html, /data-action="usage"/);
  assert.match(html, /data-action="switch" data-id="two"/);
  assert.doesNotMatch(html, /data-action="switch" data-id="one"/);
  assert.match(html, /&lt;script&gt;/); assert.doesNotMatch(html, /<script>/);
  assert.equal((html.match(/data-select=/g) || []).length, 1);
  assert.doesNotMatch(html, /data-warmup=/);
});
test('auto sort rules stack: quota first, then IQ as tiebreaker; failed quota goes last', () => {
  const { run, nodes } = ui();
  run(`currentTab='codex'; profiles=[
    {id:'a',tool:'codex',kind:'oauth_chatgpt',name:'A',quota_summary:'5h 剩 40% · 周 剩 90%',iq:{dumb:true,at:1}},
    {id:'b',tool:'codex',kind:'oauth_chatgpt',name:'B',quota_summary:'5h 剩 80% · 周 剩 80%',iq:{dumb:true,at:1}},
    {id:'c',tool:'codex',kind:'oauth_chatgpt',name:'C',quota_summary:'5h 剩 80% · 周 剩 80%',iq:{dumb:false,at:1}},
    {id:'d',tool:'codex',kind:'oauth_chatgpt',name:'D',quota_error:'boom'}
  ]; sortRules={codex:['quota','iq']}`);
  assert.equal(run(`sortedList(profiles.filter(p=>p.tool==='codex'),'codex').map(p=>p.id).join('')`), 'cbad');
  run(`sortRules={codex:['iq','quota']}`);
  assert.equal(run(`sortedList(profiles,'codex').map(p=>p.id).join('')`), 'cdba');
  run(`sortRules={}`);
  assert.equal(run(`sortedList(profiles,'codex').map(p=>p.id).join('')`), 'abcd');
});
test('drag handles only appear without auto rules; IQ rule is Codex-only', () => {
  const { run, nodes } = ui();
  run(`currentTab='google'; profiles=[{id:'g1',tool:'google',kind:'oauth_google',name:'G1'},{id:'g2',tool:'google',kind:'oauth_google',name:'G2'}]; sortRules={}; render()`);
  let html = nodes.get('content').innerHTML;
  assert.match(html, /draggable="true" data-row="g1"/); assert.match(html, /额度最多在前/); assert.doesNotMatch(html, /不降智在前/);
  run(`sortRules={google:['quota']}; render()`);
  html = nodes.get('content').innerHTML;
  assert.doesNotMatch(html, /draggable=/); assert.match(html, /<b>1<\/b>额度最多在前/);
});
test('Antigravity and Claude show token columns without Codex-only controls', () => {
  const { run, nodes } = ui();
  run(`currentTab='google'; profiles=[{id:'g',tool:'google',kind:'oauth_google',name:'G',account_id:'g@x.com'}]; tokenStats=[{account_id:'g@x.com',h24:{input:1200,output:300,cache_read:0,requests:2},speed:null}]; render()`);
  const html = nodes.get('content').innerHTML;
  assert.match(html, /24h Token/); assert.match(html, /data-action="usage"/);
  assert.doesNotMatch(html, /智力|data-select=|data-warmup/);
  run(`currentTab='claude'; profiles=[{id:'c',tool:'claude',kind:'oauth_claude',name:'Claude'}];render()`);
  assert.match(nodes.get('content').innerHTML, /24h Token/);
  assert.doesNotMatch(nodes.get('content').innerHTML, /5h 预热|智力|data-warmup/);
  assert.match(nodes.get('content').innerHTML, /Claude 订阅/);
  assert.equal(nodes.get('login-button').textContent, '+ 保存当前登录');
});
test('sidebar selection uses only background and text styling, without a side marker', () => {
  const css = readFileSync('src/styles.css','utf8');
  const active = css.match(/\.nav-item\.active\s*\{([^}]+)\}/)[1];
  assert.doesNotMatch(active, /border|shadow/);
  assert.doesNotMatch(css, /\.nav-item[^{}]*::(?:before|after)/);
  const html = readFileSync('src/index.html','utf8');
  assert.doesNotMatch(html, /value="gemini"/);
  const rust = readFileSync('src-tauri/src/models.rs','utf8').split('pub const TOOLS:')[1].split('];')[0];
  assert.doesNotMatch(rust, /gemini/);
});
test('duplicate async actions are blocked until the original finishes', async () => {
  const { run } = ui();
  run(`var calls=0, finish; var first=action('switch', () => { calls++; return new Promise(resolve => finish=resolve); });`);
  await run(`action('switch', async () => { calls++; })`);
  assert.equal(run('calls'), 1);
  run('finish()'); await run('first');
  await run(`action('switch', async () => { calls++; })`);
  assert.equal(run('calls'), 2);
});
test('state refresh preserves an active interaction while updating underlying records', async () => {
  const { run, nodes } = ui();
  run(`$('content').innerHTML='editing'; $('content').contains = () => true;
    responses.list_profiles=[{id:'new',tool:'codex'}];`);
  await run('load()');
  assert.equal(nodes.get('content').innerHTML, 'editing');
  assert.equal(run('profiles[0].id'), 'new');
});
test('token quantities use Chinese units and promote rounded boundaries', () => {
  const { run } = ui();
  for (const [n, text] of [[0,'0'],[999,'999'],[1000,'1 千'],[9999.99,'1 万'],[10000,'1 万'],[94544582,'9454.46 万'],[424517930,'4.25 亿'],[99999999,'1 亿']]) {
    assert.equal(run(`tokenText(${n})`), text);
  }
});
test('invalid warmup time restores saved value without calling backend', async () => {
  const { run, nodes } = ui();
  await run(`saveWarmupTime('25:99')`);
  assert.equal(nodes.get('warmup-time').value, '06:00');
  assert.match(nodes.get('toast').textContent, /24 小时制/);
  run('clearTimeout(toastTimer)');
});

test('usage periods default to rolling 24 hours and preserve calendar boundaries', () => {
  const { run } = ui();
  assert.equal(run('usagePeriod'), 'h24');
  run('var now = new Date(2026,9,30,14,30,0)');
  assert.equal(run("usageBounds('h24',now).start"),run('Math.floor(now.getTime()/1000)-86400'));
  assert.equal(run("usageBounds('d7',now).start"),run('Math.floor(now.getTime()/1000)-7*86400'));
  assert.equal(run("usageBounds('d30',now).start"),run('Math.floor(now.getTime()/1000)-30*86400'));
  assert.equal(run("usageBounds('today',now).start"),run('new Date(2026,9,30).getTime()/1000'));
  assert.equal(run("usageBounds('week',now).start"),run('new Date(2026,9,26).getTime()/1000'));
  assert.equal(run("usageBounds('month',now).start"),run('new Date(2026,9,1).getTime()/1000'));
  assert.equal(run("usageBounds('week',new Date(2026,10,1,12)).start"),run('new Date(2026,9,26).getTime()/1000'));
});
test('calendar ranges handle year rollover, leap day, midnight and daylight saving without fixed-day assumptions', () => {
  const { run } = ui();
  assert.equal(run("usageBounds('week',new Date(2027,0,1,1)).start"),run('new Date(2026,11,28).getTime()/1000'));
  assert.equal(run("usageBounds('month',new Date(2024,1,29,23)).start"),run('new Date(2024,1,1).getTime()/1000'));
  assert.equal(run("usageBounds('today',new Date(2026,2,9,0)).start"),run('new Date(2026,2,9).getTime()/1000'));
  assert.equal(run("usageBounds('week',new Date(2026,2,8,16)).start"),run('new Date(2026,2,2).getTime()/1000'));
});
test('account usage and summaries use the same bounded request counts and keep exact token values', () => {
  const { run, nodes } = ui();
  run(`renderUsage({start:100,end:200,accounts:[
    {name:'a<script>@mail',account_id:'a',usage:{input:94544582,output:237486,cache_read:92865792,requests:3}},
    {name:'b',account_id:'b',usage:{input:10,output:20,cache_read:2,requests:5}}
  ]})`);
  const html = nodes.get('monitor-stats').innerHTML;
  assert.match(html,/9454.46/);assert.match(html,/94,544,582 Token/);
  assert.match(html,/&lt;script&gt;/);assert.doesNotMatch(html,/累计请求/);
  assert.match(nodes.get('usage-accounts-count').textContent,/8 次请求/);
  assert.match(nodes.get('usage-summary').innerHTML,/请求数/);
  assert.match(nodes.get('usage-summary').innerHTML,/8<span/);
});
test('usage tool filter narrows accounts and summaries without reloading', () => {
  const { run, nodes } = ui();
  run(`renderUsage({start:100,end:200,accounts:[
    {name:'cx',account_id:'a',tool:'codex',usage:{input:10,output:1,cache_read:0,requests:3}},
    {name:'cl',account_id:'b',tool:'claude',usage:{input:20,output:2,cache_read:0,requests:5}}
  ]})`);
  assert.match(nodes.get('usage-accounts-count').textContent,/2 个账号 · 8 次/);
  run(`usageTool='claude'; renderUsage(lastUsageReport)`);
  assert.match(nodes.get('usage-accounts-count').textContent,/1 个账号 · 5 次/);
  assert.doesNotMatch(nodes.get('monitor-stats').innerHTML,/cx/);
});
test('empty period has zero summaries and query failures stay distinct from zero usage', async () => {
  const { run, nodes } = ui();
  run(`renderUsage({start:100,end:200,accounts:[]})`);
  assert.match(nodes.get('monitor-stats').innerHTML,/暂无请求记录/);
  assert.match(nodes.get('usage-accounts-count').textContent,/0 次请求/);
  run(`responses.get_usage_report=Promise.reject('query failed')`);
  await run('loadUsageReport()');
  assert.match(nodes.get('monitor-stats').innerHTML,/统计加载失败/);
  assert.equal(nodes.get('usage-summary').innerHTML,'');
  run('clearTimeout(toastTimer)');
});
test('fast period changes discard slower outdated query responses', async () => {
  const { run, nodes } = ui();
  run(`var oldResolve,newResolve; responses.get_usage_report=new Promise(r=>oldResolve=r); var oldLoad=loadUsageReport();
    usagePeriod='today';responses.get_usage_report=new Promise(r=>newResolve=r);var newLoad=loadUsageReport();
    newResolve({start:100,end:200,accounts:[{name:'LATEST',account_id:'new',usage:{input:7,output:1,cache_read:0,requests:2}}]});`);
  await run('newLoad');
  run(`oldResolve({start:0,end:100,accounts:[]})`);
  await run('oldLoad');
  assert.match(nodes.get('monitor-stats').innerHTML,/LATEST/);
  assert.match(nodes.get('usage-accounts-count').textContent,/2 次请求/);
});
test('settings exposes login, imports, statusbar and alert sections; usage is a separate bottom navigation entry', () => {
  const { run,nodes } = ui();run("showView('settings')");
  assert.equal(nodes.get('view-usage').hidden,true);
  assert.equal(nodes.get('view-settings').hidden,false);
  const html=readFileSync('src/index.html','utf8');
  assert.match(html,/id="usage-nav"/);assert.match(html,/class="sidebar-footer"/);
  assert.match(html,/id="settings-statusbar"/);assert.match(html,/id="settings-alert"/);
  assert.doesNotMatch(html,/manual-section|add-form|f-payload|settings-usage|data-settings-tab/);
  assert.doesNotMatch(readFileSync('src/app.js','utf8'),/submitAdd/);
});
test('successful Sub2API import opens Codex accounts, skipped imports stay in settings', async () => {
  const { run, nodes } = ui();
  run("showView('settings'); currentTab='claude'; responses.import_pick={imported:2,updated:0,skipped:0,notes:[]}");
  await run("doImport('sub2api')");
  assert.equal(run('currentTab'), 'codex');
  assert.equal(nodes.get('view-main').hidden, false);
  run("showView('settings'); responses.import_pick={imported:0,updated:0,skipped:1,notes:['缺少 OAuth token']}");
  await run("doImport('sub2api')");
  assert.equal(nodes.get('view-settings').hidden, false);
});
test('unchanged usage refreshes reuse cards and perform no HTML replacement', () => {
  const { run,nodes } = ui();
  run(`var stableReport={start:100,end:200,accounts:[{name:'A',account_id:'a',usage:{input:100,output:2,cache_read:8,requests:1}},{name:'B',account_id:'b',usage:{input:20,output:1,cache_read:0,requests:1}}]};renderUsage(stableReport)`);
  const cards=[...nodes.get('monitor-stats').children];
  const writes=cards.map(c=>c.writes);
  const summaryWrites=nodes.get('usage-summary').writes;
  run('for(let i=0;i<100;i++)renderUsage(stableReport)');
  assert.deepEqual(nodes.get('monitor-stats').children,cards);
  assert.deepEqual(cards.map(c=>c.writes),writes);
  assert.equal(nodes.get('usage-summary').writes,summaryWrites);
  run('stableReport.accounts[0].usage.input=101;renderUsage(stableReport)');
  assert.equal(cards[0].writes,writes[0]+1);
  assert.equal(cards[1].writes,writes[1]);
});
test('switching periods retains rendered content while a query is pending', async () => {
  const { run,nodes } = ui();
  run(`renderUsage({start:100,end:200,accounts:[{name:'VISIBLE',account_id:'a',usage:{input:2,output:1,cache_read:0,requests:1}}]});var resolveQuery; responses.get_usage_report=new Promise(r=>resolveQuery=r);var loading=loadUsageReport()`);
  assert.match(nodes.get('monitor-stats').innerHTML,/VISIBLE/);
  assert.match(nodes.get('usage-summary').innerHTML,/请求数/);
  assert.match(nodes.get('usage-feedback').textContent,/正在更新/);
  run('resolveQuery({start:100,end:200,accounts:[]})');await run('loading');
  assert.equal(nodes.get('usage-feedback').textContent,'');
});
test('scrolling defers rendering and only commits the latest report after scroll ends', () => {
  const { run,nodes } = ui();
  run(`usageScrolling=true;usageVersion=1;queueUsageReport({start:1,end:2,accounts:[]},1,false)`);
  assert.equal(nodes.has('monitor-stats'),false);
  run(`usageVersion=2;queueUsageReport({start:2,end:3,accounts:[{name:'NEW',account_id:'a',usage:{input:1,output:2,cache_read:0,requests:4}}]},2,false)`);
  run('usageScrolling=false;flushUsageReport()');
  assert.match(nodes.get('monitor-stats').innerHTML,/NEW/);
  assert.match(nodes.get('usage-accounts-count').textContent,/4 次请求/);
});
test('reduced motion and background refresh skip result animations', () => {
  const { run } = ui();
  run(`currentView='usage'; var animations=0;$('usage-results').animate=()=>{animations++;return {cancel(){}}};matchMedia=()=>({matches:true});usageVersion=1;queueUsageReport({start:1,end:2,accounts:[]},1,true)`);
  assert.equal(run('animations'),0);
  run(`matchMedia=()=>({matches:false});usageVersion=2;queueUsageReport({start:1,end:2,accounts:[]},2,false)`);
  assert.equal(run('animations'),0);
  run(`usageVersion=3;queueUsageReport({start:1,end:2,accounts:[]},3,true)`);
  assert.equal(run('animations'),1);
});
test('usage chart renders time buckets, filters by tool and metric, and hides on empty', () => {
  const { run, nodes } = ui();
  run(`renderUsage({
    start:1795000000, end:1795259200, granularity:'day',
    accounts:[
      {name:'cx',account_id:'a',tool:'codex',usage:{input:1000,output:200,cache_read:500,requests:3}},
      {name:'cl',account_id:'b',tool:'claude',usage:{input:3000,output:100,cache_read:0,requests:5}}
    ],
    series:[
      {ts:1795017600,by_tool:{codex:{input:1000,output:200,cache_read:500,requests:3},claude:{input:3000,output:100,cache_read:0,requests:5}}},
      {ts:1795104000,by_tool:{}}
    ]
  })`);
  const chart = nodes.get('usage-chart');
  assert.equal(chart.hidden, false);
  assert.match(chart.innerHTML, /每日趋势/);
  assert.equal((chart.innerHTML.match(/class="chart-col/g) || []).length, 2);
  assert.match(chart.innerHTML, /8 次/);
  assert.match(chart.innerHTML, /height:100\.00%/);
  assert.match(chart.innerHTML, /class="chart-legend"/);
  assert.equal((chart.innerHTML.match(/class="chart-seg"/g) || []).length, 2);
  assert.match(chart.innerHTML, /class="chart-tip-tools"/);
  assert.match(chart.innerHTML, /Codex<\/dt><dd>3 次/);
  assert.match(chart.innerHTML, /Claude<\/dt><dd>5 次/);
  run(`usageChartMetric='total'; renderUsage(lastUsageReport)`);
  assert.match(chart.innerHTML, /height:86\.00%/);
  run(`usageTool='codex'; usageChartMetric='requests'; renderUsage(lastUsageReport)`);
  assert.match(chart.innerHTML, /3 次/);
  assert.doesNotMatch(chart.innerHTML, /5 次/);
  assert.doesNotMatch(chart.innerHTML, /class="chart-legend"/);
  assert.equal((chart.innerHTML.match(/class="chart-seg"/g) || []).length, 1);
  run(`usageTool='google'; renderUsage(lastUsageReport)`);
  assert.equal(chart.hidden, true);
  assert.equal(chart.innerHTML, '');
});
test('usage page exposes Qoder and Gemini desktop filters and selects requests chart metric', () => {
  const { run, nodes } = ui();
  assert.match(nodes.get('usage-tools').innerHTML, /data-usage-tool="qoder"/);
  assert.match(nodes.get('usage-tools').innerHTML, /data-usage-tool="gemini_app"/);
  run(`renderUsage({
    start:1795000000, end:1795259200, granularity:'day',
    accounts:[
      {name:'qfmodel',account_id:'qoder:qfmodel',tool:'qoder',usage:{input:0,output:0,cache_read:0,requests:4}},
      {name:'桌面端',account_id:'gemini_app:桌面端',tool:'gemini_app',usage:{input:0,output:0,cache_read:0,requests:2}}
    ],
    series:[
      {ts:1795017600,by_tool:{qoder:{input:0,output:0,cache_read:0,requests:4},gemini_app:{input:0,output:0,cache_read:0,requests:2}}}
    ]
  })`);
  assert.match(nodes.get('monitor-stats').innerHTML, /qfmodel.*Qoder/);
  assert.match(nodes.get('monitor-stats').innerHTML, /桌面端.*Gemini/);
  run(`usageTool='qoder'; usageChartMetric='requests'; renderUsage(lastUsageReport)`);
  assert.match(nodes.get('usage-chart').innerHTML, /4 次/);
  assert.doesNotMatch(nodes.get('usage-chart').innerHTML, /2 次/);
});
test('drag reorder updates profile order and invokes backend reorder_profiles', async () => {
  const { run } = ui();
  run(`currentTab='codex'; profiles=[
    {id:'p1',tool:'codex',name:'A'},
    {id:'p2',tool:'codex',name:'B'},
    {id:'p3',tool:'codex',name:'C'}
  ]; sortRules={};`);
  const res = await run(`(async () => {
    const calls = [];
    responses.reorder_profiles = args => { calls.push(args); };
    responses.list_profiles = [{id:'p2',tool:'codex',name:'B'},{id:'p3',tool:'codex',name:'C'},{id:'p1',tool:'codex',name:'A'}];
    await reorderProfiles('p1', 'p3', true);
    return { calls, order: profiles.map(p => p.id) };
  })()`);
  assert.equal(JSON.stringify(res.calls), JSON.stringify([{ tool:'codex', ids:['p2','p3','p1'] }]));
  assert.equal(JSON.stringify(res.order), JSON.stringify(['p2','p3','p1']));
});
test('usage page float button toggles floating widget with active tool filter', async () => {
  const { run, nodes } = ui();
  let pressed = false;
  nodes.get('float-widget-btn').setAttribute = (k, v) => { if (k === 'aria-pressed') pressed = v; };
  run(`usageTool='google'; responses.toggle_float_widget = args => { globalThis._called = args; return true; };`);
  await run('toggleFloatWidget()');
  assert.equal(JSON.stringify(run('_called')), JSON.stringify({ tool:'google' }));
  assert.equal(pressed, 'true');
});
test('float widget displays today request count and distinguishes click from drag', async () => {
  const nodes = new Map();
  const winListeners = new Map();
  const pillListeners = new Map();
  const makeNode = (listeners) => {
    const attrs = {};
    return {
      textContent: '', title: '', classList: { add() {}, remove() {} },
      setAttribute(k, v) { attrs[k] = v; }, getAttribute(k) { return attrs[k]; },
      getBoundingClientRect() { return { width: 112, height: 28 }; },
      addEventListener(type, fn) { listeners.set(type, fn); },
    };
  };
  nodes.set('pill', makeNode(pillListeners));
  nodes.set('float-label', makeNode(new Map()));
  nodes.set('float-count', makeNode(new Map()));
  const calls = [];
  const ctx = vm.createContext({
    console, setInterval() {}, requestAnimationFrame(fn) { fn(); },
    document: { getElementById: id => nodes.get(id) },
    window: {
      addEventListener(type, fn) { winListeners.set(type, fn); },
      __TAURI__: {
        core: {
          invoke: async (cmd, args) => {
            calls.push([cmd, args]);
            if (cmd === 'get_float_state') return { open: true, tool: 'google' };
            if (cmd === 'get_usage_report') return {
              accounts: [
                { tool: 'google', usage: { requests: 230 } },
                { tool: 'codex', usage: { requests: 19 } },
              ],
            };
          },
        },
        event: { listen() {} },
        window: { getCurrentWindow: () => ({ startDragging: async () => { calls.push(['startDragging']); } }) },
      },
    },
  });
  vm.runInContext(readFileSync('src/float.js', 'utf8'), ctx);
  await new Promise(r => setTimeout(r, 10));
  assert.equal(nodes.get('float-label').textContent, 'Antigravity');
  assert.equal(nodes.get('float-count').textContent, '230');

  pillListeners.get('pointerdown')({ button: 0, screenX: 100, screenY: 100 });
  winListeners.get('pointerup')({ button: 0 });
  await new Promise(r => setTimeout(r, 10));
  assert.ok(calls.some(([c]) => c === 'open_settings_cmd'));

  const before = calls.length;
  pillListeners.get('pointerdown')({ button: 0, screenX: 100, screenY: 100 });
  winListeners.get('pointermove')({ screenX: 120, screenY: 105 });
  winListeners.get('pointerup')({ button: 0 });
  await new Promise(r => setTimeout(r, 10));
  const after = calls.slice(before).map(([c]) => c);
  assert.ok(after.includes('startDragging'));
  assert.ok(!after.includes('open_settings_cmd'));
});
test('pending OAuth login can be superseded by a fresh login or explicitly cancelled', async () => {
  const { run, nodes } = ui();
  run(`
    var rej1, res2, n = 0;
    responses.login_chatgpt = () => {
      n++;
      if (n === 1) return new Promise((_, rej) => { rej1 = rej; });
      return new Promise(res => { res2 = res; });
    };
    responses.cancel_login = () => true;
  `);
  const first = run(`login('login_chatgpt')`);
  assert.equal(nodes.get('cancel-login-button').hidden, false);
  assert.equal(nodes.get('settings-cancel-login').hidden, false);
  assert.equal(nodes.get('login-button').disabled, false);

  // 直接发起第二次登录，旧登录应被顶掉且其取消报错不得覆盖新状态
  const second = run(`login('login_chatgpt')`);
  run(`rej1('已取消登录')`);
  await first;
  assert.equal(nodes.get('cancel-login-button').hidden, false);
  assert.match(nodes.get('toast').textContent, /请在浏览器完成授权/);

  run(`res2('fresh@example.com')`);
  await second;
  assert.equal(nodes.get('cancel-login-button').hidden, true);
  assert.equal(nodes.get('toast').textContent, '已登录：fresh@example.com');

  // 手动取消进行中的登录
  run(`responses.login_google = () => new Promise(() => {}); login('login_google');`);
  assert.equal(nodes.get('cancel-login-button').hidden, false);
  await run(`cancelLogin()`);
  assert.equal(nodes.get('cancel-login-button').hidden, true);
  assert.equal(nodes.get('settings-cancel-login').hidden, true);
  assert.equal(nodes.get('toast').textContent, '已取消登录');
});

require('./statusbar-panel.test.cjs');
require('./statusbar-hud.test.cjs');
require('./statusbar-prefs.test.cjs');
