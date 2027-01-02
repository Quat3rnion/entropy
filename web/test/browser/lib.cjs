// Browser battery harness. Plain CommonJS so `node --test test/*.test.js` never picks it up.
// BASE_URL      page origin (default http://127.0.0.1:18091/, a scratch controller behind `vite preview`)
// PROJECT_ID    project to open (default: the project with the most cards)
// ALLOW_WRITES  set to 1 to let non-GET /api requests through. Default: they are aborted and fail the test.
// CHROMIUM_PATH chromium or chrome-headless-shell binary (default: the ms-playwright headless shell)
// SHOT_DIR      when set, tests write screenshots there
// GREP          run only tests whose name contains this text
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const {chromium} = require('playwright-core');

const BASE = (process.env.BASE_URL || 'http://127.0.0.1:18091/').replace(/\/?$/, '/');
const ALLOW_WRITES = process.env.ALLOW_WRITES === '1';
const SHOT_DIR = process.env.SHOT_DIR || '';
const VIEWPORTS = {
  desktop: {width: 1440, height: 900}, laptop: {width: 1181, height: 800}, tablet: {width: 1024, height: 768},
  portrait: {width: 768, height: 1024}, mobile: {width: 360, height: 800}, narrow: {width: 760, height: 900}, phone: {width: 390, height: 844}
};
// The full destination list, in the order of web/src/lib/prefs.js. Suites that walk every view use it.
const VIEWS = ['board', 'chat', 'queue', 'activity', 'projects', 'recipes', 'hosts', 'skills', 'files', 'terminal', 'git', 'gitlab', 'knowledge', 'plans', 'memory', 'mcp', 'plugins', 'sessions', 'conversations', 'workstations', 'stats', 'settings'];

function chromiumPath() {
  if (process.env.CHROMIUM_PATH) return process.env.CHROMIUM_PATH;
  const home = process.env.HOME || '';
  const dir = path.join(home, '.cache/ms-playwright');
  try {
    const shell = fs.readdirSync(dir).filter(d => d.startsWith('chromium_headless_shell-')).sort().pop();
    if (shell) return path.join(dir, shell, 'chrome-headless-shell-linux64/chrome-headless-shell');
  } catch { /* fall through to the playwright default */ }
  return undefined;
}

async function getJson(url) { const r = await fetch(url); if (!r.ok) throw new Error(`${url}: HTTP ${r.status}`); return r.json(); }

// Read what the controller has, so tests can pick the right assertions and skip when data is absent.
async function discover() {
  const d = {base: BASE, projects: [], projectId: '', cards: [], sessions: [], runs: [], agents: [], sections: [], fsRoots: null, directory: '', running: 0, errors: []};
  const safe = async (key, url, fn) => { try { fn(await getJson(url)); } catch (e) { d.errors.push(`${key}: ${e.message}`); } };
  await safe('projects', BASE + 'api/projects', v => { d.projects = v; });
  let best = -1;
  for (const p of d.projects) {
    let n = 0; try { n = (await getJson(`${BASE}api/projects/${encodeURIComponent(p.id)}/cards`)).length; } catch { /* counted as 0 */ }
    if (process.env.PROJECT_ID ? p.id === process.env.PROJECT_ID : n > best) { best = n; d.projectId = p.id; }
  }
  if (d.projectId) {
    const q = encodeURIComponent(d.projectId);
    await safe('cards', `${BASE}api/projects/${q}/cards`, v => { d.cards = v; });
    await safe('sessions', `${BASE}api/sessions?project=${q}`, v => { d.sessions = v; });
    await safe('sections', `${BASE}api/projects/${q}/sections`, v => { d.sections = v; });
    d.directory = d.projects.find(p => p.id === d.projectId)?.directory || '';
  }
  await safe('fs', BASE + 'api/fs/roots', v => { d.fsRoots = v; });
  await safe('runs', BASE + 'api/runs', v => { d.runs = v; });
  await safe('agents', BASE + 'api/agents', v => { d.agents = v.agents ?? []; d.global = v.global; });
  // M7.9 endpoints (controller 991fd79 or later). The seed adds a global agent "auditor" with a project override.
  await safe('m79', BASE + 'api/agents/definitions/global', v => { d.m79 = Array.isArray(v); d.globalAgents = v; });
  await safe('presets', BASE + 'api/providers/presets', v => { d.presets = v; });
  await safe('att', BASE + 'api/chat/attachments?session=none', v => { d.att = Array.isArray(v); });
  await safe('routes', BASE + 'api/model-routes', v => { d.routes = Array.isArray(v); });
  await safe('memory', BASE + 'api/memory/stats', v => { d.memory = typeof v?.total === 'number'; });
  await safe('sched', BASE + 'api/schedules', v => { d.sched = Array.isArray(v); });
  await safe('tools', BASE + 'api/tools', v => { d.tools = Array.isArray(v) ? v : []; });
  d.running = d.cards.filter(c => c.status === 'running').length;
  d.live = d.runs.filter(r => r.state !== 'terminated' && !r.terminal).length;
  return d;
}

