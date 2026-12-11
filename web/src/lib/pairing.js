// The pairing payload for the "Connect a phone" code (t_d49d563f, parent t_3d7fec3a). Pure module: no DOM, no network,
// so node tests cover it. The Android app scans the code to fill in the controller address. The code carries the
// address only: never a token, a cookie or a credential (the security rule of the parent card).
// The entropy-controller: prefix lets the app reject codes from other tools.

export const PAIRING_PREFIX = 'entropy-controller:';
// The QR spec requires a quiet zone of four light modules around the code.
export const QR_QUIET = 4;
// A code must stay dark-on-light in both themes so any scanner can read it. These are fixed, not theme tokens.
export const QR_DARK = '#000000';
export const QR_LIGHT = '#ffffff';

// The hosts a phone cannot reach from another device. Browsers report the IPv6 loopback as "[::1]" in hostname.
const LOOPBACK_HOSTS = ['localhost', '127.0.0.1', '::1', '[::1]'];

// True for the loopback hosts, in any case. Everything else (LAN addresses, public names) is not loopback.
export function isLoopbackHost(hostname) {
  return LOOPBACK_HOSTS.includes(String(hostname ?? '').toLowerCase());
}

// The panel base path as a URL path: '' at the root, otherwise '/segment' with no trailing slash.
export function normalizeBasePath(basePath) {
  let p = String(basePath ?? '').trim();
  if (!p || p === '/') return '';
  if (!p.startsWith('/')) p = `/${p}`;
  return p.replace(/\/+$/, '');
}

// The address a phone needs, built from what this browser already has: its own origin plus the panel base path.
// Returns the URL, the scan payload, and the two facts the section must tell: the host is loopback (a phone cannot
// reach it) and the scheme is plain http (the connection is not encrypted). An unusable origin gives empty strings:
// the section then says the address is unknown instead of guessing.
export function buildPairing({origin, basePath = '/'} = {}) {
  let url = '', hostname = '', protocol = '';
  try {
    const u = new URL(String(origin ?? ''));
    if (u.origin && u.origin !== 'null') {
      hostname = u.hostname;
      protocol = u.protocol;
      url = `${u.origin}${normalizeBasePath(basePath)}`;
    }
  } catch { /* not a URL: leave everything empty */ }
  return {url, payload: url ? `${PAIRING_PREFIX}${url}` : '', loopback: isLoopbackHost(hostname), insecure: protocol === 'http:'};
}

const escapeAttr = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

// Renders a module grid as a standalone SVG: a light tile with the quiet zone, and dark modules. `count` is the grid
// size and `isDark(row, col)` says whether one module is dark. The output is deterministic text with no user data in
// it (the label is escaped), so the caller may inject it with {@html}. Horizontal runs of dark modules become one
// path command each, which keeps the markup small.
export function qrSvg({count, isDark, quiet = QR_QUIET, dark = QR_DARK, light = QR_LIGHT, label = ''}) {
  const n = Number(count) || 0;
  const size = n + 2 * quiet;
  const parts = [];
  for (let r = 0; r < n; r++) {
    let c = 0;
    while (c < n) {
      if (!isDark(r, c)) { c++; continue; }
      let run = 1;
      while (c + run < n && isDark(r, c + run)) run++;
      parts.push(`M${c + quiet} ${r + quiet}h${run}v1h-${run}z`);
      c += run;
    }
  }
  const a11y = label ? ` role="img" aria-label="${escapeAttr(label)}"` : ' aria-hidden="true"';
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${size} ${size}"${a11y}>`
    + `<rect width="${size}" height="${size}" fill="${light}"/>`
    + `<path fill="${dark}" d="${parts.join('')}"/></svg>`;
}