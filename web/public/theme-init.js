// Set the theme before first paint so the page never flashes the wrong theme.
// External file, not inline, so a strict Content-Security-Policy cannot block it.
// M7.35: the store caches the chosen dark and light themes with all their tokens in entropy.theme.v1 (see src/lib/themes.js cacheOf), so
// this file needs no palette of its own: it picks the dark or light one (following prefers-color-scheme when the operator asked for that)
// and sets its tokens on :root. Without a cache it falls back to the older entropy.operator.v2 field and the palette in style.css.
(function () {
  var root = document.documentElement, mode = 'dark', pick = null;
  var COLOR = /^(#[0-9a-fA-F]{3,8}|rgba?\([0-9.,\s]+\)|transparent)$/;
  try {
    var c = JSON.parse(localStorage.getItem('entropy.theme.v1') || 'null');
    if (c && c.v === 1 && c.dark && c.light) {
      var sysDark = !window.matchMedia || window.matchMedia('(prefers-color-scheme: dark)').matches;
      mode = c.follow ? (sysDark ? 'dark' : 'light') : (c.mode === 'light' ? 'light' : 'dark');
      pick = c[mode];
    } else {
      var saved = JSON.parse(localStorage.getItem('entropy.operator.v2') || 'null');
      if (saved && saved.theme === 'light') mode = 'light';
    }
  } catch (e) { pick = null; }
  root.dataset.theme = mode;
  root.style.colorScheme = mode;
  if (pick && pick.tokens && typeof pick.tokens === 'object') {
    if (typeof pick.id === 'string') root.dataset.themeId = pick.id;
    for (var k in pick.tokens) {
      var v = String(pick.tokens[k]);
      if (/^[a-z0-9-]{1,30}$/.test(k) && COLOR.test(v)) root.style.setProperty('--' + k, v);
    }
  }
})();