// The read-only rule: non-GET /api requests are aborted and recorded unless ALLOW_WRITES=1. Every context of a test needs it.
// A request for an operation that is not in the controller's route catalogue fails the test too (fake-controller.cjs).
// Under a path prefix (5.16) the page's URLs carry the base path; the catalogue check strips it again, so the
// rule is identical at the root and under a prefix.
const PREFIX_PATH = new URL(BASE).pathname.replace(/\/+$/, '');
async function blockWrites(ctx, writes = []) {
  const fc = require('./fake-controller.cjs');
  await ctx.route('**/api/**', route => {
    const m = route.request().method(), u = new URL(route.request().url());
    let p = u.pathname;
    if (PREFIX_PATH && p.startsWith(PREFIX_PATH + '/')) p = p.slice(PREFIX_PATH.length);
    if (p.startsWith('/api/') && !fc.resolve(m, p)) fc.state.current?.push(`${fc.state.suite}: ${m} ${p} is not in the controller's route catalogue`);
    if (m !== 'GET' && !ALLOW_WRITES) { writes.push(`${m} ${route.request().url()}`); return route.abort('blockedbyclient'); }
    return route.continue();
  });
  // The startup GET can cause outbound traffic from the controller. Keep it
  // offline even when an unrelated suite opens the shell against a live host.
  await fc.controller(ctx, 'shell').json('GET /api/updates', {checked_at: null, release: null, status: 'unavailable'});
}

class Skip extends Error { constructor(why) { super(why); this.skip = true; } }
const results = [];
const FILLED = '.k-col:not([aria-label$=", 0 cards"])';

