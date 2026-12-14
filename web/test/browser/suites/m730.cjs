// M7.30: optional panel sign-in. The sign-in screen replaces the app while sign-in is on and nobody is signed in; any 401 brings it back and
// keeps the view; the header shows the signed-in user with Sign out; actions a role cannot use are disabled with a popup reason; a 403 that
// still reaches a component shows the controller text; Control Center, Access creates the first owner, switches sign-in and manages users.
// Read-only tests mock GET /api/auth/state (and the few POSTs they need) with page.route. The WRITE test drives a SCRATCH controller end to
// end (first owner, switch on, viewer, 403, sign out, last owner refused, switch off). Never run the WRITE test against a controller you keep:
// it creates the first owner, which closes POST /api/auth/setup for good.
const {suite, assert, BASE, blockWrites} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm730');
const {json} = require('./_shared.cjs');

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w + ' > ' + t.vp.width); };
const call = async (method, path, body, cookie) => { const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json', ...(cookie ? {Cookie: cookie} : {})}, body: body ? JSON.stringify(body) : undefined}); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };
const STATE = (o = {}) => ({required: true, env_forced: false, has_users: true, principal: null, route_hints: null, ...o});
const mockState = (t, get) => fake(t.page).route(['GET /api/auth/state'], r => json(r, typeof get === 'function' ? get() : get));
const gate = t => t.page.locator('[data-signin]');
const signinForm = t => gate(t).getByRole('form', {name: /Sign in|Create the first owner/});
// The Control Center section by keyboard-free click, after the view is open.
async function access(t) {
  if (!(await t.page.locator('.cc-nav').count())) await t.go('settings');
  await t.page.locator('.cc-nav').getByRole('button', {name: 'Access', exact: true}).click(); await t.page.locator('[data-access]').waitFor();
}
async function reopen(t) { await t.page.reload(); await t.page.locator('.cc-nav').waitFor(); await access(t); }
async function openApp(t, view) {
  await t.page.goto(`${BASE}?project=${encodeURIComponent(t.data.projectId || '')}${view ? '&view=' + view : ''}`);
  await t.page.locator('.topbar, [data-signin]').first().waitFor(); await t.page.evaluate(() => document.fonts.ready); await t.page.waitForTimeout(200);
}
// Type into the focused field, then Tab on. Keyboard only.
async function typeTab(t, text) { await t.page.keyboard.type(text); await t.page.keyboard.press('Tab'); }
const focused = t => t.page.evaluate(() => { const e = document.activeElement; return (e?.getAttribute('aria-label') || e?.labels?.[0]?.innerText || e?.innerText || e?.tagName || '').trim(); });
async function tabTo(t, re, max = 60) { for (let i = 0; i < max; i++) { if (re.test(await focused(t))) return; await t.page.keyboard.press('Tab'); } throw new Error('focus never reached ' + re + ' (now: ' + await focused(t) + ')'); }

module.exports = suite('m730', [
  {name: 'Panel polish: waiting for access exposes only the initial loading status', viewports: ['desktop', 'mobile'], fn: async t => {
    let release;
    const pending = new Promise(resolve => { release = resolve; });
    await fake(t.page).route(['GET /api/auth/state'], async r => {
      await pending;
      return json(r, STATE({principal: null}));
    });
    await t.page.goto(BASE);
    const status = t.page.locator('[data-auth-loading] [role=status]');
    try {
      await status.waitFor({timeout: 3000});
      assert.match(await status.innerText(), /Connecting to the controller/);
      assert.equal(await t.page.locator('.rail, main, [data-signin]').count(), 0);
      await noOverflow(t);
    } finally { release(); }
    await gate(t).waitFor();
    assert.equal(await status.count(), 0);
  }},
  {name: 'm730 gate: sign-in on and nobody signed in shows only the sign-in screen; it fits 360px; keyboard; a wrong password shows the controller refusal inline', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let signedIn = false; const logins = [];
    await mockState(t, () => STATE({principal: signedIn ? {id: 'p1', name: 'ana', role: 'admin'} : null}));
    await fake(t.page).route(['POST /api/auth/login'], r => { const b = JSON.parse(r.request().postData() || '{}'); logins.push(b.name); if (b.password !== 'right-pass') return json(r, {error: 'invalid credentials'}, 401); signedIn = true; return json(r, {token: 'tok', principal: {id: 'p1', name: 'ana', role: 'admin'}, created_at: '2026-12-01T10:00:00Z'}); });
    await openApp(t, 'queue'); await gate(t).waitFor();
    assert.equal(await t.page.locator('.topbar, .rail, .foot, #view-panel').count(), 0, 'the app shows behind the sign-in screen');
    assert.equal(await t.page.getByRole('heading', {level: 1}).innerText(), 'Sign in');
    assert.equal(await focused(t), 'User name', 'focus does not start in the name field');
    await noOverflow(t); await t.shot(`m730-signin-${t.vpName}.png`);
    const box = await gate(t).locator('.si-card').boundingBox(); assert.ok(box.x >= 0 && box.x + box.width <= t.vp.width, 'the card leaves the viewport');
    // Keyboard only: name, Tab, password, Enter.
    await typeTab(t, 'ana'); assert.equal(await focused(t), 'Password'); await t.page.keyboard.type('wrong-pass'); await t.page.keyboard.press('Enter');
    const err = gate(t).locator('[data-signin-error]'); await err.waitFor(); assert.equal(await err.getAttribute('role'), 'alert'); assert.match(await err.innerText(), /name or the password is wrong/);
    assert.equal(await gate(t).getByLabel('Password', {exact: true}).inputValue(), '', 'the wrong password stayed in the field'); assert.equal(await focused(t), 'Password');
    await t.shot(`m730-signin-error-${t.vpName}.png`); await noOverflow(t);
    await t.page.keyboard.type('right-pass'); await t.page.keyboard.press('Enter');
    await t.page.locator('.topbar').waitFor(); assert.equal(await gate(t).count(), 0);
    assert.equal(new URL(t.page.url()).searchParams.get('view'), 'queue', 'sign-in did not keep the view');
    assert.deepEqual(logins, ['ana', 'ana']);
  }},
  {name: 'm730 expired: a 401 from any call returns to sign-in with the view kept; signing in lands back on that view', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let phase = 'in';
    await mockState(t, () => STATE({principal: phase === 'in' ? {id: 'p1', name: 'ana', role: 'operator'} : null}));
    await fake(t.page).route(['POST /api/auth/login'], r => { phase = 'in'; return json(r, {token: 'x', principal: {id: 'p1', name: 'ana', role: 'operator'}, created_at: '2026-12-01T10:00:00Z'}); });
    await fake(t.page).route(['GET /api/sessions'], r => (phase === 'out' ? json(r, {error: 'sign in required'}, 401) : r.continue()));
    await openApp(t, 'sessions'); await t.page.locator('[data-user-btn]').waitFor();
    assert.match(await t.page.locator('[data-user-btn]').getAttribute('aria-label'), /Signed in as ana, operator/);
    phase = 'out'; await gate(t).waitFor({timeout: 12000});
    assert.match(await gate(t).locator('[data-expired]').innerText(), /Your session ended\. Sign in again to go back to Sessions/);
    await gate(t).getByLabel('User name').fill('ana'); await gate(t).getByLabel('Password', {exact: true}).fill('pw'); await gate(t).getByRole('button', {name: 'Sign in', exact: true}).click();
    await t.page.locator('.topbar').waitFor(); assert.equal(new URL(t.page.url()).searchParams.get('view'), 'sessions');
    assert.equal(await t.page.locator('.rn-item[aria-current=page]').getAttribute('data-view'), 'sessions');
  }},
  {name: 'm730 roles: a viewer sees admin and operator actions disabled with a reason; the header menu works by keyboard; a 403 that still reaches a component shows the controller text', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let out = false;
    await mockState(t, () => STATE({principal: out ? null : {id: 'v', name: 'vera', role: 'viewer'}}));
    await fake(t.page).route(['POST /api/auth/logout'], r => { out = true; return json(r, {signed_out: true}); });
    await fake(t.page).route(['GET /api/projects', 'POST /api/projects'], r => (r.request().method() === 'POST' ? json(r, {error: 'the operator role is required', required: 'operator', role: 'viewer'}, 403) : r.continue()));
    await openApp(t, 'settings'); await t.page.locator('.cc-nav').getByRole('button', {name: 'Providers', exact: true}).click();
    const add = t.page.getByRole('button', {name: 'Add provider', exact: true}); await add.waitFor(); assert.ok(await add.isDisabled(), 'Add provider is enabled for a viewer');
    const why = t.page.locator('[data-role-need=admin]').first(); assert.match(await why.textContent(), /Needs the admin role[\s\S]*vera[\s\S]*viewer/);
    await why.getByRole('button').click(); const tip = why.locator('[role=tooltip]'); await tip.waitFor(); assert.match(await tip.innerText(), /Needs the admin role/);
    const tb = await tip.boundingBox(); assert.ok(tb.x >= 0 && tb.x + tb.width <= t.vp.width + 0.5, 'the reason popup leaves the viewport');
    const drain = t.page.locator('[data-queue-drain]'); if (await drain.count()) { assert.ok(await drain.isDisabled(), 'Drain queues is enabled for a viewer'); assert.equal(await t.page.locator('[data-role-need=operator]').count() >= 1, true); }
    await t.shot(`m730-viewer-providers-${t.vpName}.png`); await t.page.keyboard.press('Escape');
    assert.match(await t.page.locator('[data-role-banner]').innerText(), /Signed in as vera \(viewer\)/);
    await t.go('chat'); const send = t.page.locator('.composer button.primary', {hasText: 'Send'}); await send.waitFor();
    await t.page.locator('.composer textarea').fill('Viewer cannot send');
    assert.ok(await send.isDisabled());
    const sendReason = t.page.locator('.composer [data-role-need=operator]').filter({has: t.page.getByRole('button', {name: 'About why Send is disabled', exact: true})});
    assert.equal(await sendReason.count(), 1);
    assert.match(await sendReason.textContent(), /Needs the operator role[\s\S]*vera[\s\S]*viewer/);
    await noOverflow(t);
    // A request the page did not disable: the controller answers 403 and the normal error note shows its text.
    await t.openCreateForm(); await t.createForm().getByRole('textbox', {name: 'Project name'}).fill('m730-denied'); await t.createForm().getByRole('button', {name: 'Create project'}).click();
    const fail = t.page.locator('.note.bad[role=alert]', {hasText: 'Request failed.'}); await fail.waitFor(); assert.match(await fail.innerText(), /Request failed\. the operator role is required/);
    if (t.vpName === 'mobile') await t.page.keyboard.press('Escape');
    // Header menu, keyboard only: focus the chip, Enter opens it with focus inside, Escape closes it and focus returns.
    const chip = t.page.locator('[data-user-btn]'); assert.equal(await chip.locator('[data-role-chip]').innerText(), 'viewer');
    const cb = await chip.boundingBox(); assert.ok(cb.x + cb.width <= t.vp.width, 'the user chip leaves the header');
    await chip.focus(); await t.page.keyboard.press('Enter'); const menu = t.page.locator('[data-user-menu]'); await menu.waitFor({state: 'visible'});
    await t.page.waitForFunction(() => document.activeElement?.closest('[data-user-menu]'), null, {timeout: 2000}); assert.match(await focused(t), /Access settings/); await t.page.keyboard.press('Escape'); await menu.waitFor({state: 'hidden'}); assert.match(await focused(t), /Signed in as vera/);
    await t.page.keyboard.press('Enter'); await menu.waitFor({state: 'visible'}); await t.page.waitForFunction(() => document.activeElement?.closest('[data-user-menu]'), null, {timeout: 2000}); await t.page.keyboard.press('ArrowDown'); assert.equal(await focused(t), 'Sign out');
    await t.shot(`m730-user-menu-${t.vpName}.png`);
    await t.page.keyboard.press('Enter'); await gate(t).waitFor(); assert.equal(await gate(t).locator('[data-expired]').count(), 0, 'a sign-out is not an expired session');
  }},
  {name: 'm730 access: no user yet shows the first-owner form; an owner sees the switch with its reason, the user list and the add form; env_forced disables turning it off; a non-owner sees only the account; 360px', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let st = STATE({required: false, has_users: false});
    await mockState(t, () => st);
    await fake(t.page).route(['GET /api/auth/users'], r => json(r, [{id: 'o', name: 'ana', role: 'owner'}, {id: 'v', name: 'a-very-long-viewer-name-that-must-wrap-at-360px', role: 'viewer'}]));
    await openApp(t, 'settings'); await access(t);
    assert.equal(await gate(t).count(), 0, 'sign-in off must not show the gate');
    assert.equal(await t.page.locator('[data-user-btn]').count(), 0, 'nobody is signed in, so the header shows no user');
    assert.equal(await t.page.locator('[data-signin-state]').getAttribute('data-signin-state'), 'off');
    const setup = t.page.getByRole('form', {name: 'Create the first owner'}); await setup.waitFor(); assert.match(await t.page.locator('[data-setup-intro]').innerText(), /No user exists yet/);
    await setup.getByLabel('Owner name').fill('ana'); await setup.getByLabel('Password', {exact: true}).fill('a'); await setup.getByLabel('Repeat the password').fill('b');
    assert.match(await setup.locator('[data-problem]').innerText(), /differ/); assert.ok(await setup.getByRole('button', {name: 'Create owner and sign in'}).isDisabled());
    await noOverflow(t); await t.shot(`m730-access-setup-${t.vpName}.png`);
    st = STATE({required: false, has_users: true, principal: {id: 'o', name: 'ana', role: 'owner'}}); await reopen(t);
    await t.page.locator('[data-user]').first().waitFor();
    assert.deepEqual(await t.page.locator('[data-user]').evaluateAll(es => es.map(e => [e.dataset.user, e.querySelector('[data-user-role]').textContent])), [['ana', 'owner'], ['a-very-long-viewer-name-that-must-wrap-at-360px', 'viewer']]);
    const sw = t.page.locator('[data-signin-switch]'); assert.match(await sw.innerText(), /Sign-in is off/);
    assert.match(await sw.locator('[role=tooltip]').textContent(), /everyone needs to sign in[\s\S]*Authorization: Bearer <token>/);
    assert.ok(await t.page.getByRole('form', {name: 'Set a password'}).isVisible()); assert.match(await t.page.locator('[data-account]').innerText(), /ana[\s\S]*owner/);
    const html = await t.page.content(); assert.ok(!/password_hash|"hash"/.test(html), 'password data in the page');
    await noOverflow(t); await t.shot(`m730-access-owner-${t.vpName}.png`);
    st = STATE({required: true, env_forced: true, principal: {id: 'o', name: 'ana', role: 'owner'}}); await reopen(t);
    const off = t.page.getByRole('button', {name: 'Turn sign-in off'}); await off.waitFor(); assert.ok(await off.isDisabled(), 'turning off is possible while env_forced');
    assert.match(await t.page.locator('[data-signin-switch] [role=tooltip]').textContent(), /ENTROPY_REQUIRE_AUTH/); assert.equal(await t.page.locator('[data-env-forced]').count(), 1);
    st = STATE({required: true, principal: {id: 'p', name: 'opal', role: 'operator'}}); await reopen(t);
    await t.page.locator('[data-account]').waitFor(); assert.match(await t.page.locator('[data-account]').innerText(), /opal[\s\S]*operator/);
    assert.equal(await t.page.locator('[data-signin-switch], [data-user], form[aria-label="Set a password"]').count(), 0, 'a non-owner sees owner controls');
    assert.ok(await t.page.locator('[data-access-signout]').isVisible()); await noOverflow(t); await t.shot(`m730-access-operator-${t.vpName}.png`);
  }},
  {name: 'm730 live read-only: the controller state decides the gate; with sign-in off there is no sign-in screen and no user chip', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await call('GET', '/auth/state'); assert.equal(st.status, 200, 'GET /api/auth/state: ' + JSON.stringify(st.body));
    await openApp(t);
    if (st.body.required) { await gate(t).waitFor(); assert.equal(await t.page.locator('.topbar').count(), 0); }
    else { await t.page.locator('.topbar').waitFor(); assert.equal(await gate(t).count(), 0, 'sign-in is off but the gate shows'); assert.equal(await t.page.locator('[data-user-btn]').count(), st.body.principal ? 1 : 0); }
    await noOverflow(t); await t.shot(`m730-live-${t.vpName}.png`);
  }},
  {name: 'm730 WRITE end to end on a scratch controller: first owner, switch on, reload gate, wrong password, viewer with disabled admin actions and a 403, sign out, last owner refused, switch off', writes: true, viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st0 = (await call('GET', '/auth/state')).body;
    if (st0.has_users) throw new (require('../lib.cjs').Skip)('needs a fresh scratch controller with no user');
    const OWNER = 'm730-owner', OPASS = 'm730-owner-pass', VIEWER = 'm730-viewer', VPASS = 'm730-viewer-pass';
    const page = t.page;
    // 1. Sign-in off, no user: no gate. Create the first owner from Access, keyboard only.
    await openApp(t, 'settings'); assert.equal(await gate(t).count(), 0); await access(t);
    await page.getByRole('form', {name: 'Create the first owner'}).getByLabel('Owner name').focus();
    await typeTab(t, OWNER); await typeTab(t, OPASS); await t.page.keyboard.type(OPASS); await t.page.keyboard.press('Enter');
    await page.locator('[data-user-btn]').waitFor(); assert.match(await page.locator('[data-account]').innerText(), new RegExp(OWNER + '[\\s\\S]*owner'));
    let st = (await call('GET', '/auth/state')).body; assert.equal(st.has_users, true); assert.equal(st.required, false);
    await t.shot('m730-w-owner-created.png');
    // 2. Switch on: two steps, keyboard.
    const on = page.getByRole('button', {name: 'Turn sign-in on'}); await on.focus(); await t.page.keyboard.press('Enter');
    assert.equal(await page.locator('[data-signin-switch] .btn.armed').innerText(), 'Confirm: everyone must sign in'); await t.page.keyboard.press('Enter');
    await page.locator('[data-signin-state=on]').waitFor(); st = (await call('GET', '/auth/state')).body; assert.equal(st.required, true);
    assert.equal((await call('GET', '/board?project=x')).status, 401, 'a request without a session was not refused');
    await t.shot('m730-w-switch-on.png');
    // 3. Add a viewer with the existing form.
    const form = page.getByRole('form', {name: 'Set a password'}); await form.getByLabel(/^User name/).fill(VIEWER); await form.getByRole('button', {name: 'viewer'}).click();
    await form.getByLabel(/^Password/).fill(VPASS); await form.getByLabel('Repeat the password').fill(VPASS); await form.getByRole('button', {name: 'Set password'}).click();
    await page.locator('[data-auth-done]').waitFor(); await page.locator(`[data-user="${VIEWER}"]`).waitFor();
    assert.ok(!(await page.content()).includes(VPASS), 'the viewer password stayed in the page');
    // 4. A fresh context (no cookie) and a reload show the sign-in screen.
    const ctx2 = await t.browser.newContext({viewport: t.vp}); await blockWrites(ctx2, t.writes); const p2 = await ctx2.newPage();
    try {
      await p2.goto(BASE + '?view=settings'); await p2.locator('[data-signin]').waitFor(); await p2.reload(); await p2.locator('[data-signin]').waitFor();
      assert.equal(await p2.locator('.topbar').count(), 0);
      // 5. Wrong password, then the viewer signs in.
      await p2.getByLabel('User name').fill(VIEWER); await p2.getByLabel('Password', {exact: true}).fill('not-it'); await p2.getByRole('button', {name: 'Sign in', exact: true}).click();
      await p2.locator('[data-signin-error]').waitFor(); assert.match(await p2.locator('[data-signin-error]').innerText(), /name or the password is wrong/);
      if (SHOT()) await p2.screenshot({path: SHOT('m730-w-wrong-password.png')});
      await p2.getByLabel('Password', {exact: true}).fill(VPASS); await p2.keyboard.press('Enter'); await p2.locator('.topbar').waitFor();
      assert.equal(await p2.locator('[data-role-chip]').innerText(), 'viewer');
      // 6. Admin actions disabled with a reason.
      await p2.locator('.cc-nav').getByRole('button', {name: 'Providers', exact: true}).click();
      const add = p2.getByRole('button', {name: 'Add provider', exact: true}); await add.waitFor(); assert.ok(await add.isDisabled());
      assert.match(await p2.locator('[data-role-need=admin]').first().textContent(), /Needs the admin role/);
      if (SHOT()) await p2.screenshot({path: SHOT('m730-w-viewer-providers.png')});
      // 7. A 403 from the real controller, shown inline: Create project on the Projects page.
      await p2.locator('#rail-all-projects').click(); const pf = p2.locator('[data-pj-create]'); await pf.waitFor(); if (await pf.locator('details').getAttribute('open') === null) await pf.locator('summary').click();
      await pf.getByRole('textbox', {name: 'Project name'}).fill('m730-denied'); await pf.getByRole('button', {name: 'Create project'}).click();
      const fail = p2.locator('.note.bad[role=alert]', {hasText: 'Request failed.'}); await fail.waitFor(); assert.match(await fail.innerText(), /Request failed\. the operator role is required/);
      if (SHOT()) await p2.screenshot({path: SHOT('m730-w-viewer-403.png')});
      // 8. Sign out from the header menu.
      await p2.locator('[data-user-btn]').click(); await p2.locator('[data-sign-out]').click(); await p2.locator('[data-signin]').waitFor();
      assert.equal((await p2.context().cookies()).find(c => c.name === 'entropy_session')?.value || '', '', 'the session cookie stayed');
    } finally { await ctx2.close(); }
    // 9. The owner's page: the last owner has no removal (the controller refuses it with 409, m57_panel_auth); the viewer can be removed.
    await access(t); const ownerRow = page.locator(`[data-user="${OWNER}"]`); assert.ok(await ownerRow.getByRole('button', {name: 'Remove'}).isDisabled(), 'the last owner offers Remove');
    const re = ownerRow.locator('[data-last-owner]'); assert.match(await re.innerText(), /last owner cannot be removed/); t.lastOwnerError = await re.innerText();
    await t.shot('m730-w-last-owner.png');
    const vRow = page.locator(`[data-user="${VIEWER}"]`); await vRow.getByRole('button', {name: 'Remove'}).click(); await vRow.getByRole('button', {name: `Confirm remove ${VIEWER}`}).click(); await vRow.waitFor({state: 'detached'});
    // 10. Access at 360px, then the switch off.
    await page.setViewportSize({width: 360, height: 800}); await page.waitForTimeout(250); const w = await page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= 360, 'Access overflows at 360px: ' + w);
    await t.shot('m730-w-access-360.png'); await page.setViewportSize(t.vp);
    const off = page.getByRole('button', {name: 'Turn sign-in off'}); await off.click(); await page.getByRole('button', {name: 'Confirm: anyone can use the panel'}).click();
    await page.locator('[data-signin-state=off]').waitFor(); st = (await call('GET', '/auth/state')).body; assert.equal(st.required, false);
    assert.equal((await call('GET', '/projects')).status, 200);
    await t.shot('m730-w-switch-off.png');
    console.log('    last owner refusal: ' + t.lastOwnerError.replace(/\s+/g, ' '));
  }}
]);

function SHOT(file) { const dir = process.env.SHOT_DIR; if (!dir) return ''; return file ? require('path').join(dir, file) : dir; }
