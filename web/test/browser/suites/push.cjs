const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');

module.exports = suite('push', [
  {name: '4.06 inbox: the controller link and worker message open Notifications without following payload URLs', viewports: ['desktop','mobile'], noWaitRows:true, fn: async t => {
    const {page} = t;
    await page.goto(t.BASE + '?view=settings&cc=notifications');
    await page.locator('#nt-h').waitFor();
    assert.equal(new URL(page.url()).searchParams.has('cc'), false);
    await page.locator('.cc-nav').getByRole('button', {name:'Health', exact:true}).click();
    const notify = origin => page.evaluate(origin => navigator.serviceWorker.dispatchEvent(new MessageEvent('message', {
      origin, data: {kind:'open-inbox', url:'https://other.invalid/'}
    })), origin);
    await notify('https://other.invalid');
    assert.equal(await page.locator('#nt-h').count(), 0);
    await notify(new URL(t.BASE).origin);
    await page.locator('#nt-h').waitFor();
    assert.equal(new URL(page.url()).origin, new URL(t.BASE).origin);
  }},
  {name:'Linux desktop CSP has no Web Push channel',viewports:['desktop'],noWaitRows:true,fn:async t => {
    await t.page.addInitScript(() => { window.entropyDesktop = {desktop:true, platform:'linux'}; });
    await t.open({view:'settings'});
    await t.page.locator('.cc-nav').getByRole('button',{name:/^Notifications/}).click();
    await t.page.getByText('Checking push settings…').waitFor({state:'hidden'});
    assert.match(await t.page.locator('section[aria-labelledby="push-title"]').innerText(), /desktop app does not support Web Push/);
  }},
  {name: 'Push is opt-in; unsupported clients can still use the inbox', viewports: ['desktop', 'mobile'], noWaitRows: true, fn: async t => {
    await t.page.addInitScript(() => { delete window.PushManager; });
    await t.open({view: 'settings'});
    const tab = t.page.locator('.cc-nav').getByRole('button', {name: /^Notifications/});
    await tab.focus();
    await tab.press('Enter');
    const box = t.page.getByLabel('Unread only');
    await box.focus();
    await box.press('Space');
    assert.ok(await box.isChecked());
    await t.page.locator('#nt-h').scrollIntoViewIfNeeded();
    await t.page.waitForTimeout(300);
    await t.shot(`push-${t.vp.width}.png`);
    assert.match(await t.page.locator('.panel:has(#nt-h)').innerText(), /does not support Web Push/);
    assert.equal(await t.page.getByRole('button', {name: 'Enable push'}).count(), 0);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  }},
  {name: 'Push: a reloaded pending cleanup offers a details-free retry', viewports: ['desktop'], noWaitRows: true, fn: async t => {
    const {page} = t;
    const base = t.BASE + 'api'; // apiBase(import.meta.url) of the production bundle
    let deletes = 0;
    await page.addInitScript(([key, base]) => new Promise((resolve, reject) => {
      const open = indexedDB.open('entropy-push', 1);
      open.onupgradeneeded = () => open.result.createObjectStore('installs');
      open.onsuccess = () => {
        const db = open.result;
        const tx = db.transaction('installs', 'readwrite');
        tx.objectStore('installs').put([{controller_id: 'controller', registration_id: 'reloaded-reg', relay_origin: 'https://relay.invalid',
          base, sender: '123', active: true, expires_at: 2100000000}], key);
        tx.oncomplete = () => { db.close(); resolve(); };
        tx.onerror = () => reject(tx.error);
      };
      open.onerror = () => reject(open.error);
    }), [`${base}#pending`, base]);
    await controller(page, 'push').route(['DELETE /api/push/registrations/{id}'], r => {
      deletes++;
      return r.fulfill({status: 200, contentType: 'application/json', body: JSON.stringify({revoked: true})});
    }, {url: '**/api/push/registrations/reloaded-reg'});
    await t.open({view: 'settings'});
    await page.locator('.cc-nav').getByRole('button', {name: /^Notifications/}).click();
    await page.getByText('Checking push settings…').waitFor({state: 'hidden'});
    const section = page.locator('section[aria-labelledby="push-title"]');
    const retry = section.getByRole('button', {name: 'Retry pending cleanup'});
    await retry.waitFor({timeout: 5000});
    assert.ok(!(await section.innerText()).includes('reloaded-reg'), 'the pending cleanup must not disclose installation details');
    await t.shot(`push-retry-${t.vp.width}.png`);
    await retry.press('Enter');
    for (let i = 0; i < 50 && deletes < 1; i++) await page.waitForTimeout(100);
    assert.equal(deletes, 1, 'the retry must remove exactly the one pending registration');
    await retry.waitFor({state: 'hidden', timeout: 5000});
    assert.ok(!(await section.innerText()).includes('reloaded-reg'), 'a finished cleanup must not disclose installation details');
    assert.equal(await page.evaluate(key => new Promise(res => {
      const open = indexedDB.open('entropy-push', 1);
      open.onsuccess = () => {
        const db = open.result;
        const rq = db.transaction('installs').objectStore('installs').get(key);
        rq.onsuccess = () => { res(rq.result ?? null); db.close(); };
      };
    }), `${base}#pending`), null, 'the confirmed cleanup must leave no pending record');
  }},
  // Run on a loopback build with the public placeholders in web/README.md.
  ...process.env.PUSH_FIXTURE === '1' ? [{
    name:'Push: local Firebase fixture, worker challenge, scoped wake, mutes and logout',
    viewports:['desktop','mobile'], noWaitRows:true, fn:async t => {
      const {page,ctx} = t;
      assert.equal(new URL(t.BASE).hostname, '127.0.0.1');
      await ctx.route('https://**/*', route => route.abort());
      await page.addInitScript(() => {
        const native = window.fetch;
        const meta = {controller_id:'controller', registration_id:'reg', relay_origin:'https://relay.invalid',
          active:false, muted_projects:[], expires_at:2100000000};
        window.calls = [];
        Object.defineProperty(Notification,'permission',{get:() => 'granted'});
        Notification.requestPermission = async () => 'granted';
        PushManager.prototype.getSubscription = async () => ({
          endpoint:'https://push.invalid/token', getKey:() => new Uint8Array(32).buffer, unsubscribe:async () => true
        });
        window.fetch = async (url, init) => {
          const u = new URL(url,location.href);
          const path = u.pathname;
          if (path === '/api/auth/state') return Response.json({required:false, principal:{id:'fixture',name:'Operator',role:'owner'}});
          if (path === '/api/auth/logout') { calls.push('logout'); return Response.json({}); }
          if (u.hostname === 'firebaseinstallations.googleapis.com') return Response.json({refreshToken:'fixture',authToken:{token:'fixture',expiresIn:'7200s'}});
          if (u.hostname === 'fcmregistrations.googleapis.com') return Response.json({token:'instance'});
          if (u.origin === 'https://relay.invalid') {
            if (init.credentials !== 'omit' || init.redirect !== 'error') throw Error('Unsafe relay request');
            calls.push(path);
            if (path === '/v1/enroll') {
              window.challengeNonce = JSON.parse(init.body).client_nonce;
              return Response.json({pending_id:'binding'});
            }
            if (path === '/v1/enroll/complete') return Response.json({binding_id:'binding',send_capability:'send',revoke_capability:'remove',expires_at:meta.expires_at});
            if (path === '/v1/revoke') return Response.json({revoked:true});
          }
          if (path.startsWith('/api/push/registrations')) {
            calls.push(init.method+' '+path);
            if (path.endsWith('/binding')) meta.active = true;
            if (path.endsWith('/mutes') && window.lost === 'before') throw new TypeError('network error');
            if (path.endsWith('/mutes')) meta.muted_projects = JSON.parse(init.body).muted_projects;
            if (path.endsWith('/mutes') && window.lost) throw new TypeError('network error');
            return Response.json(meta);
          }
          return native(url,init);
        };
      });
      await t.open({view:'settings'});
      await page.locator('.cc-nav').getByRole('button',{name:/^Notifications/}).click();
      const enable = page.getByRole('button',{name:'Enable push'});
      await page.locator('section[aria-labelledby="push-title"] button:enabled').waitFor({timeout:3000});
      await enable.press('Enter');
      await page.waitForFunction(() => window.challengeNonce, null, {timeout:5000}).catch(async () => {
        throw Error(`No challenge; ${ctx.serviceWorkers().length} workers; calls: ${await page.evaluate(() => window.calls)}`);
      });
      const [worker] = ctx.serviceWorkers();
      await worker.evaluate(nonce => {
        self.fetch = async url => {
          if (url.endsWith('/reg')) return Response.json({controller_id:'controller',registration_id:'reg',
            relay_origin:'https://relay.invalid',active:true,muted_projects:[],expires_at:2100000000});
          if (url.endsWith('/reg/notifications')) return Response.json([{id:'one',read:false}]);
          throw Error('Unexpected route');
        };
        self.registration.showNotification = async title => { self.displayed = title; };
        self.inject = data => {
          const message = JSON.stringify({from:'123',data});
          const event = new PushEvent('push',{data:message});
          event.waitUntil = promise => { self.done = promise; };
          self.dispatchEvent(event);
          return self.done;
        };
        return inject({kind:'challenge',pending_id:'binding',challenge:'proof',nonce});
      },await page.evaluate(() => window.challengeNonce));
      const combo = t.combo('Muted projects');
      await combo.waitFor({timeout:5000});
      assert.equal(await worker.evaluate(async () => {
        await inject({kind:'wake',binding_id:'other'});
        if (self.displayed) return 'wrong installation';
        await inject({kind:'wake',binding_id:'binding'});
        return self.displayed;
      }), 'Entropy');
      await combo.focus();
      await combo.press('ArrowDown');
      await combo.press('Enter');
      await combo.press('Escape');
      await page.getByRole('button',{name:'Save muted projects'}).press('Enter');
      await page.waitForFunction(() => calls.includes('PUT /api/push/registrations/reg/mutes'));
      await t.shot(`push-active-${t.vp.width}.png`);
      // A save without an answer: the stored list is read, the choice stays, and nothing is sent again.
      const save = page.getByRole('button',{name:'Save muted projects'}), failed = page.locator('[data-push-error]');
      await page.locator('section[aria-labelledby="push-title"]').getByRole('button',{name:/^Remove /}).first().click();
      await page.evaluate(() => { window.lost = 'before'; });
      await save.press('Enter');
      await failed.waitFor();
      assert.match(await failed.innerText(), /^Result not known\. The controller did not answer\. It does not have your choice now\./);
      assert.doesNotMatch(await failed.innerText(), /could not save|failed/i);
      assert.ok(await save.isEnabled());
      await failed.evaluate(e => e.scrollIntoView({block:'center'}));
      await t.shot(`push-mutes-unknown-${t.vpName}.png`);
      await page.evaluate(() => { window.lost = 'after'; });
      await save.press('Enter');
      await failed.waitFor({state:'detached'});
      await page.waitForFunction(() => calls.filter(c => c === 'PUT /api/push/registrations/reg/mutes').length === 3);
      assert.ok(await save.isDisabled());
      await page.locator('[data-user-btn]').click();
      await page.locator('[data-sign-out]').press('Enter');
      await page.waitForFunction(() => calls.includes('logout'));
      assert.deepEqual(await page.evaluate(() => calls.slice(-3)), ['DELETE /api/push/registrations/reg','/v1/revoke','logout']);
    }
  }] : []
]);
