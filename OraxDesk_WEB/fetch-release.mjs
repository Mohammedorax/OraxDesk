/**
 * Bakes the latest GitHub release into src/lib/tajarib/releases.json so the
 * page's download links are generated at build time — never by calling the
 * GitHub API from a visitor's browser (rate limits, latency, no token).
 *
 * Only uploaded assets are recorded. Published previews have their own labels
 * and the primary Windows download follows the latest stable release.
 *
 * CI supplies GITHUB_TOKEN automatically; locally it runs unauthenticated.
 * A Pages build fails when the latest release cannot be verified. GitHub
 * Pages then keeps serving its existing deployment. Local builds can use the
 * committed snapshot when developing offline.
 */
import { readFileSync, writeFileSync, existsSync } from "fs";
import { join, dirname } from "path";
import { fileURLToPath } from "url";

const ROOT = dirname(fileURLToPath(import.meta.url));
const OUT = join(ROOT, "src", "lib", "tajarib", "releases.json");
const FALLBACK = join(ROOT, "src", "lib", "tajarib", "releases.fallback.json");
const REPO = "Mohammedorax/OraxDesk";
const RELEASES_PAGE = `https://github.com/${REPO}/releases/latest`;

function pick(assets, re) {
  const hit = assets.find((a) => re.test(a.name));
  return hit ? { name: hit.name } : null;
}

function desktopAssetsOf(release) {
  return (release.assets ?? []).filter((asset) =>
    asset.state === "uploaded" && asset.size > 0 && /^OraxDesk(?:[._ -]|$)/i.test(asset.name)
    && !/^OraxDesk[._ -]+Support(?:[._ -]|$)/i.test(asset.name)
  );
}

function linuxPackages(assets) {
  return {
    deb: pick(assets, /\.deb$/i),
    rpm: pick(assets, /\.rpm$/i),
    appImage: pick(assets, /\.AppImage$/i),
  };
}

async function lookupPreviews(headers, stableTag, includeLinux) {
  const stable = /^v?(\d+)\.(\d+)\.(\d+)$/.exec(stableTag)?.slice(1).map(Number);
  const response = await fetch(`https://api.github.com/repos/${REPO}/releases?per_page=12`, {
    headers,
    signal: AbortSignal.timeout(6_000),
  });
  if (!response.ok) throw new Error(`GitHub API ${response.status}`);
  const previews = { linuxPreview: null, windowsPreview: null };
  for (const release of await response.json()) {
    if (release.draft || !release.prerelease) continue;
    const match = /^preview-(\d+)\.(\d+)\.(\d+)$/.exec(release.tag_name);
    if (!match) continue;
    const parts = match.slice(1);
    const difference = stable && parts.map((part, index) => Number(part) - stable[index]).find(Boolean);
    if (stable && !(difference > 0)) continue;

    const descriptor = { tag: release.tag_name, version: parts.join(".") };
    const assets = desktopAssetsOf(release);
    if (!previews.windowsPreview && assets.some(({ name }) => /(?:-setup\.exe|\.msi)$/i.test(name))) {
      previews.windowsPreview = descriptor;
    }
    if (includeLinux && !previews.linuxPreview) {
      const packages = linuxPackages(assets);
      if (Object.values(packages).some(Boolean)) previews.linuxPreview = { ...descriptor, packages };
    }
    if (previews.windowsPreview && (!includeLinux || previews.linuxPreview)) break;
  }
  return previews;
}

try {
  const headers = {
    "User-Agent": "oraxdesk-website",
    Accept: "application/vnd.github+json",
    "Cache-Control": "no-cache",
  };
  if (process.env.GITHUB_TOKEN) {
    headers.Authorization = `Bearer ${process.env.GITHUB_TOKEN}`;
  }
  const res = await fetch(`https://api.github.com/repos/${REPO}/releases/latest`, {
    headers,
    signal: AbortSignal.timeout(10_000),
  });
  if (!res.ok) throw new Error(`GitHub API ${res.status}`);
  const rel = await res.json();

  if (rel.draft || rel.prerelease || !/^v?\d+\.\d+\.\d+$/.test(rel.tag_name)) {
    throw new Error("GitHub did not return a stable release");
  }
  const assets = (rel.assets ?? []).filter((asset) => asset.state === "uploaded" && asset.size > 0);
  const desktopAssets = desktopAssetsOf(rel);
  const windows = {
    portable: pick(desktopAssets, /-portable\.exe$/i),
    nsis: pick(desktopAssets, /-setup\.exe$/i),
    msi: pick(desktopAssets, /\.msi$/i),
  };
  // This release shipped Windows first. Keep the other installers tied to their real tag.
  let otherAssets = desktopAssets;
  let otherTag = rel.tag_name;
  if (rel.tag_name === "1.4.0" && !desktopAssets.some(a => /\.(dmg|rpm|deb|AppImage)$/i.test(a.name))) {
    const previous = await fetch(`https://api.github.com/repos/${REPO}/releases/tags/1.3.6`,
      { headers, signal: AbortSignal.timeout(10000) });
    if (!previous.ok) throw new Error("Cannot verify other platform downloads");
    const stable = await previous.json();
    if (stable.draft || stable.prerelease || stable.tag_name !== "1.3.6") throw new Error("Invalid platform release");
    otherTag = stable.tag_name;
    otherAssets = desktopAssetsOf(stable);
  }
  const macos = { dmg: pick(otherAssets, /\.dmg$/i) };
  const linux = linuxPackages(otherAssets);
  const required = [windows.nsis, windows.msi, macos.dmg, ...Object.values(linux)];
  if (required.some((asset) => !asset)) {
    throw new Error(`Release ${rel.tag_name} has an incomplete set of installers`);
  }
  if (process.env.GITHUB_ACTIONS === "true") {
    await Promise.all(required.map(async ({ name }, index) => {
      const url = `https://github.com/${REPO}/releases/download/${encodeURIComponent(index < 2 ? rel.tag_name : otherTag)}/${encodeURIComponent(name)}`;
      const response = await fetch(url, { method: "HEAD", signal: AbortSignal.timeout(15_000) });
      if (!response.ok) throw new Error(`Download ${name} returned HTTP ${response.status}`);
    }));
  }
  const previews = await lookupPreviews(headers, rel.tag_name, !Object.values(linux).some(Boolean)).catch((error) => {
    console.warn(`Preview lookup failed (${error.message}).`);
    return { linuxPreview: null, windowsPreview: null };
  });
  const data = {
    tag: rel.tag_name,
    version: rel.tag_name.replace(/^v/, ""),
    page: RELEASES_PAGE,
    source: `https://github.com/${REPO}/archive/refs/heads/main.zip`,
    ...previews,
    checksums: pick(assets, /^SHA256SUMS\.txt$/i),
    otherTag,
    platforms: { windows, macos, linux },
  };

  writeFileSync(OUT, JSON.stringify(data, null, 2) + "\n");
  console.log(`releases.json <- ${rel.tag_name} (${assets.length} assets)`);
} catch (err) {
  if (process.env.GITHUB_ACTIONS === "true") throw err;
  if (existsSync(FALLBACK) && !existsSync(OUT)) {
    writeFileSync(OUT, readFileSync(FALLBACK, "utf8"));
    console.log(`GitHub fetch failed (${err.message}); used committed fallback.`);
  } else {
    console.warn(
      `GitHub fetch failed (${err.message}); keeping the existing releases.json.`
    );
  }
}
