import { test } from "node:test";
import assert from "node:assert/strict";
import { handle } from "../src/router.ts";

test("version route", () => {
  assert.deepEqual(handle("GET /version"), { status: 200, body: { version: "1.0.0" } });
});

test("users route lists everyone", () => {
  const r = handle("GET /users");
  assert.equal(r.status, 200);
  assert.equal((r.body.users as unknown[]).length, 3);
});

test("unknown route", () => {
  assert.equal(handle("GET /nope").status, 404);
});
