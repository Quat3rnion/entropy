import test from 'node:test';
import assert from 'node:assert/strict';
import * as experiments from '../src/lib/experiment.js';
import {registerHooks} from 'node:module';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {compile} from 'svelte/compiler';
import {render} from 'svelte/server';

test('the comparison link keeps the panel prefix and binds one project and card', () => {
  const link = experiments.comparisonLink('https://host/panel/?view=queue&cc=foo#main', 'a/b', 'x?');
  assert.equal(link, '/panel/?view=board&project=a%2Fb&card=x%3F&tab=overview&experiment=x%3F');
});

test('attempt selection stays pinned as new runs arrive and imports never count as live checks', () => {
  const view = {experiment:{imports:['proof']},attempts:[{id:'first',variant:'a',state:'unknown'}, {id:'next',variant:'b',state:'completed'}]};
  assert.equal(experiments.evidenceChoices(view).find(row => row.value === 'first').attempt.variant, 'a');
  const proof = experiments.evidenceChoices(view).find(row => row.value === 'proof');
  assert.equal(proof.attempt, undefined);
  assert.match(proof.label, /Replay only/);
  assert.equal(experiments.check(undefined), 'not_run');
  assert.equal(experiments.check(false), 'failed');
});

test('editing pins the original parent and patch, not the next poll or another author', () => {
  const variant = {author:'me',snapshots:[{revision:'old',patch:'original\n'}]};
  assert.equal(experiments.beginRevision('test', variant, 'other'), null);
  const draft = experiments.beginRevision('test', variant, 'me');
  variant.snapshots.push({revision:'new',patch:'changed'});
  assert.deepEqual(draft, {name:'test',parent:'old',patch:'original\n'});
});

test('analysis requires the selected project, card, evidence id and origin', () => {
  const data = {project:'p',card:'c',id:'i',replay_only:true,runs:[]};
  const read = value => experiments.scopedAnalysis(value,'p','c','i',true);
  assert.equal(read(data),data);
  for (const invalid of [{project:'other'},{card:'other'},{id:'other'},{replay_only:false},{runs:null}]) {
    assert.throws(() => read({...data,...invalid}));
  }
});

test('account selection never substitutes another author’s login or a changed credential', () => {
  const provider = {enabled:true,configured:true,auth_required:true,credentials:{personal:'current',project:'changed'},
    credentials_info:{personal:{account:'mine'},project:{account:'team'}}};
  assert.deepEqual(experiments.accounts(provider,'direct',false),[]);
  assert.deepEqual(experiments.accounts(provider,'direct',true).map(x=>x.value),['personal']);
  assert.deepEqual(experiments.accounts(provider,'codex',false).map(x=>x.value),['team']);
  assert.deepEqual(experiments.accounts(provider,'acp',true).map(x=>x.value),['mine','team']);
  assert.deepEqual(experiments.accounts({...provider,enabled:false},'acp',true),[]);
});

test('a decision requires the exact eligible preview, never a rank or a stale baseline', () => {
  const winner = {variant:'v',revision:'a',baseline:'b',attempts:['r1','r2']};
  const preview = {winner,patch:'patch',eligible:true,pin:'pinned'};
  assert.deepEqual(experiments.finishRequest(winner,preview),{preview:'pinned'});
  for (const change of [{pin:null},{eligible:false},{winner:{...winner,baseline:'other'}},{winner:{...winner,attempts:['r2','r3']}}]) {
    assert.equal(experiments.finishRequest(winner,{...preview,...change}),null);
  }
});

test('the workspace exposes replay evidence but no launch or editing controls to viewers', async () => {
  const hooks = registerHooks({
    load(url, context, next) {
      if (!url.endsWith('.svelte')) return next(url,context);
      const filename = fileURLToPath(url);
      const {js} = compile(readFileSync(filename,'utf8'),{filename,generate:'server'});
      return {format:'module',shortCircuit:true,source:js.code};
    }
  });
  try {
    const Workspace = (await import('../src/components/ExperimentComparison.svelte')).default;
    const view = {card:'c',experiment:{variants:{},imports:['imp-demo']},agents:[],attempts:[]};
    const props = {project:'p',actor:'viewer',view,status:{role:'viewer'}};
    const html = render(Workspace,{props}).body;
    assert.match(html,/Replay only/);
    assert.match(html,/Speedup: not_run/);
    assert.doesNotMatch(html,/New variant|Edit patch|Start agent|Approve agent|Finish search/);
    props.status = {role:'contributor',can_edit:true};
    assert.match(render(Workspace,{props}).body,/New variant/);
    view.experiment.contract = {tools:[],baseline:'base',deadline:2000000000};
    props.defaultBranch = 'main';
    assert.doesNotMatch(render(Workspace,{props}).body,/Approve fast-forward refresh/);
    props.status = {role:'owner',can_edit:true,can_approve:true};
    assert.match(render(Workspace,{props}).body,/Approve fast-forward refresh/);
    view.experiment.refresh_branch = 'main';
    const approved = render(Workspace,{props}).body;
    assert.match(approved,/Refresh baseline/);
    assert.doesNotMatch(approved,/Approve fast-forward refresh/);
  } finally { hooks.deregister(); }
});
