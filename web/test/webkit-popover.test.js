// GitHub issue #3: WebKitGTK 2.52, bundled in the AppImage, gives a fixed popover the full viewport height when only top and right are set
// and the height is the default fit-content. Chromium does not show the defect, so the browser suite cannot catch it. Each top-layer
// popover that the panel places by top/right or top/left must set height: auto. Checked in the AppImage WebKit with
// /arboretum/entropy-issue3/probe-real.py: the user menu measured 900 px in a 900 px window before the fix and 118 px after it.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';

const css = readFileSync(new URL('../src/style.css', import.meta.url), 'utf8');
const rule = sel => { const i = css.indexOf(`\n${sel} {`); assert.ok(i >= 0, `${sel} rule exists`); return css.slice(i, css.indexOf('}', i)); };

for (const sel of ['.user-pop', '.info-pop']) {
  test(`${sel} sets height: auto so WebKitGTK does not stretch it to the window height`, () => {
    assert.match(rule(sel), /position: fixed/);
    assert.match(rule(sel), /height: auto;/);
  });
}

test('tab rows reserve overlay-scrollbar room only while they scroll', () => {
  assert.match(rule(".seg.scroll[role='tablist'].overflowing"), /padding-bottom: 8px;/);
  assert.doesNotMatch(css, /^\.seg\.scroll\[role='tablist'\] \{/m, 'a row that fits keeps the track padding, so the pills stay centered (t_6310847e)');
  assert.match(rule(".drawer .seg.scroll[role='tablist']"), /padding-bottom: 2px;/, 'wrapped drawer rows keep the track padding');
  assert.doesNotMatch(rule('.seg.scroll'), /padding-bottom/, 'toolbar rows keep the height of the input beside them');
});
