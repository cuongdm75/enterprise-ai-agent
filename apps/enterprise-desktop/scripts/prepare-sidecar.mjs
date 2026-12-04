import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const desktopDir = path.resolve(__dirname, "..");
const repoRoot = path.resolve(desktopDir, "..", "..");

const rustcVv = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
const hostMatch = rustcVv.match(/^host:\s*(\S+)/m);
if (!hostMatch) {
  throw new Error("Could not determine rustc host triple from `rustc -vV`");
}
const triple = hostMatch[1];
const isWin = triple.includes("windows");
const exeSuffix = isWin ? ".exe" : "";

console.log(`[prepare-sidecar] Building mock-craft-mcp (release) for ${triple}...`);
execFileSync("cargo", ["build", "-p", "mock-craft-mcp", "--release"], {
  cwd: repoRoot,
  stdio: "inherit",
});

const targetDir = process.env.CARGO_TARGET_DIR
  ? path.resolve(process.env.CARGO_TARGET_DIR)
  : path.join(repoRoot, "target");
const builtBin = path.join(targetDir, "release", `mock-craft-mcp${exeSuffix}`);
if (!fs.existsSync(builtBin)) {
  throw new Error(`Expected built binary not found at ${builtBin}`);
}

const binariesDir = path.join(desktopDir, "src-tauri", "binaries");
fs.mkdirSync(binariesDir, { recursive: true });
const destBin = path.join(binariesDir, `mock-craft-mcp-${triple}${exeSuffix}`);
fs.copyFileSync(builtBin, destBin);
if (!isWin) {
  fs.chmodSync(destBin, 0o755);
}
console.log(`[prepare-sidecar] Copied sidecar -> ${destBin}`);
