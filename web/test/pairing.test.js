// Pairing payload (t_d49d563f): what the "Connect a phone" code carries. The module is pure (no DOM, no network),
// so these tests run in `npm test`. The QR known vector below was captured with qrcode-generator 2.0.4 and checked
// with an independent decoder (zbarimg) before it was frozen; re-verify the same way if the library changes.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import qrcode from 'qrcode-generator';
import {PAIRING_PREFIX, QR_QUIET, buildPairing, isLoopbackHost, normalizeBasePath, qrSvg} from '../src/lib/pairing.js';

test('pairing payload: the code is the prefix plus the origin the browser is using, and nothing else', () => {
  const p = buildPairing({origin: 'https://ctrl.example.org', basePath: '/'});
  assert.equal(p.url, 'https://ctrl.example.org');
  assert.equal(p.payload, 'entropy-controller:https://ctrl.example.org');
  assert.equal(PAIRING_PREFIX, 'entropy-controller:');
  // The result carries only the address and the two facts the section must tell. No token, cookie or credential
  // can enter: the builder takes no secret, and these are the only keys it returns.
  assert.deepEqual(Object.keys(p).sort(), ['insecure', 'loopback', 'payload', 'url']);
  assert.equal(p.loopback, false);
  assert.equal(p.insecure, false);
});
test('pairing payload: a panel base path joins the origin once, with or without slashes', () => {
  assert.equal(buildPairing({origin: 'https://ctrl.example.org', basePath: '/'}).url, 'https://ctrl.example.org');
  assert.equal(buildPairing({origin: 'https://ctrl.example.org', basePath: ''}).url, 'https://ctrl.example.org');
  assert.equal(buildPairing({origin: 'https://ctrl.example.org', basePath: '/panel'}).url, 'https://ctrl.example.org/panel');
  assert.equal(buildPairing({origin: 'https://ctrl.example.org', basePath: '/panel/'}).url, 'https://ctrl.example.org/panel');
  assert.equal(buildPairing({origin: 'https://ctrl.example.org', basePath: '/a/b/'}).url, 'https://ctrl.example.org/a/b');
  assert.equal(normalizeBasePath('panel/'), '/panel');
});
test('pairing payload: loopback hosts are 127.0.0.1, localhost and ::1 (bracketed or not), in any case', () => {
  for (const h of ['127.0.0.1', 'localhost', '::1', '[::1]', 'LOCALHOST']) assert.equal(isLoopbackHost(h), true, h);
  for (const h of ['192.168.1.5', '10.0.2.2', 'example.org', '172.16.0.1', '', '[2001:db8::1]']) assert.equal(isLoopbackHost(h), false, h);
  assert.equal(buildPairing({origin: 'http://127.0.0.1:8080'}).loopback, true);
  assert.equal(buildPairing({origin: 'http://localhost:3000'}).loopback, true);
  assert.equal(buildPairing({origin: 'http://[::1]:8080'}).loopback, true);
  assert.equal(buildPairing({origin: 'https://192.168.1.5:8443'}).loopback, false);
});
test('pairing payload: a plain http origin is flagged unencrypted, https is not', () => {
  assert.equal(buildPairing({origin: 'http://ctrl.example.org'}).insecure, true);
  assert.equal(buildPairing({origin: 'http://127.0.0.1:8080'}).insecure, true); // loopback AND unencrypted
  assert.equal(buildPairing({origin: 'https://ctrl.example.org'}).insecure, false);
});
test('pairing payload: an unusable origin gives an empty address, never a guess', () => {
  const p = buildPairing({origin: ''});
  assert.equal(p.url, '');
  assert.equal(p.payload, '');
  assert.equal(p.loopback, false);
  assert.equal(p.insecure, false);
});

