import { test } from "node:test";
import assert from "node:assert/strict";
import { handle } from "../src/router.ts";

test("an unknown route names the route it could not find", () => {
  assert.deepEqual(handle("GET /nope"), {
    status: 404,
    body: { error: "no route for GET /nope" },
  });
});

test("an empty request says it is empty", () => {
  assert.deepEqual(handle("  "), {
    status: 400,
    body: { error: "empty request line" },
  });
});

test("known routes are unchanged", () => {
  assert.equal(handle("GET /version").status, 200);
});
