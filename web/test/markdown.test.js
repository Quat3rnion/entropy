import {test} from 'node:test';
import assert from 'node:assert/strict';
import {markdownToHtml, linkKind, renderMarkdown, MAX_RENDER_CHARS} from '../src/lib/markdown.js';
import {filterProjects} from '../src/lib/format.js';

test('raw HTML from the model is escaped and shown as text, never emitted as a tag', () => {
  for (const evil of ['<script>alert(1)</script>', '<img src=x onerror=alert(1)>', '<iframe src="javascript:alert(1)"></iframe>', 'a <b onclick="x()">b</b> c', '<svg/onload=alert(1)>']) {
    const html = markdownToHtml(evil);
    assert.doesNotMatch(html, /<(script|img|iframe|svg|b)[\s>/]/i, evil + ' -> ' + html);
    assert.match(html, /&lt;/);
  }
});

test('link kinds: http, https, same-origin path and anchor are allowed; everything else is blocked', () => {
  assert.equal(linkKind('https://example.com/a?b=1'), 'external');
  assert.equal(linkKind('http://example.com'), 'external');
  assert.equal(linkKind('/api/traces/x/export/markdown'), 'internal');
  assert.equal(linkKind('#section'), 'internal');
  for (const bad of ['javascript:alert(1)', 'JaVaScRiPt:alert(1)', ' java\nscript:alert(1)', 'data:text/html,<b>', 'vbscript:x', 'file:///etc/passwd', '//evil.example/x', '/\\evil.example', 'mailto:a@b.c', 'ftp://x', 'relative.md', '', 'http://'])
    assert.equal(linkKind(bad), null, JSON.stringify(bad));
});

test('blocked links keep their text but have no href; allowed links carry the address', () => {
  const bad = markdownToHtml('[click](javascript:alert(1))'); assert.doesNotMatch(bad, /href/); assert.match(bad, /md-badlink/); assert.match(bad, /click/);
  const ok = markdownToHtml('[docs](https://example.com/x "t")'); assert.match(ok, /<a href="https:\/\/example\.com\/x" title="t">docs<\/a>/);
  assert.match(markdownToHtml('[a](/board)'), /<a href="\/board">/);
});

test('external images are never loaded: a muted line names them (M7.32)', () => {
  const h = markdownToHtml('![logo](https://tracker.example/p.png)'); assert.doesNotMatch(h, /<img/); assert.match(h, /External image not loaded: logo <a href="https:\/\/tracker\.example\/p\.png">/);
  const d = markdownToHtml('![x](data:image/png;base64,AAAA)'); assert.doesNotMatch(d, /<img|<a /); assert.match(d, /External image not loaded: x <code>data:image\/png;base64,AAAA<\/code>/);
  const j = markdownToHtml('![x](javascript:alert(1))'); assert.doesNotMatch(j, /<img|<a /);
});
test('controller images become <img>: attachment:ID, /api/attachments/ID/content and /api/screenshots/shot-uuid (M7.32)', () => {
  assert.match(markdownToHtml('![a chart](attachment:att-1f2e)'), /<img class="md-img" src="\/api\/attachments\/att-1f2e\/content" alt="a chart" loading="lazy" decoding="async">/);
  assert.match(markdownToHtml('![b](/api/attachments/att_2/content)'), /<img class="md-img" src="\/api\/attachments\/att_2\/content"/);
  assert.match(markdownToHtml('![s](/api/screenshots/shot-12345678-1234-1234-1234-123456789abc)'), /src="\/api\/screenshots\/shot-12345678-1234-1234-1234-123456789abc"/);
  for (const bad of ['attachment:../etc/passwd', 'attachment:a%2F..', 'attachment:a.b', '/api/attachments/../x/content', '/api/attachments/a/content?x=1', '/api/screenshots/shot-x', '/api/chat/attachments'])
    assert.doesNotMatch(markdownToHtml(`![x](${bad})`), /<img/, bad);
});

test('code blocks carry a language label and escaped content; a hostile language name is dropped', () => {
  const h = markdownToHtml('```rust\nfn main() { let a = "<b>"; }\n```'); assert.match(h, /<figcaption>rust<\/figcaption>/); assert.match(h, /&lt;b&gt;/); assert.doesNotMatch(h, /<b>/);
  const evil = markdownToHtml('```"><script>x</script>\ncode\n```'); assert.doesNotMatch(evil, /<script/); assert.doesNotMatch(evil, /figcaption/);
  assert.match(markdownToHtml('use `x < y` here'), /<code>x &lt; y<\/code>/);
});

