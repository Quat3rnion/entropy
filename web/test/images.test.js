import {test} from 'node:test';
import assert from 'node:assert/strict';
import {attachmentId, attachmentSrc, imageTarget, loadableSrc, outputAttachmentId, embedAlt, toolImage, callImages, parseAttachmentsEntry, foldAttachments,
  unavailableReason, gallery, galleryStep, fitBox, isInlineImage, kindLabel} from '../src/lib/images.js';
import {chatHistory, transcriptItems, browserView} from '../src/lib/toolfmt.js';

const SHOT = 'shot-12345678-1234-1234-1234-123456789abc';

test('attachment IDs: letters, digits, - and _ only; anything that could change a path is refused', () => {
  for (const ok of ['att-1f2e3d4c-0000-4000-8000-000000000001', 'a', 'A_b-9', 'x'.repeat(128)]) assert.equal(attachmentId(ok), ok, ok);
  for (const bad of ['', '-a', '_a', '../x', 'a/b', 'a\\b', 'a.b', 'a%2F', 'a b', 'a\n', 'x'.repeat(129), 'a?b', 'a#b', 'é', null, 7, {}]) assert.equal(attachmentId(bad), '', JSON.stringify(bad));
  assert.equal(attachmentSrc('att-1'), '/api/attachments/att-1/content'); assert.equal(attachmentSrc('../x'), '');
});

test('imageTarget: attachment:, attachment and screenshot paths load; every other address is external', () => {
  assert.deepEqual(imageTarget('attachment:att-1'), {kind: 'attachment', id: 'att-1', src: '/api/attachments/att-1/content'});
  assert.deepEqual(imageTarget(' ATTACHMENT:att-1 '), {kind: 'attachment', id: 'att-1', src: '/api/attachments/att-1/content'});
  assert.deepEqual(imageTarget('/api/attachments/att-2/content'), {kind: 'attachment', id: 'att-2', src: '/api/attachments/att-2/content'});
  assert.deepEqual(imageTarget('/api/screenshots/' + SHOT), {kind: 'screenshot', id: SHOT, src: '/api/screenshots/' + SHOT});
  for (const ext of ['https://tracker.example/p.png', 'http://x/y.gif', 'data:image/png;base64,AA', '//evil.example/a.png', 'a.png', 'attachment:../x', 'attachment:a/b',
    '/api/attachments/a.b/content', '/api/attachments/a/content/', '/api/attachments/a/content?x', '/api/screenshots/shot-1', '/api/screenshots/' + SHOT + '/x', 'javascript:alert(1)'])
    assert.equal(imageTarget(ext).kind, 'external', ext);
  assert.equal(imageTarget('https://x/y').url, 'https://x/y');
  assert.ok(loadableSrc('/api/attachments/att-1/content')); assert.ok(loadableSrc('/api/screenshots/' + SHOT));
  assert.ok(!loadableSrc('attachment:att-1'), 'only the resolved address is an img src'); assert.ok(!loadableSrc('https://x/y.png')); assert.ok(!loadableSrc(''));
});

test('imageTarget: outside a production bundle only the root /api form is a controller address (5.16)', () => {
  // The node/dev context has no panel base: a prefixed absolute URL is external here, and the root form is unchanged.
  assert.equal(imageTarget('http://panel.invalid/entropy/api/attachments/att-3/content').kind, 'external');
  assert.equal(imageTarget('http://panel.invalid/entropy/api/screenshots/' + SHOT).kind, 'external');
  assert.ok(!loadableSrc('http://panel.invalid/entropy/api/attachments/att-3/content'));
});

test('tool outputs: attachment_id lines, JSON and the embed alt', () => {
  const gen = 'image generated via gemini (image/png, ~2048 bytes).\nattachment_id: att-9\nembed: ![A red fox](attachment:att-9)\n';
  assert.equal(outputAttachmentId(gen), 'att-9'); assert.equal(embedAlt(gen, 'att-9'), 'A red fox'); assert.equal(embedAlt(gen, 'att-8'), '');
  assert.equal(outputAttachmentId('{"attachment_id":"att-3","title":"x"}'), 'att-3');
  assert.equal(outputAttachmentId('attachment_id: ../../etc/passwd'), '', 'an unsafe ID is ignored'); assert.equal(outputAttachmentId('no id here'), '');
  assert.deepEqual(toolImage('provider_image_generate', gen, {prompt: 'fox'}), {id: 'att-9', src: '/api/attachments/att-9/content', kind: 'generated', alt: 'A red fox', shot: ''});
  assert.equal(toolImage('provider_image_edit', 'attachment_id: att-4', {prompt: 'make it blue'}).alt, 'make it blue', 'the prompt is the alt without an embed line');
  assert.equal(toolImage('provider_image_generate', 'error: no provider can generate images\nattachment_id: att-1'), null, 'an error output has no image');
  assert.equal(toolImage('provider_image_generate', 'image generated; the data was returned to the caller'), null);
  assert.deepEqual(toolImage('browser', JSON.stringify({id: SHOT, attachment_id: 'att-5', title: 'Example'})), {id: 'att-5', src: '/api/attachments/att-5/content', kind: 'screenshot', alt: 'Example', shot: SHOT});
  assert.deepEqual(toolImage('browser', JSON.stringify({id: SHOT})), {id: '', src: '/api/screenshots/' + SHOT, kind: 'screenshot', alt: 'Screenshot of the page', shot: SHOT});
  assert.equal(toolImage('browser', JSON.stringify({title: 'x', text: 'y'})), null); assert.equal(toolImage('read', gen), null);
  const v = browserView(JSON.stringify({id: SHOT, attachment_id: 'att-5', title: 'T'})); assert.equal(v.shot.src, '/api/attachments/att-5/content'); assert.equal(v.shot.id, SHOT);
  assert.equal(browserView(JSON.stringify({id: SHOT, attachment_id: '../x'})).shot.src, '/api/screenshots/' + SHOT, 'an unsafe attachment_id falls back to the screenshot');
  const imgs = callImages([{name: 'read', output: 'x'}, {name: 'provider_image_generate', output: gen}, {name: 'provider_image_generate', output: gen}, {name: 'browser', output: JSON.stringify({id: SHOT})}]);
  assert.deepEqual(imgs.map(i => i.src), ['/api/attachments/att-9/content', '/api/screenshots/' + SHOT], 'in order, without repeats');
});

