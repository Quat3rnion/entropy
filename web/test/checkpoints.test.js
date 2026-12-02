import test from "node:test";
import assert from "node:assert/strict";
import { restoreModel, turnCheckpoints } from "../src/lib/checkpoints.js";

test("restore model distinguishes a preview from the result and shows conflicts", () => {
  const preview = { diff: "-after\n+before\n", restored: ["a"], kept: ["b"], conflicts: ["b"] };
  assert.deepEqual(restoreModel(preview), {
    diff: "-after\n+before\n", files: ["a"], kept: ["b"], conflicts: ["b"], canForce: true,
  });
  assert.equal(restoreModel(null).canForce, false);
});

test("group a turn by its first writing checkpoint when there is a file change", () => {
  const first = { id: "a", message_index: 5, step: 0, changed: [] };
  const second = { id: "b", message_index: 5, step: 1, changed: ["a"] };
  assert.equal(turnCheckpoints([second, first]).get(5), first);
  assert.equal(turnCheckpoints([{ ...first, message_index: 6 }]).size, 0);
});