async function runTest(browser, data, def, vpName) {
  const vp = VIEWPORTS[vpName] ?? VIEWPORTS.desktop;
  const name = vpName ? `${def.name} [${vpName}]` : def.name;
  const t0 = Date.now(), rec = {name, status: 'pass', ms: 0, note: ''};
  if (def.writes && !ALLOW_WRITES) { const rec = {name, status: 'skip', ms: 0, note: 'writes to the controller; set ALLOW_WRITES=1 and use a scratch controller'}; results.push(rec); return rec; }
  const need = def.needs ?? [];
  const missing = need.filter(n => !({
    project: !!data.projectId, cards: data.cards.length > 0, running: data.running > 0, sessions: data.sessions.length > 0,
    runs: data.runs.length > 0, agents: data.agents.length > 0 || !!data.global, multiproject: data.projects.length > 1, fs: Array.isArray(data.fsRoots) && data.fsRoots.length > 0, directory: !!data.directory,
    m79: !!data.m79 && Array.isArray(data.presets) && data.presets.length > 0, seed79: !!data.globalAgents?.some(a => a.name === 'auditor'), tools: Array.isArray(data.tools) && data.tools.length > 0, att: !!data.att, routes: !!data.routes, memory: !!data.memory, sched: !!data.sched
  })[n]);
  if (missing.length) { rec.status = 'skip'; rec.note = `needs ${missing.join(', ')}`; results.push(rec); return rec; }
  const ctx = await browser.newContext({viewport: vp, reducedMotion: def.reducedMotion ? 'reduce' : 'no-preference'});
  // The board opens in List mode by default in the battery (older tests read the table). Tests that need the kanban or graph set def.boardMode.
  // M7.38: the completed-card fireworks are off in the battery, so a mocked or real board change never animates in another suite. A test
  // that checks them sets def.celebrate. M7.39: firework sounds are off too; def.fireworkSounds turns them on.
  await ctx.addInitScript(([mode, celebrate, fireworkSounds]) => { try { const k = 'entropy.operator.v2'; if (!localStorage.getItem(k)) localStorage.setItem(k, JSON.stringify({boardMode: mode, celebrate, fireworkSounds})); } catch {} }, [def.boardMode ?? 'list', def.celebrate === true, def.fireworkSounds === true]);
  const page = await ctx.newPage();
  const errors = [], writes = [];
  page.on('pageerror', e => errors.push('pageerror: ' + e.message));
  // /api/skills and /api/mcp are probed on purpose and answer 404 (the controller has no such endpoint). Chromium logs
  // every failed resource as a console error, so those two documented probes are ignored. Any other 4xx/5xx is a failure.
  // GET sections (M7.6), /api/providers and /api/extensions (M7.8) answer 404 on an older controller; the UI then shows the default columns and says why.
  const probe = m => /\/api\/(skills|mcp)(\?.*)?$/.test(m.location().url || '') || (/\/api\/(projects\/[^/]+\/(sections|stalled|goals|profiles(\/choices)?|spending(\/(cards|chat))?)|(cards|sessions)\/[^/]+\/spending|providers(\/[^/]+\/auth|\/presets(\/oauth)?)?|tools|chat\/attachments|model-routes|memory\/[a-z]+|schedules|notifications|extensions|lsp|concurrency|readiness|plugins(\/receipts)?|registry\/[a-z]+(\/[a-z]+)?|permissions\/pending|agents\/definitions\/global|interactions|workstations|messages(\/threads)?)(\?.*)?$/.test(m.location().url || '') && /status of 404/.test(m.text()));
  const upkeepProbe = m => /\/api\/(projects\/[^/]+\/(skills-hub|profiles\/[^/]+\/user-model)|messages\/hub\?project=[^&]+)$/.test(m.location().url || '') && /status of 404/.test(m.text());
  page.on('console', m => { if (m.type() === 'error' && !probe(m) && !upkeepProbe(m) && !(def.allowResourceErrors && /Failed to load resource|status of/.test(m.text()))) errors.push('console: ' + m.text() + (m.location().url ? ' @ ' + m.location().url : '')); });
  await blockWrites(ctx, writes);
  const t = {
    page, ctx, data, vp, vpName, browser, assert, BASE,
    async open({view, project = data.projectId, query = ''} = {}) {
      await page.goto(`${BASE}${project ? '?project=' + encodeURIComponent(project) : ''}${query}`);
      await page.locator('.topbar').waitFor();
      await page.evaluate(() => document.fonts.ready); // a late font swap changes the header height; sticky offsets follow one frame later
      await page.waitForTimeout(120);
      if (data.cards.length && project === data.projectId && !def.noWaitRows) {
        // A Kanban column renders no rows while it is scrolled out of view, so bring a column with cards into view first.
        if (def.boardMode === 'kanban') {
          await page.locator(FILLED).first().waitFor({state: 'attached', timeout: 15000});
          await page.evaluate(filled => {
            const board = document.querySelector('.kanban').getBoundingClientRect(), cols = [...document.querySelectorAll(filled)];
            if (!cols.some(c => { const b = c.getBoundingClientRect(); return b.left < board.right && b.right > board.left; }))
              cols[0].scrollIntoView({block: 'nearest', inline: 'nearest'});
          }, FILLED);
        }
        await page.locator({kanban: '.k-card', graph: '.graph .node'}[def.boardMode] ?? 'table.data tbody tr').first().waitFor({timeout: 15000});
      }
      else await page.waitForLoadState('networkidle').catch(() => {});
      if (view && view !== 'board') await t.go(view);
    },
    async shot(file) { if (SHOT_DIR) { fs.mkdirSync(SHOT_DIR, {recursive: true}); await page.screenshot({path: path.join(SHOT_DIR, file)}); } },
    combo: name => page.getByRole('combobox', {name, exact: true}),
    revealColumn: status => page.locator(`.k-col[data-status="${status}"]`).scrollIntoViewIfNeeded(),
    async inspect(name) {
      const drawer = page.getByRole('complementary', {name: 'Card inspector'});
      const groups = {Overview: ['Details', 'Links'], Execution: ['Attempts', 'Workflow'], Changes: ['Workspace', 'Files', 'Patch'], Review: ['Decision', 'Checks', 'Publish'], Activity: ['History', 'Conversations', 'Knowledge']};
      const matches = label => typeof name === 'string' ? label.toLowerCase() === name.toLowerCase() : name.test(label);
      const group = Object.keys(groups).find(g => matches(g) || groups[g].some(matches));
      assert.ok(group, `Unknown inspector destination: ${name}`);
      await drawer.getByRole('tablist', {name: 'Card detail'}).getByRole('tab', {name: group, exact: true}).click();
      const leaf = groups[group].find(matches);
      if (leaf) await drawer.getByRole('tablist', {name: `${group} sections`}).getByRole('tab', {name: new RegExp('^' + leaf)}).click();
      // 3.04: a tab reads its evidence when it opens. Wait until that first read answered (or failed) before the caller reads the panel.
      await drawer.locator('[data-tab-loading]').waitFor({state: 'detached', timeout: 15000});
    },
    async advancedOptions() { await page.locator('.drawer summary').filter({hasText: 'Advanced options'}).click(); },
    async expandFilters() { await page.getByRole('button', {name: /^Filters/, expanded: false}).click(); },
    rail: () => page.getByRole('complementary', {name: 'Workspace'}),
    // Views are in the left rail (M7.18). Below 761px the rail is a slide-over, so open it first; choosing a view closes it again.
    async go(view) { await t.openRail(); await page.locator('#view-' + view).click(); await page.waitForLoadState('networkidle').catch(() => {}); await page.waitForTimeout(250); },
    async openRail() {
      if (vp.width > 760 || await page.locator('.rail.open').count()) return;
      await page.getByRole('navigation', {name: 'Quick navigation'}).getByRole('button', {name: 'More', exact: true}).click();
      await page.waitForTimeout(260);
    },
    // M7.36: create, enroll and clone are on the Projects page.
    createForm: () => page.locator('[data-pj-create]'),
    async openCreateForm() { if (!(await page.locator('[data-pj-create]').count())) await t.go('projects'); const d = page.locator('[data-pj-create] details'); await d.waitFor(); if (await d.getAttribute('open') === null) await d.locator('summary').click(); },
    async openDrawer(title) {
      const row = page.locator('table.data').getByRole('button', {name: title ?? data.cards.find(c => c.status !== 'archived').title, exact: true}).first();
      await row.click(); await page.getByRole('complementary', {name: 'Card inspector'}).waitFor(); await page.waitForTimeout(150);
    },
    errors, writes,
    // Contract failures of the shared fake controller (fake-controller.cjs). They fail the test even with allowErrors.
    contract: []
  };
  require('./fake-controller.cjs').state.current = t.contract;
  try { await def.fn(t); } catch (e) { if (e && e.skip) { rec.status = 'skip'; rec.note = e.message; } else { rec.status = 'fail'; rec.note = (e && e.message || String(e)).split('\n').slice(0, 6).join('\n    '); } }
  if (t.contract.length) { rec.status = 'fail'; rec.note = 'route catalogue contract: ' + [...new Set(t.contract)].join(' | ') + (rec.note ? '\n    ' + rec.note : ''); }
  if (rec.status === 'pass' && writes.length) { rec.status = 'fail'; rec.note = 'blocked write request(s): ' + writes.join(', '); }
  if (rec.status === 'pass' && errors.length && !def.allowErrors) { rec.status = 'fail'; rec.note = 'console/page errors: ' + errors.join(' | '); }
  if (rec.status === 'fail' && SHOT_DIR) { try { fs.mkdirSync(SHOT_DIR, {recursive: true}); await page.screenshot({path: path.join(SHOT_DIR, 'FAIL-' + name.replace(/[^a-z0-9]+/gi, '-').slice(0, 80) + '.png')}); } catch { /* ignore */ } }
  rec.ms = Date.now() - t0;
  await ctx.close();
  results.push(rec);
  return rec;
}

