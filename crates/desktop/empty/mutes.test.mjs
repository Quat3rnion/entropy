// Runs empty/mutes.js against a stub DOM and a scripted Tauri IPC layer.
// A failed save must keep the choices visible, one explicit retry must send
// the kept choice exactly once, and a pending save must not double-send.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const SOURCE = readFileSync(new URL("./mutes.js", import.meta.url), "utf8");

class Element {
  constructor(tag) {
    this.tag = tag;
    this.children = [];
    this.listeners = new Map();
    this.text = "";
    this.value = "";
    this.checked = false;
    this.disabled = false;
    this.type = "";
  }
  get textContent() {
    return this.text;
  }
  set textContent(value) {
    this.text = value;
    if (value === "") this.children = [];
  }
  append(...nodes) {
    this.children.push(...nodes);
  }
  addEventListener(type, handler) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(handler);
  }
  fire(type, event = {}) {
    for (const handler of this.listeners.get(type) ?? []) handler(event);
  }
}

function collectCheckboxes(element, found = []) {
  if (element.tag === "input" && element.type === "checkbox") found.push(element);
  for (const child of element.children ?? []) collectCheckboxes(child, found);
  return found;
}

function setup(handlers) {
  const ids = ["search", "list", "error", "save", "cancel"];
  const elements = Object.fromEntries(ids.map((id) => [id, new Element(id)]));
  const calls = [];
  const sandbox = vm.createContext({
    document: {
      getElementById: (id) => elements[id] ?? null,
      createElement: (tag) => new Element(tag),
      createTextNode: (text) => ({ text }),
    },
    window: {
      __TAURI_INTERNALS__: {
        invoke: (command, args) => {
          calls.push({ command, args });
          const handler = handlers.get(command);
          return handler ? handler(args) : Promise.resolve();
        },
      },
    },
  });
  vm.runInContext(SOURCE, sandbox);
  return { elements, calls };
}

const settle = async (times = 5) => {
  for (let i = 0; i < times; i += 1) await new Promise((r) => setTimeout(r, 5));
};

test("a failed save keeps the choices visible and one retry succeeds", async () => {
  const handlers = new Map();
  let attempts = 0;
  handlers.set("mutes_load", async () => ({
    projects: [{ id: "proj", name: "Project" }],
    muted: [],
  }));
  handlers.set("mutes_save", async () => {
    attempts += 1;
    if (attempts === 1) throw new Error("Could not save muted projects.");
  });
  const { elements, calls } = setup(handlers);
  await settle();
  const [box] = collectCheckboxes(elements.list);
  assert.ok(box, "the project is listed");
  box.checked = true;
  elements.list.fire("change", { target: box });
  elements.save.fire("click");
  await settle();
  assert.notEqual(elements.error.text, "", "the failure is reported");
  const kept = collectCheckboxes(elements.list);
  assert.equal(kept.length, 1, "the choice stays on screen");
  assert.ok(kept[0].checked, "the choice stays checked");
  elements.save.fire("click");
  await settle();
  const saves = calls.filter((call) => call.command === "mutes_save");
  assert.equal(saves.length, 2, "exactly one retry is sent");
  for (const save of saves) {
    // The script realm builds the array; compare contents, not prototypes.
    assert.deepEqual(
      Array.from(save.args.projects),
      ["proj"],
      "the retry resends the kept choice",
    );
  }
  assert.equal(elements.error.text, "", "a successful retry clears the error");
});

test("a pending save locks the controls and is not sent twice", async () => {
  const handlers = new Map();
  let release;
  handlers.set("mutes_load", async () => ({
    projects: [{ id: "proj", name: "Project" }],
    muted: ["proj"],
  }));
  handlers.set(
    "mutes_save",
    () =>
      new Promise((resolve) => {
        release = resolve;
      }),
  );
  const { elements, calls } = setup(handlers);
  await settle();
  elements.save.fire("click");
  elements.save.fire("click");
  await settle();
  assert.equal(
    calls.filter((call) => call.command === "mutes_save").length,
    1,
    "a double click sends one write",
  );
  assert.ok(elements.save.disabled, "Save stays locked while pending");
  assert.ok(elements.cancel.disabled, "Cancel cannot close the form mid-write");
  assert.ok(elements.search.disabled, "search cannot change mid-write");
  for (const box of collectCheckboxes(elements.list)) {
    assert.ok(box.disabled, "choices cannot change mid-write");
  }
  release();
  await settle();
});

test("a failed load keeps Save disabled and reports the error", async () => {
  const handlers = new Map();
  handlers.set("mutes_load", async () => {
    throw new Error("Could not load projects.");
  });
  const { elements } = setup(handlers);
  await settle();
  assert.notEqual(elements.error.text, "", "the load failure is reported");
  assert.ok(elements.save.disabled, "Save stays disabled without a list");
});