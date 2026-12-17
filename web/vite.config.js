import {defineConfig} from 'vite';
import {svelte} from '@sveltejs/vite-plugin-svelte';

const proxy = {'/api': process.env.ENTROPY_CONTROLLER || 'http://127.0.0.1:8080'};
// 3.08: pages are separate chunks. URLs that the JavaScript builds (chunk preloads, workers) resolve against the module's own URL, not
// the site root, so a panel under a path prefix loads its pages from <base>/assets/ as the API does (lib/api.js apiBase).
const relativeInJs = (_file, {hostType}) => (hostType === 'js' ? {relative: true} : undefined);
// All CSS stays in one stylesheet that the page links at start (cssCodeSplit: false), so a page that loads later, or offline, has its
// styles already. Vite writes the CSS of on-demand pages after the entry's CSS. src/style.css was last when every page was in the entry,
// and its rules win ties with component rules, so this plugin moves the block between the two marker rules back to the end.
const MARK = n => new RegExp(`\\[data-entropy-css-mark=["']?style-${n}["']?\\]\\{--entropy-css-mark:\\s*\\d\\}`);
export function styleLast(css) {
  const start = css.match(MARK('start')), end = css.match(MARK('end'));
  if (!start || !end || end.index < start.index) throw new Error('style.css markers not found in the built stylesheet');
  const stop = end.index + end[0].length;
  return css.slice(0, start.index) + css.slice(stop) + css.slice(start.index, stop);
}
const keepStyleLast = {
  name: 'entropy-style-last', enforce: 'post', apply: 'build',
  generateBundle(_options, bundle) {
    const sheets = Object.values(bundle).filter(f => f.type === 'asset' && f.fileName.endsWith('.css'));
    if (sheets.length !== 1) this.error(`expected one stylesheet, found ${sheets.length}`);
    sheets[0].source = styleLast(String(sheets[0].source));
  }
};
// 5.16: the panel can be mounted under a path prefix (a proxy strips it), so the built HTML must not pin assets to the site root.
// base './' emits relative asset references in index.html; public files (favicon, theme-init) are referenced relatively there too.
export default defineConfig({
  base: './',
  plugins: [svelte(), keepStyleLast], server: {proxy}, preview: {proxy},
  build: {outDir: '../target/entropy-web', emptyOutDir: true, cssCodeSplit: false},
  experimental: {renderBuiltUrl: relativeInJs}
});