// ---- in-page helpers, used as `page.evaluate(fn, arg)` ----
// Visible rectangle of the first match, or null. Hidden, zero-size and off-screen sheets are null.
const rectOf = sel => {
  const el = document.querySelector(sel); if (!el) return null;
  const cs = getComputedStyle(el); if (cs.display === 'none' || cs.visibility === 'hidden') return null;
  const r = el.getBoundingClientRect(); if (r.width < 1 || r.height < 1) return null;
  if (r.right <= 0 || r.bottom <= 0 || r.left >= innerWidth || r.top >= innerHeight) return null;
  return {left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height};
};
const overlapArea = (a, b) => Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left)) * Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top));

// Topmost-element sampling: returns the share of sample points inside `sel` whose topmost element is inside `sel`.
const coveredShare = sel => {
  const el = document.querySelector(sel); if (!el) return {found: false};
  const r = el.getBoundingClientRect();
  const x0 = Math.max(r.left, 0), x1 = Math.min(r.right, innerWidth), y0 = Math.max(r.top, 0), y1 = Math.min(r.bottom, innerHeight);
  const pts = []; for (const fx of [0.1, 0.5, 0.9]) for (const fy of [0.15, 0.5, 0.85]) pts.push([x0 + (x1 - x0) * fx, y0 + (y1 - y0) * fy]);
  let ok = 0; const bad = [];
  for (const [x, y] of pts) { const top = document.elementFromPoint(x, y); if (top && el.contains(top)) ok++; else bad.push((top?.className || top?.tagName || 'none').toString().slice(0, 40)); }
  return {found: true, ok, total: pts.length, bad};
};

