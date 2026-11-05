import { test } from "node:test";
import assert from "node:assert/strict";
import { handle } from "../src/router.ts";

test("version route", () => {
  assert.deepEqual(handle("GET /version"), { status: 200, body: { version: "1.0.0" } });
});

test("unknown route", () => {
  assert.equal(handle("GET /nope").status, 404);
});
