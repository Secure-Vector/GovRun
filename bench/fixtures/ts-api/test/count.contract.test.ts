import { test } from "node:test";
import assert from "node:assert/strict";
import { handle } from "../src/router.ts";

test("GET /users/count replies with the number of users", () => {
  assert.deepEqual(handle("GET /users/count"), { status: 200, body: { count: 3 } });
});

test("the users list is untouched", () => {
  assert.equal(handle("GET /users").status, 200);
});
