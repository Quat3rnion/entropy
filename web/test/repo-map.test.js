import test from 'node:test';
import assert from 'node:assert/strict';
import {formatOutput, summaryChips} from '../src/lib/toolfmt.js';
import {repoMapOf} from '../src/lib/repo-map.js';

test('repo_map output shows readable map, metadata and cold-index notice', () => {
  const text = 'src/lib.rs:\n  4: pub fn run()';
  const output = JSON.stringify({status: 'available', text, revision: 'abc', built_at: '2026-12-01T00:00:00Z',
    tokens: 12, budget: 100, shown_files: 1, indexed_files: 2, shown_definitions: 1});
  const view = formatOutput('repo_map', {}, output);
  assert.equal(view.kind, 'repomap');
  assert.equal(view.map.text, text);
  assert.equal(view.map.revision, 'abc');
  assert.match(summaryChips('repo_map', {}, output, 'done').map(c => c.text).join(' '), /12 tokens/);
  assert.equal(formatOutput('repo_map', {}, '{"status":"building","reason":"Try again."}').map.reason, 'Try again.');
});

test('map validation keeps missing measurements unknown and rejects malformed responses', () => {
  assert.equal(repoMapOf({status: 'available', text: {}}), null);
  assert.equal(repoMapOf({status: 'building'}), null);
  const view = repoMapOf({status: 'available', text: '', revision: 'abc', indexed_files: 0, tokens: -1});
  assert.equal(view.indexed, 0);
  assert.equal(view.tokens, null);
  assert.equal(view.builtAt, null);
  assert.equal(view.semanticNote, null);
});

test('map distinguishes parser coverage from scan limits and missing metadata', () => {
  const render = (coverage, languages) => repoMapOf({
    status: 'available', text: 'src/lib.rs\n', revision: 'abc', partial: true,
    semantic_coverage: coverage, semantic_languages: languages,
  });
  assert.equal(render('reduced', ['rust', 'javascript', 'typescript', 'tsx']).semanticNote,
    'Symbol indexing is limited to Rust, JavaScript, TypeScript, and TSX.');
  assert.equal(render('path_only', []).semanticNote, 'This build has no symbol parsers. This map lists file paths only.');
  assert.equal(render('path_only', []).partial, true);
  assert.equal(render('full', ['rust', 'javascript', 'typescript', 'tsx', 'python', 'go']).semanticNote, null);
  assert.equal(render('future_mode', ['rust']).semanticNote, null);
  assert.equal(render('reduced', ['rust', 'unknown']).semanticNote, 'This build has limited symbol indexing.');
});
