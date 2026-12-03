// Stage the `dvv` sidecar so a plain `cargo tauri build` bundles it.
//
// WHY THIS EXISTS
//
// The sidecar is what lets an AI agent reach this computer's agent plane.
// Without it the installer is a viewer and nothing else, and NOTHING SAYS
// SO: the build succeeds, the installer installs, and the feature is
// simply not there.
//
// It used to be worse than that. The `externalBin` entry lived in
// `tauri.release.conf.json`, a config that is merged only when it is named
// on the command line, so a plain `cargo tauri build` -- the command the
// README tells a person to run -- produced an installer with no sidecar in
// it. The build was green and the agent plane was dead.
//
// So the sidecar is now in the BASE config, which means a build that cannot
// find it FAILS rather than quietly shipping without it. The failure was
// seen and it said exactly what was missing:
//
//   resource path `binaries\dvv-x86_64-pc-windows-msvc.exe` doesn't exist
//
// WHICH IS WHEN IT HAS TO HAPPEN
//
// Before the APP build, not before the bundling. The sidecar is embedded in
// the app binary as a resource, and the embedding happens while the app is
// being compiled, so a sidecar staged afterwards is a sidecar that is too
// late. That is why this runs from `beforeBuildCommand`.
//
// WHAT IT DOES
//
// Tauri looks for the sidecar at `src-tauri/binaries/dvv-<target-triple>`.
// A local build is always for the host, and the host triple is what `rustc`
// reports.

import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { copyFileSync, existsSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");

/** The triple this machine builds for. */
function hostTriple() {
  const version = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const host = version.split("\n").find((line) => line.startsWith("host:"));
  if (!host) {
    throw new Error("rustc did not report a host triple; cannot stage the sidecar");
  }
  return host.slice("host:".length).trim();
}

const triple = hostTriple();
const extension = triple.includes("windows") ? ".exe" : "";

// The name Tauri looks for: the binary name, the target triple, and the
// platform's executable extension.
const staged = join(root, "src-tauri", "binaries", `dvv-${triple}${extension}`);

// A macOS UNIVERSAL sidecar, staged by the release workflow, must survive a
// host build: Tauri looks for it under `dvv-universal-apple-darwin`, and it is
// not something this script can produce.
const universal = join(root, "src-tauri", "binaries", "dvv-universal-apple-darwin");
if (triple.includes("apple-darwin") && existsSync(universal)) {
  console.log("a universal sidecar is staged; leaving it alone");
  process.exit(0);
}

// CI stages a debug build before invoking the workspace checks directly.
const profile = process.argv.includes("--debug") ? "debug" : "release";

// The host sidecar is ALWAYS refreshed. A sidecar that was already staged used
// to be left alone, and that shipped a stale binary: the file stayed from the
// previous release while `target/release/dvv` was rebuilt, so the installer
// carried last version's sidecar next to this version's app. The build is
// incremental, so refreshing costs nothing when the sidecar is already current.
const args = ["build", "--locked", "-p", "dvv", "--bin", "dvv", "--message-format=json-render-diagnostics"];
if (profile === "release") args.push("--release");
const build = spawn("cargo", args, {
  cwd: root,
  stdio: ["ignore", "pipe", "inherit"],
});
const output = createInterface({ input: build.stdout });
let source;
const [[exitCode, signal]] = await Promise.all([
  once(build, "close"),
  (async () => {
    for await (const line of output) {
      if (!line.startsWith("{")) {
        console.log(line);
        continue;
      }
      const artifact = JSON.parse(line);
      if (artifact.reason === "compiler-artifact" && artifact.target.name === "dvv" && artifact.executable) {
        source = artifact.executable;
      }
    }
  })(),
]);
if (exitCode !== 0) {
  throw new Error(`dvv build failed (${signal ?? exitCode})`);
}
if (!source || !existsSync(source)) {
  throw new Error("Cargo did not produce a dvv executable for staging.");
}
mkdirSync(dirname(staged), { recursive: true });
copyFileSync(source, staged);
console.log(`staged the sidecar for ${triple}: ${staged}`);
