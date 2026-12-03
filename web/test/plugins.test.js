import test from 'node:test';
import assert from 'node:assert/strict';
import {panelRequest, pluginTrust} from '../src/lib/plugin-panels.js';

test('process runtimes need distinct approval', () => {
  assert.deepEqual(pluginTrust({runtime: 'rust-process'}), {label: 'Higher trust: separate process', process: true});
  assert.deepEqual(pluginTrust({runtime: 'ts-wasm'}), {label: 'WebAssembly sandbox', process: false});
});

test('only this opaque frame can use its granted bridge methods', () => {
  const frame = {};
  const data = {channel: 'channel', id: 5, method: 'storage.get', params: {key: 'counter'}};
  const event = {source: frame, origin: 'null', data};
  const grants = ['ui:panels', 'storage'];
  assert.deepEqual(panelRequest(event, frame, 'channel', grants), data);
  assert.equal(panelRequest(event, {}, 'channel', grants), null);
  assert.equal(panelRequest(event, frame, 'other', grants), null);
  assert.equal(panelRequest({...event, origin: 'https://other.example'}, frame, 'channel', grants), null);
  assert.equal(panelRequest(event, frame, 'channel', ['ui:panels']), null);
  assert.equal(panelRequest({...event, data: {...data, method: 'tool.call'}}, frame, 'channel', grants), null);
});
