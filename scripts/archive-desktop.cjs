"use strict";

const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

function createArchive(stage, target) {
  for (const rel of [
    "Pepsicode.exe",
    "PepsicodeDesktop.exe",
    "resources/app.asar",
    "resources/backend/pepsicode-server.exe",
  ]) {
    if (!fs.existsSync(path.join(stage, rel))) {
      throw new Error(`Incomplete desktop staging: ${rel}`);
    }
  }
  fs.mkdirSync(path.dirname(target), { recursive: true });
  if (fs.existsSync(target)) {
    fs.unlinkSync(target);
  }
  if (process.platform === "win32") {
    execFileSync(
      "powershell",
      [
        "-NoProfile",
        "-Command",
        `Compress-Archive -Path '${stage}\\*' -DestinationPath '${target}' -CompressionLevel Optimal -Force`,
      ],
      { stdio: "inherit" },
    );
  } else {
    execFileSync("zip", ["-r", "-q", target, "."], { cwd: stage, stdio: "inherit" });
  }
}

if (require.main === module) {
  const root = path.resolve(__dirname, "..");
  const client = path.join(root, "pepsicode-client");
  const version = JSON.parse(fs.readFileSync(path.join(client, "package.json"), "utf8")).version;
  const target = path.join(client, "release", `Pepsicode-${version}-win-x64.zip`);
  createArchive(path.join(client, "release", "win-unpacked"), target);
  console.log(`Desktop archive created: ${target}`);
}
