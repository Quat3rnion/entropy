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

async function submit(action) {
  error.textContent = "";
  try {
    await action();
  } catch (cause) {
    error.textContent = String(cause);
  }
}

connect.addEventListener("click", () =>
  submit(() => invoke("setup_connect", { url: url.value })),
);
local.addEventListener("click", () => submit(() => invoke("setup_local")));
cancel.addEventListener("click", () => submit(() => invoke("setup_cancel")));
url.addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    submit(() => invoke("setup_connect", { url: url.value }));
  }
});