// ---- the encoder against a known vector ----
// Payload captured and decoded with zbarimg (independent decoder) on 2026-12-11 from the rendered SVG:
//   entropy-controller:https://controller.example.org:8443/panel
const VECTOR = 'entropy-controller:https://controller.example.org:8443/panel';
const VECTOR_GRID = [
  '111111101011101001000110001111111',
  '100000101011000010011010101000001',
  '101110101111000000111101101011101',
  '101110100000100111100110101011101',
  '101110101000011101011000001011101',
  '100000100011111011000101101000001',
  '111111101010101010101010101111111',
  '000000000110111010110010000000000',
  '100111111001001011011001010010111',
  '011101001101000100010111000011000',
  '110101111010001110101011111001011',
  '001011001111001111000011010000111',
  '000000111000111110100001101100000',
  '010010010010010110101101000101010',
  '110101100010100100110100101100100',
  '100001001100101000101010111101111',
  '100001111111001100011011011011011',
  '110001000001011100011110001110101',
  '011001101000101100011001110111101',
  '011110000111101110001011011001110',
  '000011100010010011001001000101010',
  '101111011010110100011101000011000',
  '100010100000001100101111001111111',
  '100010001100111101010011011010100',
  '110111100100010010100000111111000',
  '000000001110000100001000100010100',
  '111111101111010100110011101010000',
  '100000101111110100111011100011101',
  '101110101010101000000011111111011',
  '101110101101001100110010010100111',
  '101110100101101100110100010010111',
  '100000100110001000100010011111111',
  '111111101001101111111001100001000'
];
function encodeVector(payload) {
  const code = qrcode(0, 'M');
  code.addData(payload);
  code.make();
  const count = code.getModuleCount();
  const grid = [];
  for (let r = 0; r < count; r++) {
    let line = '';
    for (let c = 0; c < count; c++) line += code.isDark(r, c) ? '1' : '0';
    grid.push(line);
  }
  return grid;
}
test('encoder: the frozen vector grid reproduces for the captured payload, byte for byte', () => {
  assert.deepEqual(encodeVector(VECTOR), VECTOR_GRID);
});
test('encoder: the vector code has the shapes the QR spec fixes (size, three finders, timing)', () => {
  const grid = encodeVector(VECTOR), count = grid.length;
  // A valid symbol size: 21 + 4 per version.
  assert.ok(count >= 21 && (count - 21) % 4 === 0, `module count ${count}`);
  // Finder pattern: a 7x7 block, dark border ring, light ring, dark 3x3 centre. Checked at all three corners.
  const finder = (r0, c0) => {
    for (let r = 0; r < 7; r++) for (let c = 0; c < 7; c++) {
      const d = Math.max(Math.abs(r - 3), Math.abs(c - 3));
      const want = d === 3 || d <= 1;
      assert.equal(grid[r0 + r][c0 + c] === '1', want, `finder module ${r0 + r},${c0 + c}`);
    }
  };
  finder(0, 0); finder(0, count - 7); finder(count - 7, 0);
  // Timing patterns: row 6 and column 6 alternate dark and light between the finders (even indices are dark).
  for (let i = 8; i <= count - 9; i++) {
    assert.equal(grid[6][i] === '1', i % 2 === 0, `row timing ${i}`);
    assert.equal(grid[i][6] === '1', i % 2 === 0, `column timing ${i}`);
  }
});

// ---- the SVG renderer ----
test('qrSvg: a small grid renders as a light tile with dark modules and the given quiet zone', () => {
  const rows = ['1010', '0110', '1101', '0010'];
  const svg = qrSvg({count: 4, isDark: (r, c) => rows[r][c] === '1', quiet: 2, label: 'test code'});
  assert.equal(svg, '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8" role="img" aria-label="test code">'
    + '<rect width="8" height="8" fill="#ffffff"/>'
    + '<path fill="#000000" d="M2 2h1v1h-1zM4 2h1v1h-1zM3 3h2v1h-2zM2 4h2v1h-2zM5 4h1v1h-1zM4 5h1v1h-1z"/></svg>');
});
test('qrSvg: the default quiet zone is the four modules the QR spec requires', () => {
  assert.equal(QR_QUIET, 4);
  const svg = qrSvg({count: 1, isDark: () => true});
  assert.match(svg, /^<svg xmlns="http:\/\/www\.w3\.org\/2000\/svg" viewBox="0 0 9 9" aria-hidden="true"><rect width="9" height="9" fill="#ffffff"\/><path fill="#000000" d="M4 4h1v1h-1z"\/><\/svg>$/);
});
test('qrSvg: the label is escaped, so no injected markup can ride into the page', () => {
  const svg = qrSvg({count: 1, isDark: () => true, label: 'a & b "c" <d>'});
  assert.match(svg, /aria-label="a &amp; b &quot;c&quot; &lt;d&gt;"/);
});