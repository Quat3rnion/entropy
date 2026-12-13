// The setup form is a local Tauri-IPC window in the shell. It stores the
// chosen controller URL through a command and never talks to a controller.
const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
const url = document.getElementById("url");
const error = document.getElementById("error");
const local = document.getElementById("local");
const connect = document.getElementById("connect");
const cancel = document.getElementById("cancel");

invoke("setup_state")
  .then((bundled) => {
    local.hidden = !bundled;
  })
  .catch(() => {
    local.hidden = true;
  });

// One submission at a time: a double click or Enter while a probe runs must
// not start a second, competing submission. Cancel stays available so the
// form can always be dismissed; the shell rejects a late result by
// generation, so a cancelled probe cannot save.
let busy = false;
async function submit(action) {
  if (busy) return;
  busy = true;
  error.textContent = "";
  connect.disabled = true;
  local.disabled = true;
  try {
    await action();
  } catch (cause) {
    error.textContent = String(cause);
  } finally {
    busy = false;
    connect.disabled = false;
    local.disabled = false;
  }
}

connect.addEventListener("click", () =>
  submit(() => invoke("setup_connect", { url: url.value })),
);
local.addEventListener("click", () => submit(() => invoke("setup_local")));
cancel.addEventListener("click", () => {
  error.textContent = "";
  invoke("setup_cancel").catch((cause) => {
    error.textContent = String(cause);
  });
});
url.addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    submit(() => invoke("setup_connect", { url: url.value }));
  }
});