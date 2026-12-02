// M7.39: firework sounds. A patched AudioContext records each context, the nodes it makes, their pans and disconnects, so a test can see
// the graph without listening. The board change comes from the m738 helper (a page.route override of GET /api/board; nothing is written).
const {suite, assert} = require('../lib.cjs');
const {board, canvas} = require('./m738.cjs').helpers;
const {cc} = require('./orchestrator.cjs').helpers;

const PATCH = () => {
  const au = window.__au = {ctx: 0, nodes: {}, pans: [], disconnects: 0, master: null, states: []};
  const Orig = window.AudioContext;
  if (!Orig) return;
  window.AudioContext = class extends Orig { constructor(o) { super(o); au.ctx++; au.last = this; } };
  let afterComp = false;
  for (const m of ['createOscillator', 'createGain', 'createBiquadFilter', 'createBufferSource', 'createStereoPanner', 'createDynamicsCompressor']) {
    const f = BaseAudioContext.prototype[m];
    BaseAudioContext.prototype[m] = function (...a) {
      const n = f.apply(this, a);
      au.nodes[m] = (au.nodes[m] || 0) + 1;
      if (m === 'createStereoPanner') au.pans.push(n);
      if (m === 'createGain' && afterComp) { au.master = n; afterComp = false; }
      if (m === 'createDynamicsCompressor') afterComp = true;
      return n;
    };
  }
  const d = AudioNode.prototype.disconnect;
  AudioNode.prototype.disconnect = function (...a) { au.disconnects++; return d.apply(this, a); };
};
const au = t => t.page.evaluate(() => ({ctx: window.__au.ctx, state: window.__au.last?.state ?? null, nodes: {...window.__au.nodes},
  pans: window.__au.pans.map(p => p.pan.value), disconnects: window.__au.disconnects, master: window.__au.master?.gain.value ?? null}));
const soundBox = t => t.page.getByRole('checkbox', {name: 'Firework sounds'});

module.exports = suite('m739', [
  {name: 'm739 settings: no AudioContext before enabling and a gesture; enabling makes it; the slider sets the master gain', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, celebrate: true, fn: async t => {
    await t.page.addInitScript(PATCH);
    await cc(t, 'Display');
    await t.page.locator('#cc-panel').click({position: {x: 5, y: 5}});
    await t.page.keyboard.press('Shift');
    assert.equal((await au(t)).ctx, 0, 'no AudioContext while the setting is off, even after a gesture');
    const box = soundBox(t);
    assert.equal(await box.isChecked(), false, 'off by default');
    assert.equal(await t.page.locator('[data-firework-volume]').count(), 0, 'no slider while off');
    await box.click();
    await t.page.keyboard.press('Shift');
    let a = await au(t);
    assert.equal(a.ctx, 1, 'enabling and a gesture make one AudioContext');
    assert.equal(a.nodes.createDynamicsCompressor, 1, 'a limiter');
    assert.equal(a.master, 0.25, 'master gain 0.25 by default');
    for (let i = 0; i < 20 && (await au(t)).state !== 'running'; i++) await t.page.waitForTimeout(100);
    assert.equal((await au(t)).state, 'running');
    const slider = t.page.locator('[data-firework-volume] input[type=range]');
    await slider.focus();
    for (let i = 0; i < 3; i++) await t.page.keyboard.press('ArrowRight');
    assert.match(await t.page.locator('[data-firework-volume]').innerText(), /Volume\s*40%/);
    a = await au(t);
    assert.ok(Math.abs(a.master - 0.4) < 1e-6, `the slider sets the master gain: ${a.master}`);
    const saved = await t.page.evaluate(() => JSON.parse(localStorage.getItem('entropy.operator.v2')));
    assert.equal(saved.fireworkSounds, true); assert.ok(Math.abs(saved.fireworkVolume - 0.4) < 1e-6);
    await t.shot(`m739-setting-${t.vpName}.png`);
    // The choice exists only while the fireworks are on.
    await t.page.getByRole('checkbox', {name: 'Celebrate completed cards'}).click();
    assert.equal(await soundBox(t).count(), 0, 'hidden while Celebrate is off');
    await t.page.getByRole('checkbox', {name: 'Celebrate completed cards'}).click();
    assert.equal(await soundBox(t).isChecked(), true, 'kept');
    await t.open();
    assert.equal((await au(t)).ctx, 0, 'a reload makes no AudioContext before a gesture');
    await cc(t, 'Display');
    assert.equal(await soundBox(t).isChecked(), true, 'kept across a reload');
    assert.equal((await au(t)).ctx, 1, 'the clicks that open Display are gestures: the context is made again');
  }},
  {name: 'm739 a show schedules a panned voice graph through the master gain, and cleans it up', needs: ['project', 'cards'], celebrate: true, fireworkSounds: true, fn: async t => {
    await t.page.addInitScript(PATCH);
    const b = await board(t);
    await t.open();
    assert.equal((await au(t)).ctx, 0, 'no AudioContext before a gesture');
    await t.page.keyboard.press('Shift');
    for (let i = 0; i < 20 && (await au(t)).state !== 'running'; i++) await t.page.waitForTimeout(100);
    const before = await au(t);
    assert.equal(before.ctx, 1); assert.equal(before.state, 'running');
    await b.flip();
    await canvas(t).waitFor({timeout: 9000});
    const bursts = Number(await canvas(t).getAttribute('data-bursts'));
    await t.page.waitForTimeout(300);
    const a = await au(t);
    assert.equal(a.ctx, 1, 'the same context is reused');
    assert.ok(a.pans.length >= bursts && a.pans.length <= 3 * bursts, `${a.pans.length} voices for ${bursts} bursts`);
    assert.ok(a.pans.every(p => p >= -0.65 && p <= 0.65), `pans follow the burst x: ${a.pans.join(', ')}`);
    assert.ok(new Set(a.pans.map(p => p.toFixed(3))).size > 1, 'bursts are panned apart');
    assert.ok((a.nodes.createOscillator ?? 0) >= bursts, 'a thump per burst');
    assert.ok((a.nodes.createBufferSource ?? 0) >= bursts, 'a noise crack per burst');
    assert.equal(a.nodes.createDynamicsCompressor, 1);
    await canvas(t).waitFor({state: 'detached', timeout: 6000});
    await t.page.waitForTimeout(1500);
    const after = await au(t);
    const voiceNodes = (after.nodes.createOscillator ?? 0) + (after.nodes.createBufferSource ?? 0) + (after.nodes.createBiquadFilter ?? 0) + (after.nodes.createStereoPanner ?? 0) + (after.nodes.createGain ?? 0) - 1;
    assert.ok(after.disconnects >= voiceNodes, `every voice node is disconnected after the show: ${after.disconnects} of ${voiceNodes}`);
  }},
  {name: 'm739 sounds off: a show makes no AudioContext', needs: ['project', 'cards'], celebrate: true, fn: async t => {
    await t.page.addInitScript(PATCH);
    const b = await board(t);
    await t.open();
    await t.page.keyboard.press('Shift');
    await t.page.mouse.click(2, 2);
    await b.flip();
    await canvas(t).waitFor({timeout: 9000});
    await t.page.waitForTimeout(500);
    assert.equal((await au(t)).ctx, 0);
  }}
]);
