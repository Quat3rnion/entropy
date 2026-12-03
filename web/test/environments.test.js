import test from 'node:test';
import assert from 'node:assert/strict';
import {environmentOptions, environmentPayload, environmentProblem} from '../src/lib/environments.js';

test('environment choices contain only loaded options plus the default', () => {
  assert.deepEqual(environmentOptions([{id:'env-1', name:'Rust', image:'alpine'}], 'Project default'), [
    {value:'default', label:'Project default'}, {value:'env-1', label:'Rust', sub:'alpine'}
  ]);
  assert.deepEqual(environmentOptions([], 'Project default'), [{value:'default', label:'Project default'}]);
});

test('environment form keeps values and references in separate maps', () => {
  const form = {
    name:' Rust ', source:'dockerfile', base:' ci/Dockerfile ', setup:'true', caches:['cargo'],
    variables:[{name:'DEPLOY_ENV', value:' local '}],
    secrets:[{name:'TOKEN', ref:'build-token'}]
  };
  assert.equal(environmentProblem(form), '');
  assert.deepEqual(environmentPayload(form), {
    name:'Rust', image:null, dockerfile:'ci/Dockerfile', setup:'true', caches:['cargo'],
    variables:{DEPLOY_ENV:' local '}, secrets:{TOKEN:'build-token'}
  });
  assert.match(environmentProblem({...form, base:'../Dockerfile'}), /repository-relative/);
  assert.match(environmentProblem({...form, secrets:[{name:'DEPLOY_ENV', ref:'build-token'}]}), /distinct/);
  assert.match(environmentProblem({...form, secrets:[{name:'TOKEN', ref:''}]}), /stored secret/);
});
