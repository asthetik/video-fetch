import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { API_ERROR_KINDS, toApiError } from "./asyncAction.ts";

// The structured error kinds cross three hand-maintained copies: Rust's
// ErrorKind enum (src-tauri/src/error.rs, snake_case on the wire), the
// ApiErrorKind union in src/types.ts and the runtime list toApiError admits.
// A kind added to only one of them used to be silently downgraded to a
// generic error on every surface, with no test turning red. The fixture list
// is the one source: typesContract.test.ts pins the types.ts union to it,
// this file pins the Rust enum and the runtime list to it.
const FIXTURE = JSON.parse(
  readFileSync(join(import.meta.dirname, "..", "types.contract.json"), "utf8"),
) as { ApiErrorKind: string[]; ErrorEnvelope: { kind: string } };
const ERROR_RS = readFileSync(
  join(import.meta.dirname, "..", "..", "src-tauri", "src", "error.rs"),
  "utf8",
);

/** Wire names of every ErrorKind variant: the enum is `rename_all = "snake_case"`. */
function rustErrorKinds(): string[] {
  const enumMatch = ERROR_RS.match(
    /#\[serde\(rename_all = "snake_case"\)\]\s*pub enum ErrorKind \{([^}]*)\}/,
  );
  assert.ok(
    enumMatch,
    'error.rs must keep `#[serde(rename_all = "snake_case")] pub enum ErrorKind { ... }`: the wire names derive from it',
  );
  assert.doesNotMatch(
    enumMatch[1],
    /rename\s*=/,
    "a variant-level serde rename would break the snake_case derivation here",
  );
  // Variant names only; doc comments and attributes never match this shape.
  const variants = [...enumMatch[1].matchAll(/^\s*([A-Z]\w*),/gm)].map(
    (m) => m[1],
  );
  assert.ok(variants.length > 0, "no ErrorKind variants found in error.rs");
  return variants.map((v) =>
    v.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase(),
  );
}

function sorted(values: readonly string[]): string[] {
  return [...values].sort();
}

test("the Rust ErrorKind enum and the fixture list the same kinds", () => {
  assert.deepEqual(
    sorted(rustErrorKinds()),
    sorted(FIXTURE.ApiErrorKind),
    "a variant added to or removed from error.rs must be mirrored in src/types.contract.json (and the TS copies pinned to it)",
  );
});

test("toApiError admits exactly the fixture kinds", () => {
  assert.deepEqual(
    sorted(API_ERROR_KINDS),
    sorted(FIXTURE.ApiErrorKind),
    "a kind missing from API_ERROR_KINDS is downgraded to a generic error by every surface",
  );
});

test("the golden ErrorEnvelope sample carries a listed kind", () => {
  assert.ok(
    FIXTURE.ApiErrorKind.includes(FIXTURE.ErrorEnvelope.kind),
    "the ErrorEnvelope fixture must sample a kind from the pinned set",
  );
});

test("every fixture kind survives toApiError and an unlisted one is dropped", () => {
  for (const kind of FIXTURE.ApiErrorKind) {
    assert.deepEqual(
      toApiError({ kind, message: "x" }),
      { message: "x", kind },
      `toApiError must keep the listed kind ${kind}`,
    );
  }
  assert.deepEqual(toApiError({ kind: "unlisted", message: "x" }), {
    message: "x",
    kind: undefined,
  });
});
