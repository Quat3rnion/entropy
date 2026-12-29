// M7.18: the Git view (status, timeline with graph lanes, commit detail and diff, file history, branches, stashes) and the card Worktree section.
// The read-only pass runs against the SCRATCH controller's real git checkout (scratch.sh builds a fixture history) and, where a state is impractical
// to produce read-only (an unmerged refusal, a dirty worktree, a stash), against small page.route mocks. WRITE tests change the real scratch checkout.
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'git');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {pick} = H;

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const VP = ['desktop', 'tablet', 'mobile'];
const P = t => t.data.projectId;
const C = t => t.data.cards.find(c => c.status !== 'archived');
const call = async (method, p, body) => { const r = await fetch(BASE + 'api' + p, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined}); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };
const git = async t => { await t.open({view: 'git'}); await t.page.locator('[data-git-status]').waitFor(); await t.page.waitForTimeout(250); };
const repo = async t => { const r = await call('GET', `/git/overview?project=${P(t)}&limit=1`); if (r.status !== 200) throw Object.assign(new Error('the controller has no git checkout for this project: ' + JSON.stringify(r.body)), {skip: true}); return r.body; };
const tab = (t, name) => t.page.locator('#git-' + name);
// Mocked tests give the project a directory in the loaded project list, so the page asks the (mocked) git routes. Without it the page knows
// there is no checkout and asks nothing, which is right on a host like the live one and is tested on its own below.
const withDir = t => fake(t.page).route(['GET /api/projects'], async r => { const list = await (await r.fetch()).json(); return json(r, list.map(p => ({...p, directory: p.directory || '/srv/mock-checkout', ssh_location: null}))); });
const at = new Date(Date.now() - 3600e3).toISOString();
const ROW = (sha, parents, o = {}) => ({sha: sha.padEnd(40, '0'), short_sha: sha.slice(0, 7), parents: parents.map(p => p.padEnd(40, '0')), subject: `Commit ${sha}`, author: 'Ana', email: 'ana@example.invalid', at, refs: [], files_changed: 1, insertions: 2, deletions: 1, ...o});

