import assert from "node:assert/strict";
import test from "node:test";
import { releaseDownloads, verifyReleasePage } from "./verify-cloudflare-site.mjs";

const data = { tag: "1.3.6", platforms: {
  windows: { nsis: { name: "OraxDesk_1.3.6_x64-setup.exe" }, msi: { name: "OraxDesk_1.3.6_x64_en-US.msi" } },
  macos: { dmg: { name: "OraxDesk_1.3.6_universal.dmg" } },
  linux: { deb: { name: "OraxDesk_1.3.6_amd64.deb" }, rpm: { name: "OraxDesk-1.3.6-1.x86_64.rpm" }, appImage: { name: "OraxDesk_1.3.6_amd64.AppImage" } },
} };
const urls = releaseDownloads(data, "1.3.6");
const page = label => urls.map((u, i) => `<a href="${u}"><svg></svg>${i ? "package" : label}</a>`).join("");

test("Arabic and English pages expose all installers and a direct primary EXE", () => {
  for (const label of ["تنزيل الآن", "Download now"]) assert.equal(verifyReleasePage(page(label), data, "1.3.6"), 6);
});
test("a landing-page primary button fails even when another EXE link exists", () => {
  const html = `<a href="https://github.com/Mohammedorax/OraxDesk/releases/latest">Download now</a>${page("Windows EXE")}`;
  assert.throws(() => verifyReleasePage(html, data, "1.3.6"), /directly/);
});
test("missing macOS or Linux packages cannot pass the site check", () => {
  for (const url of urls.slice(2)) assert.throws(() => verifyReleasePage(page("Download now").replace(url, "#missing"), data, "1.3.6"), /Missing installer/);
});
test("an extra stale stable link fails while an explicitly labelled preview is allowed", () => {
  const prefix = "https://github.com/Mohammedorax/OraxDesk/releases/download/";
  assert.throws(() => verifyReleasePage(`${page("Download now")}<a href="${prefix}1.3.4/old.exe">old</a>`, data, "1.3.6"), /older release/);
  assert.equal(verifyReleasePage(`${page("Download now")}<a href="${prefix}preview-1.3.7/new.exe">preview</a>`, data, "1.3.6"), 6);
});
test("metadata cannot silently move to another release or omit an installer", () => {
  assert.throws(() => releaseDownloads(data, "1.3.7"), /selected release/);
  const missing = structuredClone(data); missing.platforms.windows.msi = null;
  assert.throws(() => releaseDownloads(missing, "1.3.6"), /six desktop installers/);
});

test("1.4.0 keeps verified 1.3.6 packages only for macOS and Linux", () => {
  const mixed = structuredClone(data);
  mixed.otherTag = mixed.tag;
  mixed.tag = "1.4.0";
  for (const file of Object.values(mixed.platforms.windows)) file.name = file.name.replace("1.3.6", "1.4.0");
  const links = releaseDownloads(mixed, mixed.tag);
  assert.deepEqual(links.slice(2), urls.slice(2));
  assert.ok(links.slice(0, 2).every(link => link.includes("/1.4.0/")));
  const html = links.map((link, i) => '<a href="' + link + '">' + (i ? 'package' : 'Download now') + '</a>').join("");
  assert.equal(verifyReleasePage(html, mixed, mixed.tag), 6);
  assert.throws(() => verifyReleasePage(html + '<a href="' + urls[0] + '">old</a>', mixed, mixed.tag));
});