test('headings, lists, tables, emphasis, quotes and task lists render; headings are demoted below the page headings', () => {
  const md = '# T\n\n- a\n- b\n\n1. one\n\n| h1 | h2 |\n|----|----|\n| x | y |\n\n> quote\n\n**bold** *em* ~~del~~\n\n- [x] done\n- [ ] open\n';
  const h = markdownToHtml(md);
  assert.match(h, /<h3 class="md-h md-h1">T<\/h3>/); assert.match(h, /<ul>/); assert.match(h, /<ol>/); assert.match(h, /<table>/); assert.match(h, /<blockquote>/);
  assert.match(h, /<strong>bold<\/strong>/); assert.match(h, /<em>em<\/em>/); assert.match(h, /<del>del<\/del>/);
  assert.match(h, /<span class="sr">done: <\/span>/); assert.match(h, /<span class="sr">open: <\/span>/); assert.doesNotMatch(h, /<input/);
  assert.match(markdownToHtml('###### x\n'), /<h6 /);
});

test('an unchecked task never reads as done', () => {
  const h = markdownToHtml('- [ ] Run the checks\n'); assert.doesNotMatch(h, /done:/); assert.match(h, /open: /);
});

test('without a DOM sanitiser the result is ok:false so the caller shows the original text; huge input is refused', () => {
  const r = renderMarkdown('# hi', {purify: null}); assert.equal(r.ok, false); assert.match(r.error, /sanitiser/);
  const big = renderMarkdown('x'.repeat(MAX_RENDER_CHARS + 1), {purify: null}); assert.equal(big.ok, false); assert.match(big.error, /limit/);
  const broken = renderMarkdown('# hi', {purify: {sanitize: () => { throw new Error('boom'); }}}); assert.deepEqual([broken.ok, broken.error], [false, 'boom']);
});

test('filterProjects matches name, id, short id, directory and remote; every word must match', () => {
  const rows = [{id: 'prj-aaaa1111-2', name: 'Scheduler', directory: '/srv/code/sched', git_url: 'git@git.example:org/sched.git'}, {id: 'prj-bbbb2222-3', name: 'Docs', directory: null, git_url: null}];
  assert.equal(filterProjects(rows, '').length, 2); assert.deepEqual(filterProjects(rows, 'sched').map(r => r.name), ['Scheduler']);
  assert.deepEqual(filterProjects(rows, 'bbbb').map(r => r.name), ['Docs']); assert.deepEqual(filterProjects(rows, 'org sched').map(r => r.name), ['Scheduler']);
  assert.deepEqual(filterProjects(rows, 'docs srv'), []); assert.deepEqual(filterProjects(null, 'x'), []);
});

import {cleanHref, decodeEntities} from '../src/lib/markdown.js';
test('a valid destination keeps its spaces and path characters; entities decode once', () => {
  assert.equal(cleanHref('https://ci.example/Run notes.txt'), 'https://ci.example/Run notes.txt');
  assert.match(markdownToHtml('[report](<https://ci.example/Run notes.txt>)'), /<a href="https:\/\/ci\.example\/Run notes\.txt">report<\/a>/);
  assert.equal(cleanHref('https://a.example/?a=1&amp;b=2&#38;c=3&#x26;d=4'), 'https://a.example/?a=1&b=2&c=3&d=4');
  assert.match(markdownToHtml('[q](https://a.example/?a=1&amp;b=2)'), /href="https:\/\/a\.example\/\?a=1&amp;b=2"/, 'one level of escaping in the attribute, not &amp;amp;');
  assert.equal(decodeEntities('&amp;lt;'), '&lt;'); assert.equal(decodeEntities('&bogus; &#0; &#xD800;'), '&bogus; &#0; &#xD800;');
  assert.equal(cleanHref('/files/My Report.md?x=1'), '/files/My Report.md?x=1');
});
test('whitespace is not removed to make a dangerous address pass', () => {
  for (const bad of ['java script:alert(1)', 'java&#10;script:alert(1)', 'java&#9;script:alert(1)', 'https://exa mple.com/', 'ht tp://a.example', '&#106;avascript:alert(1)', 'https://a.example/x\\y', '/\\evil.example', '\u0085javascript:x'])
    assert.equal(cleanHref(bad), null, JSON.stringify(bad));
});
