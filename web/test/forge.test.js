import {test} from 'node:test';
import assert from 'node:assert/strict';
import {connectedName, linkProvider, sameRepository, credentialOrigin} from '../src/lib/forge.js';
import {ref, rawSafe, forgeQuery, projectSearch, settingsView, connectionState, settingsProblem, settingsPayload, sameSettings, projectOption, branchOption, page, labelsOf, labelFilterOptions, unsafeLabels, stateLabel, stateTone, pipelineTone, mergeLabel, linkIndex, linkKey, linksByCard, linkPayload, importPayload, syncView, syncKey, syncText, safeUrl} from '../src/lib/forge.js';

test('refs use # for issues and ! for merge requests', () => { assert.equal(ref('issue', 12), '#12'); assert.equal(ref('merge_request', 3), '!3'); });
test('only an exact nonempty repository key binds an account or page to its source', () => {
  const key = 'connected:gitea:https://forge.test/team/app';
  for (const fields of [{username: 'rae'}, {items: [], next: null}]) {
    assert.equal(sameRepository(fields, key), false);
    assert.equal(sameRepository(fields, undefined), false);
    assert.equal(sameRepository({...fields, repository_key: ''}, ''), false);
    assert.equal(sameRepository({...fields, repository_key: `${key}-other`}, key), false);
    assert.equal(sameRepository({...fields, repository_key: key}, key), true);
  }
});
test('connected links use the stored provider, not a guess from the link URL', () => {
  for (const [id, name] of [['forgejo', 'Forgejo'], ['gitea', 'Gitea'], ['codeberg', 'Codeberg']]) {
    assert.equal(linkProvider({forge: id, web_url: ''}), name);
  }
  assert.equal(linkProvider({web_url: 'https://github.com/example/app/issues/1'}), 'GitHub');
  assert.equal(linkProvider({gitlab_project: '42'}), 'GitLab');
  assert.equal(linkProvider({gitlab_project: 'upstream:github:enterprise.example/group/app'}), 'GitHub');
  assert.equal(linkProvider({gitlab_project: 'upstream:gitlab:github.com/group/app', web_url: 'https://github.com/group/app'}), 'GitLab');
  assert.equal(connectedName('constructor'), '');
});
test('queries go out raw and skip empty values', () => {
  assert.equal(forgeQuery({project: 'prj-1', gitlab_project: '42', state: 'opened', labels: '', page: 2}), '?project=prj-1&gitlab_project=42&state=opened&page=2');
  assert.equal(forgeQuery({}), ''); assert.ok(rawSafe('bug')); assert.ok(!rawSafe('needs review')); assert.ok(!rawSafe('a/b'));
});
test('project search sends one safe word and narrows the rest here', () => {
  assert.deepEqual(projectSearch('entropy web'), {server: 'entropy', rest: ['web'], dropped: []}); assert.deepEqual(projectSearch('café x').dropped, ['café']); assert.equal(projectSearch('').server, '');
});
test('only a fresh connection test verifies the account', () => {
  assert.equal(settingsView(null).saved, false); assert.equal(connectionState(null).label, 'not tested');
  assert.equal(connectionState({ok: true, username: 'ana', name: 'Ana'}).label, 'connected as ana'); assert.equal(connectionState({error: 'test failed'}).tone, 'bad');
});
test('a project token is bound to an exact HTTPS origin, not a URL or a credential', () => {
  assert.ok(credentialOrigin('https://gitlab.example:8443'));
  for (const value of [null, 'gitlab.example', 'http://gitlab.example', 'https://user@gitlab.example', 'https://gitlab.example/', 'https://gitlab.example?q', 'https://gitlab.example#x']) assert.equal(credentialOrigin(value), false);
});
test('settings: the token field takes a variable NAME only', () => {
  assert.equal(settingsProblem({tokenVar: 'GITLAB_TOKEN'}), ''); assert.match(settingsProblem({tokenVar: 'glpat-abcdefghij1234567890'}), /secret value/); assert.match(settingsProblem({tokenVar: 'A=B'}), /letters, digits/);
  assert.match(settingsProblem({tokenVar: 'T', gitlab: 'a b'}), /from the list/); assert.equal(settingsProblem({tokenVar: '', gitlab: '', branch: ''}), '');
  assert.deepEqual(settingsPayload({tokenVar: ' GITLAB_TOKEN ', gitlab: '42', branch: ''}), {gitlab_project: '42', token_var: 'GITLAB_TOKEN', default_branch: null});
  assert.ok(sameSettings({token_var: 'T', gitlab_project: '4'}, {tokenVar: 'T', gitlab: '4', branch: ''})); assert.ok(!sameSettings({token_var: 'T'}, {tokenVar: 'U', gitlab: '', branch: ''}));
});
test('project and branch options show the path and flags', () => {
  assert.deepEqual(projectOption({id: 42, path_with_namespace: 'grp/app', name_with_namespace: 'Grp / App', default_branch: 'main'}), {value: '42', label: 'grp/app', sub: 'Grp / App | default branch main'});
  assert.equal(branchOption({name: 'main', default: true, protected: true}).sub, 'default, protected');
});
test('lists: pages, labels and states', () => {
  assert.deepEqual(page({items: [1], next: 2}), {items: [1], next: 2}); assert.deepEqual(page(null), {items: [], next: null});
  const items = [{labels: ['bug', 'needs review']}, {labels: ['bug', 'high']}]; assert.deepEqual(labelsOf(items), ['bug', 'high', 'needs review']);
  assert.deepEqual(labelFilterOptions(items).map(o => o.value), ['bug', 'high']); assert.deepEqual(unsafeLabels(items), ['needs review']);
  assert.equal(stateLabel({state: 'closed', merged: true}), 'merged'); assert.equal(stateTone({state: 'opened'}), 'info'); assert.equal(pipelineTone('failed'), 'bad'); assert.equal(mergeLabel('cannot_be_merged'), 'cannot be merged');
});
test('links: index by remote item and by card; payloads are numbers', () => {
  const links = [{id: 'l1', card_id: 'c1', kind: 'issue', gitlab_project: '42', iid: 7}, {id: 'l2', card_id: 'c1', kind: 'merge_request', gitlab_project: '42', iid: 3}];
  assert.equal(linkIndex(links).get(linkKey('issue', '42', 7))[0].id, 'l1'); assert.equal(linksByCard(links).get('c1').length, 2);
  assert.deepEqual(linkPayload('issue', 42, '7'), {kind: 'issue', gitlab_project: '42', iid: 7}); assert.deepEqual(importPayload('p', 'issue', '42', 7), {project_id: 'p', kind: 'issue', gitlab_project: '42', iid: 7});
});
test('sync rows: comment posted and suggestions are counted; unreadable answers claim nothing', () => {
  const v = syncView([{id: 'l1', card_id: 'c1', kind: 'issue', iid: 7, title: 'T', state: 'opened', comment_posted: true}, {id: 'l2', card_id: 'c2', kind: 'issue', iid: 8, state: 'closed', suggest: 'remote item closed while the card is not done'}]);
  assert.equal(v.rows[0].key, syncKey({card_id: 'c1', kind: 'issue', gitlab_project: undefined, iid: 7})); assert.equal(v.posted, 1); assert.equal(v.suggested, 1); assert.match(syncText(v), /Synced 2 links: 1 completion comment posted, 1 suggestion/); assert.equal(syncView({}).known, false); assert.match(syncText(syncView([])), /no links/);
});
test('only http(s) URLs become links', () => { assert.equal(safeUrl('https://git.example/a/-/issues/1'), 'https://git.example/a/-/issues/1'); assert.equal(safeUrl('javascript:alert(1)'), ''); });

// CD-5: a failed test shows the controller's own reason, redacted and short, never the request path.
test('controller reason: the error field of the body, redacted and capped; nothing for a missing body', async () => {
  const {controllerReason} = await import('../src/lib/forge.js');
  assert.equal(controllerReason({detail: {error: 'no token: set GITLAB_TOKEN on the controller host'}, message: '/forge/whoami?project=p: no token (400)'}), 'no token: set GITLAB_TOKEN on the controller host');
  assert.equal(controllerReason({detail: {error: 'bad token glpat-abcdefghijklmnop'}}), 'bad token [redacted]');
  assert.equal(controllerReason({message: '/forge/whoami?project=p: x (400)'}), '');
  assert.equal(controllerReason(null), '');
  assert.equal(controllerReason({detail: {error: 'x'.repeat(500)}}).length, 301);
});
test('controller reason: a key=value secret is masked', async () => {
  const {controllerReason} = await import('../src/lib/forge.js');
  assert.equal(controllerReason({detail: {error: 'refused: token=abc123secret'}}), 'refused: token=[redacted]');
});
