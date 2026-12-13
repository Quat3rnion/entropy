// The startup failure window shows the recorded reason and offers Retry or a
// remote controller. It never talks to a controller. A retry can fail again
// and the shell records a new reason, so the display follows the recorded
// state instead of keeping the first text.
const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
const reason = document.getElementById("reason");
let shown = null;

function display(text) {
  if (text === shown) return;
  shown = text;
  reason.textContent = text;
}

invoke("startup_error")
  .then(display)
  .catch(() => display("The startup failure reason is not recorded."));

setInterval(() => {
  invoke("startup_error")
    .then(display)
    .catch(() => {});
}, 1000);

document.getElementById("retry").addEventListener("click", () =>
  invoke("startup_retry").catch((cause) => display(String(cause))),
);
document.getElementById("remote").addEventListener("click", () =>
  invoke("startup_remote").catch((cause) => display(String(cause))),
);