const fs = require("node:fs");
const path = require("node:path");

function assertBackend(directory) {
  if (!fs.existsSync(path.join(directory, "pepsicode-server.exe"))) {
    throw new Error("Missing backend. Run npm run backend:build first.");
  }
  if (!fs.existsSync(path.join(directory, "rust-backend.json"))) {
    throw new Error("Missing Rust backend manifest (rust-backend.json). Run npm run backend:build first.");
  }
}

module.exports = async (context) =>
  assertBackend(path.resolve(context.packager.projectDir, "../build/desktop-backend/pepsicode-server"));
module.exports.assertBackend = assertBackend;