test('transcripts: an "attachments" entry folds into the user message before it', () => {
  assert.deepEqual(parseAttachmentsEntry('{"ids":["att-1","att-2","att-1","../x"]}'), ['att-1', 'att-2']); assert.equal(parseAttachmentsEntry('nope'), null); assert.equal(parseAttachmentsEntry('{"x":1}'), null);
  const entries = [{role: 'user', text: 'look', at: 't1'}, {role: 'attachments', text: '{"ids":["att-1","att-2"]}', at: 't1'}, {role: 'assistant', text: 'ok', at: 't2'},
    {role: 'attachments', text: '{"ids":["att-3"]}'}, {role: 'user', text: 'plain'}, {role: 'attachments', text: 'garbled'}];
  const f = foldAttachments(entries);
  assert.deepEqual(f.map(e => e.role), ['user', 'assistant', 'attachments', 'user', 'attachments'], 'an entry with no user before it, or that cannot be read, stays');
  assert.deepEqual(f[0].attachments, ['att-1', 'att-2']);
  const h = chatHistory(entries); assert.deepEqual(h[0].attachments, ['att-1', 'att-2']); assert.equal(h[0].role, 'user'); assert.equal(h[1].role, 'assistant');
  assert.equal(h.find(x => x.text === 'plain').attachments, undefined);
  const echo = chatHistory([{role: 'user', text: 'same'}, {role: 'attachments', text: '{"ids":["att-1"]}'}, {role: 'assistant', text: 'same'}]); assert.equal(echo[1].echo, true, 'the attachments entry does not hide an echo');
  const t = transcriptItems(entries); assert.deepEqual(t[0].attachments, ['att-1', 'att-2']); assert.deepEqual(t.map(x => x.i), [0, 1, 2, 3, 4]);
});

test('reasons, gallery steps, fit boxes, inline types and kind labels', () => {
  assert.match(unavailableReason(404), /404/); assert.match(unavailableReason(401), /Sign in/); assert.match(unavailableReason(403), /role/); assert.match(unavailableReason(502), /502/);
  assert.match(unavailableReason(200), /decode/); assert.equal(unavailableReason(0), ''); assert.equal(unavailableReason(undefined), '');
  const g = gallery([{src: 'a'}, {src: 'b'}, {src: 'a'}, {src: ''}, {src: 'c'}], 'c'); assert.deepEqual(g.items.map(x => x.src), ['a', 'b', 'c']); assert.equal(g.index, 2); assert.equal(gallery([{src: 'a'}], 'z').index, 0);
  assert.equal(galleryStep('ArrowRight', 2, 3), 0); assert.equal(galleryStep('ArrowLeft', 0, 3), 2); assert.equal(galleryStep('Home', 2, 3), 0); assert.equal(galleryStep('End', 0, 3), 2); assert.equal(galleryStep('a', 0, 3), null); assert.equal(galleryStep('ArrowRight', 0, 0), null);
  assert.deepEqual(fitBox(800, 400, 160), {w: 320, h: 160}); assert.deepEqual(fitBox(100, 50, 160), {w: 100, h: 50}); assert.deepEqual(fitBox(1000, 100, 160, 240), {w: 240, h: 24}); assert.equal(fitBox(0, 10, 160), null);
  assert.ok(isInlineImage('image/png') && isInlineImage('image/JPEG') && isInlineImage('image/webp') && isInlineImage('image/gif')); assert.ok(!isInlineImage('image/svg+xml')); assert.ok(!isInlineImage('application/pdf'));
  assert.equal(kindLabel('upload'), 'uploaded'); assert.equal(kindLabel('generated'), 'generated'); assert.equal(kindLabel('screenshot'), 'screenshot'); assert.equal(kindLabel('x'), '');
});