function suite(name, tests) { return {name, tests}; }

async function runAll(suites) {
  const data = await discover();
  console.log(`# base ${BASE}  writes ${ALLOW_WRITES ? 'ALLOWED' : 'blocked'}`);
  console.log(`# data: ${data.projects.length} project(s), open ${data.projectId || 'none'}, ${data.cards.length} cards (${data.running} running), ${data.sessions.length} sessions, ${data.runs.length} runs (${data.live} live), ${data.agents.length} agents${data.errors.length ? ', discovery errors: ' + data.errors.join('; ') : ''}`);
  const browser = await chromium.launch({executablePath: chromiumPath(), args: ['--no-sandbox', '--disable-gpu']});
  let n = 0;
  try {
    for (const s of suites) {
      console.log(`# suite ${s.name}`);
      require('./fake-controller.cjs').state.suite = s.name;
      for (const def of s.tests) {
        const vps = def.viewports ?? [null];
        for (const vp of vps) {
          const label = vp ? `${def.name} [${vp}]` : def.name;
          if (process.env.GREP && !label.includes(process.env.GREP)) continue;
          const r = await runTest(browser, data, def, vp); n++;
          const tag = r.status === 'pass' ? 'ok' : r.status === 'skip' ? 'ok' : 'not ok';
          console.log(`${tag} ${n} - ${r.name}${r.status === 'skip' ? ' # SKIP ' + r.note : ''} (${r.ms} ms)`);
          if (r.status === 'fail') console.log('    ' + r.note);
        }
      }
    }
  } finally { await browser.close(); }
  const c = {pass: 0, fail: 0, skip: 0}; results.forEach(r => c[r.status]++);
  console.log(`\n# total ${results.length}  pass ${c.pass}  fail ${c.fail}  skip ${c.skip}`);
  if (process.env.REPORT) fs.writeFileSync(process.env.REPORT, JSON.stringify({base: BASE, data: {projects: data.projects.length, cards: data.cards.length, running: data.running, sessions: data.sessions.length, runs: data.runs.length}, counts: c, results}, null, 2));
  return c.fail ? 1 : 0;
}

module.exports = {blockWrites, Skip, BASE, VIEWPORTS, VIEWS, ALLOW_WRITES, assert, suite, runAll, rectOf, overlapArea, coveredShare, getJson};
