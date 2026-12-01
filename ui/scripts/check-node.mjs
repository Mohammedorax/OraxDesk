// Vitest's bundled undici uses node:zlib.createZstdDecompress, which was
// added after Node 22.13. CI runs Node 24; keep local test runs on the same
// runtime and fail with an actionable message instead of a worker-stack trace.
const major = Number.parseInt(process.versions.node.split(".")[0], 10);
if (major < 24 || (major === 24 && Number.parseInt(process.versions.node.split(".")[1], 10) < 15)) {
  console.error(
    `OraxDesk UI tests require Node 24.15 or newer; found ${process.versions.node}.\n` +
      "Switch to Node 24 (for example: nvm install 24.15 && nvm use 24.15) and rerun npm test.",
  );
  process.exit(1);
}
