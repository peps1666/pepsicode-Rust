const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { assertBackend } = require("../scripts/check-backend.cjs");

test("packaging rejects a missing or incomplete Rust backend", () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "pepsi-package-"));
  try {
    assert.throws(() => assertBackend(directory), /backend:build/);
    fs.writeFileSync(path.join(directory, "pepsicode-server.exe"), "fixture");
    assert.throws(() => assertBackend(directory), /rust-backend\.json/);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("packaging accepts a self-contained Rust single-binary backend", () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "pepsi-rust-package-"));
  try {
    fs.writeFileSync(path.join(directory, "pepsicode-server.exe"), "rust-binary");
    fs.writeFileSync(path.join(directory, "rust-backend.json"), JSON.stringify({ runtime: "rust" }));
    assert.doesNotThrow(() => assertBackend(directory));
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});
