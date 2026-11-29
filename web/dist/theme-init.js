// Set the theme before first paint so the page never flashes the wrong theme.
// External file, not inline, so a strict Content-Security-Policy cannot block it.
// The key and shape match src/lib/prefs.js (entropy.operator.v2, field theme).
(function () {
  var theme = 'dark';
  try {
    var saved = JSON.parse(localStorage.getItem('entropy.operator.v2') || 'null');
    if (saved && saved.theme === 'light') theme = 'light';
  } catch (e) {}
  var root = document.documentElement;
  root.dataset.theme = theme;
  root.style.colorScheme = theme;
})();
