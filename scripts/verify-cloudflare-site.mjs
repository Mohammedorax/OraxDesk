import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

const releaseRoot = "https://github.com/Mohammedorax/OraxDesk/releases/download/";

export function releaseDownloads(data, expectedTag) {
  assert.match(expectedTag, /^v?\d+\.\d+\.\d+$/);
  assert.equal(data.tag, expectedTag, "Generated downloads do not match the selected release");
  const p = data.platforms;
  const assets = [p?.windows?.nsis, p?.windows?.msi, p?.macos?.dmg,
    p?.linux?.deb, p?.linux?.rpm, p?.linux?.appImage];
  assert.ok(assets.every(a => typeof a?.name === "string" && a.name.length > 0),
    "The release must contain all six desktop installers");
  const other = data.otherTag ?? expectedTag;
  assert.ok(other === expectedTag || (expectedTag === "1.4.0" && other === "1.3.6"), "Unexpected platform release");
  return assets.map((a, index) => `${releaseRoot}${encodeURIComponent(index < 2 ? expectedTag : other)}/${encodeURIComponent(a.name)}`);
}

export function verifyReleasePage(html, data, expectedTag) {
  const expected = releaseDownloads(data, expectedTag);
  const anchors = [...html.matchAll(/<a\b[^>]*\bhref="([^"]+)"[^>]*>([\s\S]*?)<\/a>/g)]
    .map(m => ({ href: m[1].replaceAll("&amp;", "&"),
      label: m[2].replace(/<[^>]+>/g, " ").replace(/\s+/g, " ").trim() }));
  for (const url of expected) {
    assert.ok(anchors.some(a => a.href === url), `Missing installer link: ${url}`);
  }
  const primary = anchors.find(a => /تنزيل الآن|Download now/i.test(a.label));
  assert.equal(primary?.href, expected[0], "Download now must link directly to the Windows EXE");
  for (const a of anchors.filter(a => a.href.startsWith(releaseRoot))) {
    const tag = decodeURIComponent(a.href.slice(releaseRoot.length).split("/")[0]);
    if (/^v?\d+\.\d+\.\d+$/.test(tag)) {
      if (expected.slice(2).includes(a.href)) continue;
      assert.equal(tag, expectedTag, "A stable download still points to an older release");
    }
  }
  return expected.length;
}

export async function verifyLiveSite(baseUrl, data, expectedTag) {
  assert.equal(new URL(baseUrl).protocol, "https:");
  for (const route of ["/", "/en/"]) {
    const url = new URL(route, baseUrl);
    let lastError;
    for (let attempt = 0; attempt < 12; attempt++) {
      try {
        url.searchParams.set("release-check", `${expectedTag}-${Date.now()}`);
        const response = await fetch(url, {
          headers: { "Cache-Control": "no-cache" }, signal: AbortSignal.timeout(15_000),
        });
        assert.equal(response.status, 200, `${route} returned HTTP ${response.status}`);
        const count = verifyReleasePage(await response.text(), data, expectedTag);
        console.log(`Verified ${route}: ${expectedTag}, ${count} installer links, direct Windows EXE`);
        lastError = undefined;
        break;
      } catch (error) {
        lastError = error;
        if (attempt < 11) await delay(5_000);
      }
    }
    if (lastError) throw lastError;
  }
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  const [baseUrl, expectedTag, mode] = process.argv.slice(2);
  const data = JSON.parse(await readFile(new URL("../OraxDesk_WEB/src/lib/tajarib/releases.json", import.meta.url), "utf8"));
  releaseDownloads(data, expectedTag);
  if (mode === "--metadata-only") console.log(`Generated installer metadata matches ${expectedTag}`);
  else await verifyLiveSite(baseUrl, data, expectedTag);
}
