/**
 * Bakes the latest GitHub release into src/lib/tajarib/releases.json so the
 * page's download links are generated at build time — never by calling the
 * GitHub API from a visitor's browser (rate limits, latency, no token).
 *
 * Only uploaded assets are recorded. When the stable release has no Linux
 * packages, a published Linux preview can be displayed with its own label.
 *
 * CI supplies GITHUB_TOKEN automatically; locally it runs unauthenticated.
 * On any failure the previous releases.json is kept and the build proceeds —
 * a stale download link beats a broken build.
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
    asset.state === "uploaded" && /^OraxDesk(?:[._ -]|$)/i.test(asset.name)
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

async function lookupLinuxPreview(headers) {
  const response = await fetch(`https://api.github.com/repos/${REPO}/releases?per_page=12`, {
    headers,
    signal: AbortSignal.timeout(6_000),
  });
  if (!response.ok) throw new Error(`GitHub API ${response.status}`);
  for (const release of await response.json()) {
    if (release.draft || !release.prerelease || !/^preview-\d+\.\d+\.\d+$/.test(release.tag_name)) continue;
    const packages = linuxPackages(desktopAssetsOf(release));
    if (Object.values(packages).some(Boolean)) {
      return { tag: release.tag_name, version: release.tag_name.slice("preview-".length), packages };
    }
  }
  return null;
}

try {
  const headers = {
    "User-Agent": "oraxdesk-website",
    Accept: "application/vnd.github+json",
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

  const assets = rel.assets ?? [];
  const desktopAssets = desktopAssetsOf(rel);
  const linux = linuxPackages(desktopAssets);
  const linuxPreview = Object.values(linux).some(Boolean) ? null : await lookupLinuxPreview(headers).catch((error) => {
    console.warn(`Linux preview lookup failed (${error.message}).`);
    return null;
  });
  const data = {
    tag: rel.tag_name,
    version: rel.tag_name.replace(/^v/, ""),
    page: RELEASES_PAGE,
    source: `https://github.com/${REPO}/archive/refs/heads/main.zip`,
    linuxPreview,
    checksums: pick(assets, /^SHA256SUMS\.txt$/i),
    platforms: {
      windows: {
        portable: pick(desktopAssets, /-portable\.exe$/i),
        nsis: pick(desktopAssets, /-setup\.exe$/i),
        msi: pick(desktopAssets, /\.msi$/i),
      },
      macos: { dmg: pick(desktopAssets, /\.dmg$/i) },
      linux,
    },
  };

  writeFileSync(OUT, JSON.stringify(data, null, 2) + "\n");
  console.log(`releases.json <- ${rel.tag_name} (${assets.length} assets)`);
} catch (err) {
  if (existsSync(FALLBACK) && !existsSync(OUT)) {
    writeFileSync(OUT, readFileSync(FALLBACK, "utf8"));
    console.log(`GitHub fetch failed (${err.message}); used committed fallback.`);
  } else {
    console.warn(
      `GitHub fetch failed (${err.message}); keeping the existing releases.json.`
    );
  }
}
