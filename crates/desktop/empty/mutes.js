// The mute form is a Tauri-IPC window like the setup form. It lists the
// controller's projects and saves the muted subset for this installation.
// Filtering hides rows only; checkbox state survives filtering, like the
// Linux dialog.
const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
const search = document.getElementById("search");
const list = document.getElementById("list");
const error = document.getElementById("error");
const save = document.getElementById("save");
const cancel = document.getElementById("cancel");
const checked = new Set();
let loaded = false;

function render() {
  const query = search.value.trim().toLowerCase();
  list.textContent = "";
  render.boxes = [];
  let shown = 0;
  for (const choice of render.choices) {
    if (query && !choice.name.toLowerCase().includes(query)) continue;
    shown += 1;
    const label = document.createElement("label");
    const box = document.createElement("input");
    box.type = "checkbox";
    box.value = choice.id;
    box.checked = checked.has(choice.id);
    box.disabled = saving;
    render.boxes.push(box);
    label.append(box, document.createTextNode(` ${choice.name}`));
    list.append(label);
  }
  if (!shown) {
    const empty = document.createElement("p");
    empty.textContent = render.choices.length
      ? "No projects match."
      : "No projects available.";
    list.append(empty);
  }
}
render.choices = [];
render.boxes = [];

list.addEventListener("change", (event) => {
  const box = event.target;
  if (!box || box.type !== "checkbox") return;
  if (box.checked) checked.add(box.value);
  else checked.delete(box.value);
});

search.addEventListener("input", () => {
  if (loaded) render();
});

invoke("mutes_load")
  .then((view) => {
    render.choices = view.projects.map((project) => ({
      id: project.id,
      name: project.name,
    }));
    for (const id of view.muted) checked.add(id);
    loaded = true;
    render();
    save.disabled = false;
  })
  .catch((cause) => {
    error.textContent = String(cause);
  });

save.disabled = true;
// One write at a time: while a save is pending every control stays locked,
// so a double click cannot send two saves, mid-write edits cannot be
// dropped, and Cancel cannot close the form under a late success. A failed
// save unlocks everything for one explicit retry.
let saving = false;
function setSaving(state) {
  saving = state;
  save.disabled = state || !loaded;
  cancel.disabled = state;
  search.disabled = state;
  for (const box of render.boxes) box.disabled = state;
}
save.addEventListener("click", () => {
  if (saving) return;
  setSaving(true);
  error.textContent = "";
  invoke("mutes_save", { projects: [...checked] })
    .catch((cause) => {
      error.textContent = String(cause);
    })
    .finally(() => {
      setSaving(false);
    });
});
cancel.addEventListener("click", () => {
  invoke("mutes_close").catch(() => {});
});
