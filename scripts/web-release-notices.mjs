import {createRequire} from 'node:module';
import {existsSync, readFileSync} from 'node:fs';
import {resolve, sep} from 'node:path';

const require = createRequire(resolve('package.json'));
const {build} = await import(require.resolve('vite'));
const {packages} = require('./package-lock.json');
const modules = resolve('node_modules') + sep;
const bundled = new Set();

await build({
  logLevel: 'silent',
  build: {write: false},
  plugins: [{
    name: 'entropy-notices',
    generateBundle(_, output) {
      for (const chunk of Object.values(output)) {
        if (chunk.type !== 'chunk') continue;
        for (const [id, module] of Object.entries(chunk.modules)) {
          if (!module.renderedLength && !id.endsWith('.css')) continue;
          if (id === '\0vite/modulepreload-polyfill.js') {
            bundled.add('node_modules/vite');
          } else if (id.startsWith(modules)) {
            let key = id.slice(process.cwd().length + 1);
            while (key.includes('/') && !packages[key]) key = key.slice(0, key.lastIndexOf('/'));
            if (!packages[key]) throw new Error(`Missing lock entry for ${id}`);
            bundled.add(key);
          }
        }
      }
    },
  }],
});

// These top-level packages must still be represented in the build output.
for (const name of Object.keys(packages[''].dependencies)) {
  if (!bundled.has(`node_modules/${name}`)) throw new Error(`Missing bundled package: ${name}`);
}

const accepted = new Set(['MIT', 'Apache-2.0', '(MPL-2.0 OR Apache-2.0)', 'OFL-1.1', 'ISC']);
const read = file => readFileSync(file, 'utf8').replaceAll('\r\n', '\n').trimEnd();
console.log('\n## Web panel\n');
for (const key of [...bundled].sort()) {
  const {version, license} = packages[key];
  const name = key.split('node_modules/').at(-1);
  if (!accepted.has(license)) throw new Error(`Review the licence of ${name} ${version}: ${license}`);
  let notice;
  if (name.startsWith('@firebase/') && license === 'Apache-2.0' && !existsSync(`${key}/LICENSE`)) {
    // The Firebase npm archives do not carry the upstream LICENSE file.
    notice = read('../packaging/apache-license.txt');
  } else switch (name) {
    case 'qrcode-generator': {
      // The npm archive contains the copyright header but not the MIT text.
      const copyright = read(`${key}/dist/qrcode.mjs`).match(/^\/\/ (Copyright .+)$/m);
      if (!copyright) throw new Error('Missing QR Code Generator copyright notice.');
      notice = read('../packaging/mit-license.txt').replace('{copyright}', copyright[1]);
      break;
    }
    case 'dompurify': {
      const header = read(`${key}/dist/purify.es.mjs`).split('\n')[0];
      if (!header.startsWith('/*! @license DOMPurify')) throw new Error('Missing DOMPurify notice.');
      notice = `${header}\n\n${read(`${key}/LICENSE`)}`;
      break;
    }
    case 'vite':
      // Only the modulepreload polyfill runs in the browser.
      notice = read(`${key}/LICENSE.md`).split('\n# Licenses of bundled dependencies')[0].trimEnd();
      break;
    case 'svelte':
      notice = read(`${key}/LICENSE.md`);
      break;
    case 'clsx':
      notice = read(`${key}/license`);
      break;
    default:
      notice = read(`${key}/LICENSE`);
  }
  console.log(`### ${name} ${version} (${name === 'dompurify' ? 'Apache-2.0' : license})\n`);
  console.log(`${notice.split('\n').map(line => line.trimEnd())
    .map(line => line ? `    ${line}` : '').join('\n')}\n`);
}
