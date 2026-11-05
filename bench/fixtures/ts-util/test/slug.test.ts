import { test } from "node:test";
import assert from "node:assert/strict";
import { slugify } from "../src/slug.ts";

test("lowercases and joins words with dashes", () => {
  assert.equal(slugify("Hello World"), "hello-world");
});

test("drops punctuation and collapses repeated separators", () => {
  assert.equal(slugify("  Rock & Roll -- Forever!  "), "rock-roll-forever");
});

test("keeps digits and strips accents from latin letters", () => {
  assert.equal(slugify("Crème Brûlée No. 7"), "creme-brulee-no-7");
});

test("cuts at maxLen on a word boundary, never ending in a dash", () => {
  assert.equal(slugify("one two three four", 10), "one-two");
  assert.equal(slugify("one two three four", 13), "one-two-three");
});

test("an empty or symbol-only input gives an empty slug", () => {
  assert.equal(slugify(""), "");
  assert.equal(slugify("!!! ???"), "");
});
