"use strict";

const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

function resolveCargo() {
  const ext = process.platform === "win32" ? ".exe" : "";
  const homeCargo = path.join(os.homedir(), ".cargo", "bin", `cargo${ext}`);
  if (fs.existsSync(homeCargo)) return homeCargo;
  return `cargo${ext}`;
}

function main() {
  const root = path.resolve(__dirname, "..");
  const cargo = resolveCargo();
  execFileSync(cargo, ["build", "--release", "-p", "pepsicode-cli"], {
    cwd: root,
    stdio: "inherit",
  });

  const ext = process.platform === "win32" ? ".exe" : "";
  const src = path.join(root, "target", "release", `pepsicode${ext}`);
  const outDir = path.join(root, "build", "desktop-backend", "pepsicode-server");
  fs.mkdirSync(outDir, { recursive: true });
  const dst = path.join(outDir, `pepsicode-server${ext}`);
  fs.copyFileSync(src, dst);
  if (process.platform !== "win32") {
    fs.chmodSync(dst, 0o755);
  }

  fs.writeFileSync(
    path.join(outDir, "rust-backend.json"),
    `${JSON.stringify({ runtime: "rust", binary: path.basename(dst) }, null, 2)}\n`,
    "utf8",
  );

  const pkg = JSON.parse(
    fs.readFileSync(path.join(root, "pepsicode-client", "package.json"), "utf8"),
  );
  fs.writeFileSync(
    path.join(root, "build", "build-info.json"),
    `${JSON.stringify(
      {
        version: pkg.version,
        runtime: "rust",
        builtAt: new Date().toISOString(),
      },
      null,
      2,
    )}\n`,
    "utf8",
  );

  execFileSync(dst, ["--self-test"], {
    cwd: path.join(root, "build"),
    stdio: "inherit",
  });

  const mb = (fs.statSync(dst).size / (1024 * 1024)).toFixed(2);
  console.log(`Rust desktop backend ready: ${dst} (${mb} MB)`);
}

if (require.main === module) {
  main();
}