module.exports = suite('git', [
  {name: 'SSH Git reads the remote checkout when the local directory is null', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    const directory = '/home/dev/my app', overview = await repo(t);
    await fake(t.page).json('GET /api/projects', t.data.projects.map(p => ({...p, directory: null, ssh_location: {profile_id: 'ssh-builder', directory}})));
    await fake(t.page).json('GET /api/git/overview', overview);
    await git(t);
    const status = t.page.locator('[data-git-status]');
    await status.locator('[data-git-branch]').waitFor({timeout: 4000});
    assert.equal(await status.locator('[data-git-branch]').innerText(), overview.status.branch);
    assert.match(await status.innerText(), /SSH.*\/home\/dev\/my app/);
    await noOverflow(t); await t.shot(`ssh-git-${t.vpName}.png`);
  }},
  // ================= no directory =================
  {name: 'git: Git is a main view before GitLab; with no enrolled directory it says so, says what to do, and links to Project location', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => { await withDir(t);
    await fake(t.page).route(['GET /api/git/overview'], r => json(r, {error: 'the project has no enrolled directory'}, 400)); await git(t);
    const tabs = await t.page.locator('nav[aria-label=Views] [data-view]').evaluateAll(es => es.map(e => e.textContent.trim()));
    const start = tabs.indexOf('Files');
    assert.deepEqual(tabs.slice(start, start + 4), ['Files', 'Terminal', 'Git', 'Forge']);
    const e = t.page.locator('[data-git-nodir]'); await e.waitFor(); assert.match(await e.innerText(), /No project directory[\s\S]*Project location[\s\S]*this project has no directory/); assert.equal(await t.page.locator('#git-timeline').count(), 0, 'tabs shown with no checkout');
    await t.shot(`git-nodir-${t.vpName}.png`); await noOverflow(t); await e.getByRole('button', {name: 'Open Project location'}).click(); await t.page.waitForTimeout(300); assert.ok(await t.page.getByRole('heading', {name: /Project location|Creating a project/}).first().isVisible());
  }},
  {name: 'git: when the loaded project list says no directory is enrolled, no git request is made; Ask the controller again asks and shows its answer', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const gets = []; await fake(t.page).route(['GET /api/projects'], async r => { const res = await r.fetch(); const list = await res.json(); return json(r, list.map(p => ({...p, directory: null, ssh_location: null}))); });
    await fake(t.page).route(['GET /api/git/overview'], r => { gets.push(r.request().url()); return json(r, {error: 'the project has no enrolled directory'}, 400); });
    await t.open(); await t.page.waitForTimeout(600); await t.go('git'); await t.page.locator('[data-git-nodir]').waitFor(); assert.match(await t.page.locator('[data-git-error]').innerText(), /git was not asked/);
    await t.page.waitForTimeout(400); assert.equal(gets.length, 0, 'git was asked: ' + gets.join()); await t.shot(`git-nodir-list-${t.vpName}.png`); await noOverflow(t);
    await t.page.locator('[data-git-recheck]').click(); await t.page.waitForFunction(() => /The controller said/.test(document.querySelector('[data-git-error]')?.textContent ?? '')); assert.equal(gets.length, 1); assert.match(gets[0], /\/api\/git\/overview/);
  }},
  {name: 'git: a directory that is not a repository and any other git error are alerts with the controller text', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => { await withDir(t);
    await fake(t.page).route(['GET /api/git/overview'], r => json(r, {error: 'not a git repository: fatal: not a git repository (or any of the parent directories): .git'}, 400)); await git(t);
    const e = t.page.locator('[data-git-error]'); await e.waitFor(); assert.equal(await e.getAttribute('role'), 'alert'); assert.match(await e.innerText(), /not a git repository\. [\s\S]*not a git repository: fatal/);
  }},

  // ================= status and timeline (real checkout) =================
  {name: 'git status: branch, upstream, uncommitted count and HEAD come from the real checkout', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const o = await repo(t); await git(t); const s = t.page.locator('[data-git-status]'); await s.locator('[data-git-branch]').waitFor();
    assert.equal(await s.locator('[data-git-branch]').innerText(), o.status.branch); assert.equal(await s.locator('[data-git-head]').innerText(), o.status.head); assert.match(await s.locator('[data-git-dirty]').innerText(), new RegExp(`^${o.status.dirty_files} file`));
    assert.match(await s.locator('[data-git-sync]').innerText(), o.status.upstream ? /ahead|behind|up to date/ : /no upstream/); await t.shot(`git-status-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'git timeline: rows show short sha, subject, author, date, refs and +/- from the controller; graph lanes are drawn; first parent is on by default and explained', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await repo(t); const tl = (await call('GET', `/git/timeline?project=${P(t)}&limit=40&first_parent=1`)).body; await git(t); const rows = t.page.locator('[data-git-timeline] .git-list > li'); await rows.first().waitFor();
    assert.equal(await rows.count(), tl.commits.length); const c0 = tl.commits[0]; const r0 = t.page.locator(`[data-commit="${c0.short_sha}"]`); assert.match(await r0.innerText(), new RegExp(`${c0.short_sha}[\\s\\S]*${c0.subject.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}[\\s\\S]*${c0.author}`));
    if (c0.refs.length) assert.ok(await r0.locator('[data-ref]').count() >= 1); assert.ok(await t.page.locator('[data-first-parent] input').isChecked()); assert.match(await t.page.locator('[data-fp-note]').innerText(), /First parent follows only the main line/);
    assert.equal(await t.page.locator('.gg-node').count(), tl.commits.length); assert.ok(await t.page.locator('.gg line').count() > 0);
    const merge = tl.commits.find(c => c.parents.length > 1); if (merge) assert.ok(await t.page.locator(`[data-commit="${merge.short_sha}"] .gg-node.merge`).count() === 1, 'the merge commit is not marked');
    await t.shot(`git-timeline-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'git timeline: Load more pages with the since cursor (first parent) and stops when has_more is false; without first parent every branch shows and lanes open for the merged branch', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await repo(t); const gets = []; t.page.on('request', r => { if (/\/api\/git\/timeline/.test(r.url())) gets.push(r.url().split('/api')[1]); });
    await git(t); await t.page.getByRole('group', {name: 'Per page'}).getByRole('button', {name: '20'}).click(); const rows = t.page.locator('[data-git-timeline] .git-list > li'); await t.page.waitForFunction(() => document.querySelectorAll('[data-git-timeline] .git-list > li').length === 20);
    const first = await rows.evaluateAll(es => es.map(e => e.dataset.commit)); await t.page.locator('[data-more]').click(); await t.page.waitForFunction(n => document.querySelectorAll('[data-git-timeline] .git-list > li').length > n, 20);
    assert.match(gets.at(-1), new RegExp(`since=${first.at(-1)}`)); const all = await rows.evaluateAll(es => es.map(e => e.dataset.commit)); assert.equal(new Set(all).size, all.length, 'a commit is listed twice'); assert.deepEqual(all.slice(0, 20), first);
    const full = (await call('GET', `/git/timeline?project=${P(t)}&limit=200&first_parent=1`)).body.commits.map(c => c.short_sha); assert.deepEqual(all, full.slice(0, all.length), 'paged order differs from one big page');
    if (all.length === full.length) { assert.equal(await t.page.locator('[data-more]').count(), 0); assert.match(await t.page.locator('[data-page-info]').innerText(), /all loaded/); }
    await t.page.locator('[data-first-parent] input').uncheck(); await t.page.waitForTimeout(800); assert.match(gets.at(-1), /first_parent=0/); assert.match(await t.page.locator('[data-fp-note]').innerText(), /Every branch and tag is shown/);
    const lanes = await t.page.locator('.gg').first().evaluate(e => e.getBoundingClientRect().width); const allTl = (await call('GET', `/git/timeline?project=${P(t)}&limit=20&first_parent=0`)).body; if (allTl.commits.some(c => c.parents.length > 1)) assert.ok(lanes >= 24, 'no second lane was drawn: ' + lanes);
    await t.shot(`git-timeline-all-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'git timeline: the branch filter is a loaded select of local branches and goes to the controller raw', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await repo(t); const br = (await call('GET', `/git/branches?project=${P(t)}`)).body; const other = br.find(b => !b.current && b.name.includes('/')); if (!other) throw Object.assign(new Error('the fixture has no other branch'), {skip: true});
    const gets = []; t.page.on('request', r => { if (/\/api\/git\/timeline/.test(r.url())) gets.push(r.url()); }); await git(t); await t.page.locator('[data-git-timeline] .git-list > li').first().waitFor();
    await pick(t, 'Branch', new RegExp('^' + other.name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))); await t.page.waitForTimeout(800); assert.ok(gets.at(-1).includes(`branch=${other.name}`), gets.at(-1)); const tl = (await call('GET', `/git/timeline?project=${P(t)}&limit=40&first_parent=1&branch=${other.name}`)).body;
    assert.equal(await t.page.locator('[data-git-timeline] .git-list > li').first().getAttribute('data-commit'), tl.commits[0].short_sha);
  }},
  {name: 'git commit: a row opens the files table and the unified diff as text with add/del/hunk colours; File history lists the commits of one file and goes back', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await repo(t); const tl = (await call('GET', `/git/timeline?project=${P(t)}&limit=40&first_parent=1`)).body; const c = tl.commits.find(x => x.parents.length === 1 && x.files_changed >= 1) ?? tl.commits[0];
    await git(t); await t.page.locator(`[data-commit="${c.short_sha}"] .git-open`).click(); const d = t.page.locator(`[data-git-commit="${c.sha}"]`); await d.locator('[data-file]').first().waitFor();
    const detail = (await call('GET', `/git/commit?project=${P(t)}&sha=${c.sha}`)).body; assert.equal(await d.locator('[data-file]').count(), detail.summary.files.length); assert.equal(await d.locator('[data-full-sha]').innerText(), c.sha);
    const f0 = detail.summary.files[0]; assert.match(await d.locator(`[data-file="${f0.path}"]`).innerText(), new RegExp(`\\+${f0.insertions}[\\s\\S]*-${f0.deletions}`));
    assert.ok(await d.locator('.udiff .dl[data-k="hunk"]').count() >= 1); assert.ok(await d.locator('.udiff .dl[data-k="add"]').count() >= 1); assert.equal(await d.locator('.udiff script, .udiff a, .udiff img').count(), 0, 'diff text became HTML');
    assert.equal(await d.locator('.udiff .dl').first().evaluate(e => getComputedStyle(e).boxShadow), 'none'); await t.shot(`git-commit-${t.vpName}.png`); await noOverflow(t);
    await d.locator(`[data-file="${f0.path}"] [data-file-history]`).click(); await t.page.locator('[data-history] > li').first().waitFor(); assert.equal(await t.page.locator('[data-history-path]').innerText(), f0.path);
    const h = (await call('GET', `/git/file_history?project=${P(t)}&path=${f0.path}&limit=50`)).body; assert.equal(await t.page.locator('[data-history] > li').count(), h.length); await t.shot(`git-history-${t.vpName}.png`);
    await t.page.locator('[data-history-back]').click(); await t.page.locator('[data-git-timeline] .git-list > li').first().waitFor();
  }},
  {name: 'git commit: the commit diff is untrusted text (HTML in a patch never renders); a truncated patch says so; a controller error is an alert', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => { await withDir(t);
    const tl = {commits: [ROW('aaa1111', ['bbb2222'], {refs: [{name: 'main', kind: 'head'}, {name: 'v1', kind: 'tag'}]}), ROW('bbb2222', ['ccc3333']), ROW('ccc3333', [])], graph: [], has_more: false, branch: 'main'};
    tl.graph = tl.commits.map(c => ({sha: c.sha, parents: c.parents, refs: c.refs}));
    await fake(t.page).route(['GET /api/git/overview'], r => json(r, {status: {branch: 'main', upstream: null, ahead: 0, behind: 0, dirty_files: 0, head: 'aaa1111'}, timeline: tl, branches: [], stashes: []}));
    await fake(t.page).route(['GET /api/git/timeline'], r => json(r, tl)); await fake(t.page).route(['GET /api/git/branches', 'POST /api/git/branches'], r => json(r, []));
    await fake(t.page).route(['GET /api/git/commit'], r => { const sha = new URL(r.request().url()).searchParams.get('sha'); return sha.startsWith('bbb') ? json(r, {error: 'git failed: fatal: bad object'}, 400) : json(r, {summary: {sha, files: [{path: 'web/x.html', insertions: 1, deletions: 0, binary: false}, {path: 'logo.png', insertions: 0, deletions: 0, binary: true}], truncated: true}, patch: 'diff --git a/web/x.html b/web/x.html\n--- a/web/x.html\n+++ b/web/x.html\n@@ -0,0 +1 @@\n+<script>window.__gitPwned=1</script><img src=x onerror="window.__gitPwned=2">\n'}); });
    await git(t); await t.page.locator('[data-commit="aaa1111"] .git-open').click(); const d = t.page.locator('[data-git-commit]'); await d.locator('.udiff').waitFor();
    assert.match(await d.locator('.udiff').innerText(), /<script>window\.__gitPwned=1<\/script>/); assert.equal(await d.locator('.udiff script, .udiff img').count(), 0); assert.equal(await t.page.evaluate(() => window.__gitPwned ?? 0), 0);
    assert.match(await d.locator('[data-diff-truncated]').innerText(), /longer than 256 KB/); assert.match(await d.locator('[data-file="logo.png"]').innerText(), /binary/); assert.match(await d.innerText(), /HEAD -> main[\s\S]*tag v1/);
    await t.page.locator('[data-commit="bbb2222"] .git-open').click(); await t.page.locator('[data-commit-error]').waitFor(); assert.match(await t.page.locator('[data-commit-error]').innerText(), /bad object/);
  }},

  {name: 'git: null line counts show as not counted (never +0 -0); a merge commit with no patch lines has no Diff target and says so; history clears the open commit (CD-2, CD-3, CD-13)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => { await withDir(t);
    const merge = ROW('fee1111', ['aaa2222', 'dd33333'], {insertions: null, deletions: null, files_changed: 1}), base = ROW('aaa2222', [], {insertions: 3, deletions: 0});
    const tl = {commits: [merge, base], graph: [merge, base].map(c => ({sha: c.sha, parents: c.parents, refs: []})), has_more: false, branch: 'main'};
    await fake(t.page).route(['GET /api/git/overview'], r => json(r, {status: {branch: 'main', upstream: null, ahead: 0, behind: 0, dirty_files: 0, head: 'fee1111'}, timeline: tl, branches: [], stashes: []}));
    await fake(t.page).route(['GET /api/git/timeline'], r => json(r, tl)); await fake(t.page).route(['GET /api/git/branches'], r => json(r, []));
    await fake(t.page).route(['GET /api/git/commit'], r => json(r, {summary: {sha: merge.sha, files: [{path: 'src/feature.rs', insertions: null, deletions: null, binary: false}], truncated: false}, patch: ''}));
    await fake(t.page).route(['GET /api/git/file_history'], r => json(r, [{...merge}, {...base, insertions: null, deletions: null}]));
    await git(t); const mrow = t.page.locator('[data-commit="fee1111"]'); await mrow.waitFor();
    assert.match(await mrow.locator('[data-stat]').innerText(), /lines not counted/); assert.doesNotMatch(await mrow.innerText(), /\+0|-0/); assert.match(await t.page.locator('[data-commit="aaa2222"] [data-stat]').innerText(), /\+3[\s\S]*-0/);
    await mrow.locator('.git-open').click(); const d = t.page.locator('[data-git-commit]'); await d.locator('[data-file]').first().waitFor();
    assert.match(await d.locator('[data-commit-lines]').innerText(), /lines not counted/); assert.match(await d.locator('[data-file="src/feature.rs"]').innerText(), /not counted/);
    assert.equal(await d.locator('[data-file-diff]').count(), 0, 'a Diff button with no target'); assert.equal(await d.locator('[data-no-patch]').count(), 1);
    assert.match(await d.locator('[data-diff-empty]').innerText(), /no patch lines for this merge against its first parent/); await t.shot(`git-merge-nullcounts-${t.vpName}.png`); await noOverflow(t);
    await d.locator('[data-file-history]').click(); await t.page.locator('[data-history] > li').first().waitFor(); assert.equal(await t.page.locator('[data-git-commit]').count(), 0, 'the commit detail stayed open beside the history');
    assert.deepEqual(await t.page.locator('[data-history] [data-stat]').evaluateAll(es => es.map(e => e.dataset.lines)), ['unknown', 'unknown']); await t.shot(`git-history-nullcounts-${t.vpName}.png`);
  }},
  {name: 'git commit: a file diff longer than 400 lines is folded behind a Show button (CD-10)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => { await withDir(t);
    const c = ROW('bbb1111', [], {insertions: 500, deletions: 0}); const tl = {commits: [c], graph: [{sha: c.sha, parents: [], refs: []}], has_more: false, branch: 'main'};
    const big = 'diff --git a/big.log b/big.log\n--- /dev/null\n+++ b/big.log\n@@ -0,0 +1,500 @@\n' + Array.from({length: 500}, (_, i) => '+' + 'x'.repeat(i % 7 ? 20 : 300)).join('\n') + '\n';
    await fake(t.page).route(['GET /api/git/overview'], r => json(r, {status: {branch: 'main', upstream: null, ahead: 0, behind: 0, dirty_files: 0, head: 'bbb1111'}, timeline: tl, branches: [], stashes: []}));
    await fake(t.page).route(['GET /api/git/timeline'], r => json(r, tl)); await fake(t.page).route(['GET /api/git/branches'], r => json(r, []));
    await fake(t.page).route(['GET /api/git/commit'], r => json(r, {summary: {sha: c.sha, files: [{path: 'big.log', insertions: 500, deletions: 0, binary: false}], truncated: false}, patch: big}));
    await git(t); await t.page.locator('[data-commit="bbb1111"] .git-open').click(); const d = t.page.locator('[data-git-commit]'); await d.locator('[data-diff-folded]').waitFor(); assert.equal(await d.locator('.udiff').count(), 0);
    await d.locator('[data-diff-show]').click(); await d.locator('.udiff').waitFor(); assert.equal(await d.locator('.udiff .dl').count(), 504);
    if (t.vp.width < 640) { const o = await d.locator('.udiff').evaluate(e => e.scrollWidth - e.clientWidth); assert.ok(o <= 1, 'long lines scroll sideways on a phone: ' + o); }
    await t.shot(`git-bigdiff-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'git branches: the main checkout is not called a worktree, and the switch dialog focuses Cancel (CD-14, CD-15)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => { await withDir(t);
    const dir = t.data.projects.find(p => p.id === P(t))?.directory || '/srv/mock-checkout';
    const list = [{name: 'main', current: true, head: 'a', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'a', worktree: dir + '/'}, {name: 'feature/x', current: false, head: 'b', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'a', worktree: null}];
    await fake(t.page).route(['GET /api/git/overview'], r => json(r, {status: {branch: 'main', upstream: null, ahead: 0, behind: 0, dirty_files: 0, head: 'a'}, timeline: {commits: [], graph: [], has_more: false, branch: 'main'}, branches: list, stashes: []}));
    await fake(t.page).route(['GET /api/git/timeline'], r => json(r, {commits: [], graph: [], has_more: false, branch: 'main'})); await fake(t.page).route(['GET /api/git/branches'], r => json(r, list));
    await git(t); await tab(t, 'branches').click(); const b = t.page.locator('[data-git-branches]'); const m = b.locator('[data-branch="main"]'); await m.waitFor();
    assert.equal(await m.locator('[data-worktree-path]').count(), 0); assert.match(await m.locator('[data-main-checkout]').innerText(), /Main checkout/);
    await b.locator('[data-branch="feature/x"] [data-checkout]').click(); const dlg = t.page.getByRole('dialog'); await dlg.waitFor(); await t.page.waitForTimeout(150);
    assert.equal(await t.page.evaluate(() => document.activeElement?.textContent.trim()), 'Cancel'); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(150); assert.equal(await dlg.count(), 0, 'Enter on the first focus did not cancel');
  }},

  // ================= branches =================
  {name: 'git branches: local and remote-tracking groups, current marker, upstream with ahead/behind, last commit and worktree path; the unavailable operations are named', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => { await withDir(t);
    const card = C(t);
    await fake(t.page).route(['GET /api/git/branches', 'POST /api/git/branches'], r => json(r, [
      {name: 'main', current: true, head: 'aaa1111', upstream: 'origin/main', ahead: 2, behind: 1, last_commit_subject: 'Ship it', last_commit_at: at, last_commit_author: 'Ana', worktree: '/srv/app'},
      {name: 'feature/x', current: false, head: 'bbb2222', upstream: null, ahead: 0, behind: 0, last_commit_subject: 'WIP', last_commit_at: at, last_commit_author: 'Bo', worktree: null},
      {name: `entropy/${card.id}`, current: false, head: 'ccc3333', upstream: null, ahead: 0, behind: 0, last_commit_subject: 'Card work', last_commit_at: at, last_commit_author: 'worker', worktree: '/arboretum/wt-x'},
      {name: 'origin/main', current: false, head: 'ddd4444', upstream: null, ahead: 0, behind: 0, last_commit_subject: 'Ship it', last_commit_at: at, last_commit_author: 'Ana', worktree: null}]));
    await fake(t.page).route(['GET /api/git/overview'], r => json(r, {status: {branch: 'main', upstream: 'origin/main', ahead: 2, behind: 1, dirty_files: 0, head: 'aaa1111'}, timeline: {commits: [], graph: [], has_more: false, branch: 'main'}, branches: [], stashes: []})); await fake(t.page).route(['GET /api/git/timeline'], r => json(r, {commits: [], graph: [], has_more: false, branch: 'main'}));
    await git(t); await tab(t, 'branches').click(); const b = t.page.locator('[data-git-branches]'); await b.locator('[data-branch]').first().waitFor();
    assert.deepEqual(await b.locator('[aria-label="Local branches"] [data-branch]').evaluateAll(es => es.map(e => e.dataset.branch)), ['main', `entropy/${card.id}`, 'feature/x']); assert.deepEqual(await b.locator('[aria-label="Remote-tracking branches"] [data-branch]').evaluateAll(es => es.map(e => e.dataset.branch)), ['origin/main']);
    const m = b.locator('[data-branch="main"]'); assert.ok(await m.locator('[data-current-mark]').isVisible()); assert.match(await m.locator('[data-ab]').innerText(), /2 ahead, 1 behind/); assert.equal(await m.locator('[data-worktree-path]').innerText(), '/srv/app'); assert.equal(await m.locator('[data-checkout]').count(), 0);
    const w = b.locator(`[data-branch="entropy/${card.id}"]`); assert.ok(await w.locator('[data-card-branch]').isVisible()); assert.match(await w.innerText(), /remove the worktree first/); assert.ok(await w.locator('[data-checkout]').isDisabled());
    assert.match(await b.locator('[data-unavailable]').innerText(), /Reset, clean, rebase and force-push are intentionally not available/); await t.shot(`git-branches-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'git branches: the name is checked before any request; create, create-and-switch and the switch dialog warn about uncommitted changes; a refused delete shows git\'s words', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => { await withDir(t);
    const posts = []; const list = [{name: 'main', current: true, head: 'a', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'a', worktree: null}, {name: 'feature/x', current: false, head: 'b', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'a', worktree: null}];
    await fake(t.page).route(['GET /api/git/overview'], r => json(r, {status: {branch: 'main', upstream: null, ahead: 0, behind: 0, dirty_files: 3, head: 'a'}, timeline: {commits: [], graph: [], has_more: false, branch: 'main'}, branches: list, stashes: []}));
    await fake(t.page).route(['GET /api/git/timeline'], r => json(r, {commits: [], graph: [], has_more: false, branch: 'main'}));
    await fake(t.page).route(['GET /api/git/branches', 'POST /api/git/branches'], r => { if (r.request().method() === 'GET') return json(r, list); const b = JSON.parse(r.request().postData()); posts.push(b);
      if (b.action === 'delete') return json(r, {error: "git failed: error: the branch 'feature/x' is not fully merged.\nIf you are sure you want to delete it, run 'git branch -D feature/x'"}, 400);
      if (b.action === 'checkout') return json(r, {error: 'git failed: error: Your local changes to the following files would be overwritten by checkout:\n\tREADME.md'}, 400); list.push({...list[1], name: b.name}); return json(r, {action: b.action, branch: b.name, done: true}); });
    await git(t); await tab(t, 'branches').click(); const b = t.page.locator('[data-git-branches]'); await b.locator('[data-branch]').first().waitFor(); const n = b.locator('[data-branch-name]');
    await n.fill('bad name'); assert.match(await b.locator('[data-problem]').innerText(), /spaces/); assert.ok(await b.locator('[data-create]').isDisabled()); await n.fill('feature/x'); assert.match(await b.locator('[data-problem]').innerText(), /exists/); await n.fill('a..b'); assert.match(await b.locator('[data-problem]').innerText(), /not a valid/); assert.equal(posts.length, 0);
    assert.match(await b.innerText(), /takes uncommitted changes along \(3 files now\)/); await n.fill('feature/new'); await b.locator('[data-create]').click(); await b.locator('[data-branch-done]').waitFor(); assert.deepEqual(posts.at(-1), {project_id: P(t), action: 'create', name: 'feature/new'});
    await n.fill('feature/new2'); await b.locator('[data-create-switch]').click(); await t.page.waitForFunction(() => /switched/.test(document.querySelector('[data-branch-done]')?.textContent ?? '')); assert.equal(posts.at(-1).action, 'checkout_new');
    await b.locator('[data-branch="feature/x"] [data-checkout]').click(); const dlg = t.page.getByRole('dialog'); await dlg.waitFor(); assert.match(await dlg.locator('[data-dirty-warn]').innerText(), /3 uncommitted files\.[\s\S]*git refuses the switch/); await t.shot(`git-checkout-${t.vpName}.png`);
    await dlg.locator('[data-checkout-confirm]').click(); await dlg.locator('[data-checkout-error]').waitFor(); assert.match(await dlg.locator('[data-checkout-error]').innerText(), /would be overwritten by checkout/); await t.page.keyboard.press('Escape');
    const x = b.locator('[data-branch="feature/x"]'); await x.getByRole('button', {name: 'Delete'}).click(); assert.equal(posts.filter(p => p.action === 'delete').length, 0); await x.getByRole('button', {name: 'Confirm delete'}).click(); await x.locator('[data-branch-error]').waitFor();
    assert.match(await x.locator('[data-branch-error]').innerText(), /Git refused\.[\s\S]*not fully merged/); assert.equal(await b.locator('[data-branch="main"] [data-checkout]').count(), 0); await noOverflow(t);
  }},

  // ================= stashes =================
  {name: 'git stashes: rows show ref, message, branch and date; Apply is direct, Pop asks first, Drop is two steps; a conflicted apply shows git\'s words and keeps the stash', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => { await withDir(t);
    const posts = []; let list = [{index: 0, message: 'try a faster parser', branch: 'main', at, sha: 'f'.repeat(40)}, {index: 1, message: 'old idea', branch: 'feature/x', at, sha: 'e'.repeat(40)}];
    await fake(t.page).route(['GET /api/git/overview'], r => json(r, {status: {branch: 'main', upstream: null, ahead: 0, behind: 0, dirty_files: 0, head: 'a'}, timeline: {commits: [], graph: [], has_more: false, branch: 'main'}, branches: [], stashes: list}));
    await fake(t.page).route(['GET /api/git/timeline'], r => json(r, {commits: [], graph: [], has_more: false, branch: 'main'}));
    await fake(t.page).route(['GET /api/git/stashes', 'POST /api/git/stashes'], r => { if (r.request().method() === 'GET') return json(r, list); const b = JSON.parse(r.request().postData()); posts.push(b);
      if (b.action === 'apply' && b.index === 1) return json(r, {error: 'git failed: CONFLICT (content): Merge conflict in README.md'}, 400);
      if (b.action === 'pop' || b.action === 'drop') list = list.filter(s => s.index !== b.index).map((s, i) => ({...s, index: i})); return json(r, {action: b.action, index: b.index, done: true}); });
    await git(t); await tab(t, 'stashes').click(); const s = t.page.locator('[data-git-stashes]'); await s.locator('[data-stash]').first().waitFor(); assert.match(await s.locator('[data-stash="0"]').innerText(), /stash@\{0\}[\s\S]*try a faster parser[\s\S]*on main/);
    assert.ok(await s.locator('[data-stash-push]').isDisabled(), 'stash offered on a clean checkout'); assert.match(await s.locator('[data-stash-note]').innerText(), /Apply keeps the stash[\s\S]*stash stays in the list/); await t.shot(`git-stashes-${t.vpName}.png`); await noOverflow(t);
    await s.locator('[data-stash="0"] [data-apply]').click(); await s.locator('[data-stash-done]').waitFor(); assert.deepEqual(posts.at(-1), {project_id: P(t), action: 'apply', index: 0});
    await s.locator('[data-stash="1"] [data-apply]').click(); await s.locator('[data-stash="1"] [data-stash-row-error]').waitFor(); assert.match(await s.locator('[data-stash="1"] [data-stash-row-error]').innerText(), /Merge conflict in README\.md/); assert.equal(await s.locator('[data-stash]').count(), 2);
    await s.locator('[data-stash="0"] [data-pop]').click(); const dlg = t.page.getByRole('dialog'); await dlg.waitFor(); assert.match(await dlg.locator('[data-pop-intro]').innerText(), /removes it from the list[\s\S]*git keeps the stash/); assert.equal(posts.filter(p => p.action === 'pop').length, 0);
    await dlg.locator('[data-pop-confirm]').click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-stash]').length === 1); assert.deepEqual(posts.at(-1), {project_id: P(t), action: 'pop', index: 0});
    const r = s.locator('[data-stash="0"]'); await r.getByRole('button', {name: 'Drop'}).click(); assert.equal(posts.filter(p => p.action === 'drop').length, 0); await r.getByRole('button', {name: 'Confirm drop'}).click(); await s.locator('[data-no-stashes]').waitFor(); assert.equal(posts.at(-1).action, 'drop');
  }},

  // ================= card worktree =================
  {name: 'card worktree: with none the section offers Provision and never provisions by itself; the base branch is a loaded select in the run settings', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const card = C(t), gets = []; t.page.on('request', r => { if (/\/worktree/.test(r.url())) gets.push(r.method() + ' ' + r.url()); });
    await t.open(); await t.openDrawer(card.title); await t.inspect('Workspace'); const w = t.page.locator('[data-card-worktree]'); await w.waitFor();
    await w.locator('[data-no-worktree], [data-worktree], [data-worktree-nodir]').first().waitFor(); assert.equal(gets.length, 0, 'opening the inspector called GET worktree, which provisions: ' + gets.join());
    if (await w.locator('[data-worktree-nodir]').count()) return;
    await require('./_shared.cjs').explanation(w, 'About card worktrees', /board data has no worktree field/);
    assert.ok(await w.getByRole('button', {name: 'Provision worktree'}).isVisible());
    await w.locator('[data-override-form] input[type=checkbox]').waitFor();
    await t.combo('Base branch').click(); await t.page.locator('ul[role=listbox] li').first().waitFor(); await t.page.keyboard.press('Escape'); await t.shot(`git-worktree-none-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'card worktree: a dirty refusal says why and offers no forced removal; Remove is two steps; saving the run settings sends the other fields unchanged', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const card = C(t), calls = []; const br = [{name: 'main', current: true, head: 'a', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'a', worktree: '/srv'}, {name: 'dev', current: false, head: 'b', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'a', worktree: null}, {name: `entropy/${card.id}`, current: false, head: 'c', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'w', worktree: '/arboretum/wt-card'}];
    await fake(t.page).route(['GET /api/git/branches', 'POST /api/git/branches'], r => json(r, br)); await withDir(t);
    await fake(t.page).route(['GET /api/cards/{card}/execution', 'PUT /api/cards/{card}/execution', 'DELETE /api/cards/{card}/worktree', 'GET /api/cards/{card}/worktree'], r => { const req = r.request(), u = req.url(); calls.push({m: req.method(), u: u.split('/api')[1], body: req.postData() ? JSON.parse(req.postData()) : null});
      if (/execution/.test(u)) return req.method() === 'GET' ? json(r, {card_id: card.id, model: 'm-1', provider: null, skills: ['review'], tool_allow: ['read'], credential_scope: null, worktree: false, base_branch: null, max_turns: 73, unlimited_run_budget: true, revision: 4}) : json(r, {...JSON.parse(req.postData()), card_id: card.id, revision: 5});
      if (req.method() === 'DELETE') return json(r, {error: 'the worktree has 2 uncommitted file(s); commit or stash them, or pass force'}, 400);
      return json(r, {card_id: card.id, path: '/arboretum/wt-card', branch: `entropy/${card.id}`, base_branch: 'main', existing: true}); }, {url: new RegExp(`/api/cards/${card.id}/(worktree|execution)(\\?.*)?$`)});
    await t.open(); await t.openDrawer(card.title); await t.inspect('Workspace'); const w = t.page.locator('[data-card-worktree]'); await w.locator('[data-worktree]').waitFor();
    assert.equal(await w.locator('[data-worktree-path]').innerText(), '/arboretum/wt-card'); assert.match(await w.locator('[data-worktree-state]').innerText(), /listed by git for this card's branch/); assert.equal(calls.filter(c => /worktree/.test(c.u)).length, 0);
    await w.locator('[data-worktree-show]').click(); await w.locator('[data-worktree-base]').waitFor(); assert.equal(await w.locator('[data-worktree-base]').innerText(), 'main');
    await w.getByRole('button', {name: 'Remove worktree'}).click(); assert.equal(calls.filter(c => c.m === 'DELETE').length, 0); await w.getByRole('button', {name: 'Confirm remove'}).click(); await w.locator('[data-worktree-remove-error]').waitFor();
    assert.match(await w.locator('[data-worktree-remove-error]').innerText(), /Not removed\.[\s\S]*2 uncommitted file[\s\S]*Commit or stash the 2 files[\s\S]*does not force/); assert.ok(calls.filter(c => c.m === 'DELETE').every(c => !/force/.test(c.u)), 'force was sent'); await t.shot('git-worktree-dirty.png');
    await w.locator('[data-override-worktree]').check();
    const branch = t.combo('Base branch');
    await branch.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.page.waitForTimeout(150);
    await branch.click(); await branch.fill('dev');
    await t.page.getByRole('option', {name: /^dev/}).waitFor({timeout: 2000});
    await branch.press('Enter');
    await w.locator('[data-override-save]').click(); await w.getByText('Saved.', {exact: true}).waitFor(); const put = calls.find(c => c.m === 'PUT');
    assert.deepEqual(put.body, {model: 'm-1', provider: null, skills: ['review'], tool_allow: ['read'], credential_scope: null, worktree: true, base_branch: 'dev', max_turns: 73, unlimited_run_budget: true, revision: 4}); assert.ok(!br.slice(0, 2).some(b => b.name === `entropy/${card.id}`));
  }},

  // ================= real controller =================
  {name: 'live read-only: the Git view shows the real controller answer for this project (status, or the no-directory state) and nothing is written', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const o = await call('GET', `/git/overview?project=${P(t)}&limit=1`); if (o.status === 404) throw Object.assign(new Error('the controller has no git endpoint'), {skip: true}); await git(t);
    if (o.status === 200) { await t.page.locator('[data-git-branch]').waitFor(); assert.equal(await t.page.locator('[data-git-head]').innerText(), o.body.status.head); }
    else { await t.page.locator('[data-git-nodir], [data-git-error]').first().waitFor(); const dir = t.data.projects.find(p => p.id === P(t))?.directory;
      if (!dir && await t.page.locator('[data-git-recheck]').count()) { assert.match(await t.page.locator('[data-git-error]').innerText(), /git was not asked/); await t.page.locator('[data-git-recheck]').click(); await t.page.waitForFunction(() => /The controller said/.test(document.querySelector('[data-git-error]')?.textContent ?? '')); }
      assert.ok((await t.page.locator('[data-git-status]').innerText()).includes(o.body.error), await t.page.locator('[data-git-status]').innerText()); }
    await t.shot(`git-live-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'WRITE git on the real scratch checkout: create a branch, switch to it and back, a refused delete of an unmerged branch, delete a merged one; stash push, apply, pop and drop; card worktree provision, a dirty refusal, then remove', writes: true, needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const o = await repo(t); const def = o.status.branch; if (o.status.dirty_files) throw new Error('the scratch checkout is not clean: ' + o.status.dirty_files);
    const dir = t.data.projects.find(p => p.id === P(t)).directory; const fs = require('node:fs'), path = require('node:path'); const name = 'm718/' + Date.now().toString(36);
    await git(t); await tab(t, 'branches').click(); const b = t.page.locator('[data-git-branches]'); await b.locator('[data-branch]').first().waitFor();
    await b.locator('[data-branch-name]').fill(name); await b.locator('[data-create]').click(); await b.locator(`[data-branch="${name}"]`).waitFor(); await b.locator(`[data-branch="${name}"] [data-checkout]`).click(); await t.page.getByRole('dialog').locator('[data-checkout-confirm]').click();
    await t.page.waitForFunction(n => document.querySelector('[data-git-branch]')?.textContent === n, name); assert.equal((await call('GET', `/git/overview?project=${P(t)}&limit=1`)).body.status.branch, name);
    await b.locator(`[data-branch="${def}"] [data-checkout]`).click(); await t.page.getByRole('dialog').locator('[data-checkout-confirm]').click(); await t.page.waitForFunction(n => document.querySelector('[data-git-branch]')?.textContent === n, def);
    const un = b.locator('[data-branch="feature/unmerged"]'); if (await un.count()) { await un.getByRole('button', {name: 'Delete'}).click(); await un.getByRole('button', {name: 'Confirm delete'}).click(); await un.locator('[data-branch-error]').waitFor(); assert.match(await un.locator('[data-branch-error]').innerText(), /not fully merged/); await t.shot('git-real-delete-refused.png'); }
    const mine = b.locator(`[data-branch="${name}"]`); await mine.getByRole('button', {name: 'Delete'}).click(); await mine.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.waitForFunction(n => !document.querySelector(`[data-branch="${n}"]`), name);
    fs.appendFileSync(path.join(dir, 'README.md'), '\nlocal edit from the M7.18 test\n'); await t.page.locator('[data-git-refresh]').click(); await t.page.waitForFunction(() => /^1 file/.test(document.querySelector('[data-git-dirty]')?.textContent ?? ''));
    await tab(t, 'stashes').click(); const s = t.page.locator('[data-git-stashes]'); await s.locator('[data-stash-message]').fill('m718 edit'); await s.locator('[data-stash-push]').click(); await s.locator('[data-stash="0"]').waitFor(); assert.match(await s.locator('[data-stash="0"]').innerText(), /m718 edit/);
    await t.page.waitForFunction(() => /^0 files/.test(document.querySelector('[data-git-dirty]')?.textContent ?? '')); await s.locator('[data-stash="0"] [data-apply]').click(); await t.page.waitForFunction(() => /^1 file/.test(document.querySelector('[data-git-dirty]')?.textContent ?? '')); assert.equal(await s.locator('[data-stash]').count(), 1, 'apply removed the stash');
    await s.locator('[data-stash="0"] [data-pop]').click(); await t.page.getByRole('dialog').locator('[data-pop-confirm]').click(); await t.page.getByRole('dialog').locator('[data-pop-error]').waitFor(); assert.match(await t.page.getByRole('dialog').locator('[data-pop-error]').innerText(), /overwritten|local changes|already exists|conflict/i); await t.page.keyboard.press('Escape');
    await call('POST', '/git/stashes', {project_id: P(t), action: 'push', message: 'm718 again'}); await s.getByRole('button', {name: 'Refresh'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-stash]').length === 2); if ((await call('GET', `/git/stashes?project=${P(t)}`)).body.every(x => x.index === 0)) assert.ok(await s.locator('[data-stash-index-note]').isVisible(), 'the index mismatch is not explained'); assert.match(await s.locator('[data-stash="1"]').innerText(), /stash@\{1\}[\s\S]*m718 edit/);
    await s.locator('[data-stash="0"] [data-pop]').click(); await t.page.getByRole('dialog').locator('[data-pop-confirm]').click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-stash]').length === 1); await t.shot('git-real-stashes.png');
    const r1 = s.locator('[data-stash="0"]'); await r1.getByRole('button', {name: 'Drop'}).click(); await r1.getByRole('button', {name: 'Confirm drop'}).click(); await s.locator('[data-no-stashes]').waitFor();
    fs.writeFileSync(path.join(dir, 'README.md'), fs.readFileSync(path.join(dir, 'README.md'), 'utf8').replace('\nlocal edit from the M7.18 test\n', ''));
    const card = C(t); await t.go('board'); await t.openDrawer(card.title); await t.inspect('Workspace'); const w = t.page.locator('[data-card-worktree]'); await w.locator('[data-worktree-provision], [data-worktree]').first().waitFor();
    if (await w.locator('[data-worktree-provision]').count()) await w.locator('[data-worktree-provision]').click(); await w.locator('[data-worktree-path]').waitFor({timeout: 30000}); const wpath = await w.locator('[data-worktree-path]').innerText(); assert.ok(fs.existsSync(wpath), wpath); await t.shot('git-real-worktree.png');
    fs.writeFileSync(path.join(wpath, 'dirty.txt'), 'x'); await w.getByRole('button', {name: 'Remove worktree'}).click(); await w.getByRole('button', {name: 'Confirm remove'}).click(); await w.locator('[data-worktree-remove-error]').waitFor(); assert.match(await w.locator('[data-worktree-remove-error]').innerText(), /1 uncommitted file/); assert.ok(fs.existsSync(wpath));
    fs.unlinkSync(path.join(wpath, 'dirty.txt')); await w.getByRole('button', {name: 'Remove worktree'}).click(); await w.getByRole('button', {name: 'Confirm remove'}).click(); await w.locator('[data-no-worktree]').waitFor(); assert.ok(!fs.existsSync(wpath), 'the worktree directory is still there');
    // The branch stays, and the card can get a worktree again.
    await t.page.waitForTimeout(6000); assert.equal(await w.locator('[data-worktree]').count(), 0, 'the removed worktree came back');
    await w.locator('[data-worktree-provision]').click(); await w.locator('[data-worktree-path]').waitFor({timeout: 30000}); const again = await w.locator('[data-worktree-path]').innerText(); assert.notEqual(again, wpath); assert.ok(fs.existsSync(again));
    await w.getByRole('button', {name: 'Remove worktree'}).click(); await w.getByRole('button', {name: 'Confirm remove'}).click(); await w.locator('[data-no-worktree]').waitFor(); assert.ok(!fs.existsSync(again));
    assert.equal((await call('GET', `/git/overview?project=${P(t)}&limit=1`)).body.status.dirty_files, 0, 'the scratch checkout is left dirty');
  }}
]);
