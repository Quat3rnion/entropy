// t_d49d563f: the "Connect a phone" section in Control Center. The section reads nothing from the controller:
// it renders the address the browser already has, so these tests need no mocks and pass against any target.
// The decoded-QR test uses zbarimg when it is installed and skips when it is not.
const {suite, assert, BASE} = require('../lib.cjs');
const {spawnSync} = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name, exact: true}).click(); await t.page.waitForTimeout(250); };
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };

// BASE includes the hosting prefix, if any.
const ORIGIN = BASE.replace(/\/+$/, '');
const HOST = new URL(ORIGIN).hostname;
const PAYLOAD = `entropy-controller:${ORIGIN}`;
const LOOPBACK = ['127.0.0.1', 'localhost', '::1', '[::1]'].includes(HOST);
const INSECURE = ORIGIN.startsWith('http:');

module.exports = suite('pairing', [
  {name: 'pairing: a nested mount keeps its prefix but not the page query or fragment', noWaitRows: true, fn: async t => {
    const mount = new URL('nested/panel/', BASE);
    // Emulate a proxy stripping the mount before forwarding to the same server.
    await t.page.route(`${mount.href}**`, route => route.fallback({
      url: BASE + route.request().url().slice(mount.href.length)
    }));
    await t.page.goto(`${mount.href}?view=settings#not-an-address`);
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Connect a phone', exact: true}).click();
    assert.equal(await t.page.locator('[data-pairing-url]').innerText(), `${ORIGIN}/nested/panel`);
  }},
  {name: 'pairing: the section shows the scan code, the address text and the Copy button, and the notes match the origin the browser uses', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await cc(t, 'Connect a phone');
    const s = t.page.locator('section[data-pairing]');
    await s.waitFor();
    await t.page.getByRole('heading', {name: 'Connect a phone', exact: true}).waitFor();
    const qr = s.locator('[data-pairing-qr] svg');
    await qr.waitFor();
    assert.ok(await qr.isVisible(), 'the code is not visible');
    assert.equal(await qr.getAttribute('aria-label'), 'QR code of the controller address');
    // The address is shown as text and it is the origin: nothing else can ride along (no token, no cookie).
    const url = s.locator('[data-pairing-url]');
    await url.waitFor();
    await t.shot(`pairing-${t.vpName}.png`);
    assert.equal((await url.innerText()).trim(), ORIGIN);
    await s.getByRole('button', {name: 'Copy address'}).waitFor();
    const loopback = s.locator('[data-pairing-loopback]');
    const insecure = s.locator('[data-pairing-insecure]');
    if (LOOPBACK) { await loopback.waitFor(); assert.match(await loopback.innerText(), /phone cannot reach[\s\S]*LAN address/); }
    else assert.equal(await loopback.count(), 0, 'a loopback note shows for a non-loopback origin');
    if (INSECURE) { await insecure.waitFor(); assert.match(await insecure.innerText(), /not encrypted/); }
    else assert.equal(await insecure.count(), 0, 'an unencrypted note shows for an encrypted origin');
    await noOverflow(t);
  }},
  {name: 'pairing: Copy puts the address on the clipboard and says so', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.ctx.grantPermissions(['clipboard-read', 'clipboard-write']);
    await cc(t, 'Connect a phone');
    await t.page.locator('section[data-pairing]').getByRole('button', {name: 'Copy address'}).click();
    const note = t.page.locator('[data-pairing-copy-note]');
    await note.waitFor();
    assert.match(await note.innerText(), /Copied the address/);
    const clip = await t.page.evaluate(() => navigator.clipboard.readText());
    assert.equal(clip, ORIGIN);
  }},
  {name: 'pairing: the Copy button works by keyboard alone (Tab to it, Enter)', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.ctx.grantPermissions(['clipboard-read', 'clipboard-write']);
    await cc(t, 'Connect a phone');
    const button = t.page.locator('section[data-pairing]').getByRole('button', {name: 'Copy address'});
    await button.focus();
    await button.press('Enter');
    const note = t.page.locator('[data-pairing-copy-note]');
    await note.waitFor();
    assert.match(await note.innerText(), /Copied the address/);
    const clip = await t.page.evaluate(() => navigator.clipboard.readText());
    assert.equal(clip, ORIGIN);
  }},
  {name: 'pairing: the rendered code decodes to the controller payload', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const probe = spawnSync('zbarimg', ['--version'], {encoding: 'utf8'});
    if (probe.error) throw new t.Skip('zbarimg is not installed');
    await cc(t, 'Connect a phone');
    const qr = t.page.locator('section[data-pairing] [data-pairing-qr] svg');
    await qr.scrollIntoViewIfNeeded();
    const dir = process.env.SHOT_DIR ? (fs.mkdirSync(process.env.SHOT_DIR, {recursive: true}), process.env.SHOT_DIR)
      : fs.mkdtempSync(path.join(process.env.TMPDIR || os.tmpdir(), 'pairqr-'));
    const file = path.join(dir, 'pairing-qr.png');
    await qr.screenshot({path: file});
    const out = spawnSync('zbarimg', ['--raw', '-q', file], {encoding: 'utf8'});
    assert.equal(out.status, 0, `zbarimg could not decode the code: ${out.stderr || out.stdout}`);
    assert.equal(out.stdout.trim(), PAYLOAD);
  }}
]);