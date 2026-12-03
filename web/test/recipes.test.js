import {test} from 'node:test';
import assert from 'node:assert/strict';
import {initialParameters, parameterInput, parameterOptions} from '../src/lib/recipes.js';

const schema = {
  item: {type: 'string'}, count: {type: 'number', default: 0}, verify: {type: 'bool', default: false},
  stage: {type: 'enum', choices: ['test', 'prod']}, target: {type: 'host'}, key: {type: 'secret'}
};
const refs = {hosts: ['example.internal'], secrets: ['ops-key']};

test('recipe defaults preserve zero and false without inventing a selection', () => {
  assert.deepEqual(initialParameters(schema), {count: 0, verify: false});
  assert.deepEqual(parameterOptions(schema.target, refs), [{value: 'example.internal', label: 'example.internal'}]);
  assert.deepEqual(parameterOptions(schema.key, {}), []);
});

test('recipe form sends typed values and refuses text not in the loaded list', () => {
  const fields = {...initialParameters(schema), item: '', stage: 'test', target: 'example.internal', key: 'ops-key'};
  assert.deepEqual(parameterInput(schema, fields, refs), {parameters: fields, problem: ''});
  assert.match(parameterInput(schema, {...fields, key: 'typed'}, refs).problem, /key/);
  assert.match(parameterInput(schema, {...fields, count: ''}, refs).problem, /count/);
});
