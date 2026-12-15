// Vitest's bundled undici uses node:zlib.createZstdDecompress. CI, the
// reproducible toolchain pin and local test runs share Node 26 LTS; fail with
// an actionable message instead of a worker-stack trace when they drift.
const [major, minor] = process.versions.node.split(".").map((part) => Number.parseInt(part, 10));
if (major < 26 || (major === 26 && minor < 15)) {
  console.error(
    `OraxDesk UI tests require Node 26.15 or newer; found ${process.versions.node}.\n` +
      "Switch to Node 26.15 LTS and rerun npm test.",
  );
  process.exit(1);
}
