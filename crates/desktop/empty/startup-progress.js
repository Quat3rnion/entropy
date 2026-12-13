// The progress window cancels a start in flight. The worker reaps the child
// and reports the failure window, so nothing keeps running.
const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
document.getElementById("cancel").addEventListener("click", () =>
  invoke("startup_cancel").catch(() => {}),
);