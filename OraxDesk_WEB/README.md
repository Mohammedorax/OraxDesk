# OraxDesk website

The marketing / download site, published from this folder as a fully static
Next.js export at **https://mohammedorax.github.io/OraxDesk/**.

## Commands (run inside `OraxDesk_WEB/`)

| Command | What it does |
| --- | --- |
| `bun install --frozen-lockfile` | install the versions checked by CI |
| `bun run dev` | dev server on `:3000` |
| `bun run build` | bake the latest release data, then `next build` → `out/` |
| `bun run images` | regenerate `public/screens/` from the committed masters |
| `bun run fonts` | regenerate `public/fonts/` WOFF2 subsets from the app's OTFs |
| `bun run lint` | ESLint |

## How the pieces fit

The lockfile pins the versions used for the static export. The overrides in
`package.json` keep the CSS and browser-data build dependencies on patched releases.

- **Static export** — `next.config.ts` sets `output: "export"`,
  `basePath: "/OraxDesk"`, `assetPrefix`, `trailingSlash` and
  `images.unoptimized`. There is no server: everything in `out/` is served
  as-is by GitHub Pages.
- **Release data** — `fetch-release.mjs` (runs at the start of every build)
  fetches the latest release from the GitHub API and bakes it into
  `src/lib/tajarib/releases.json`; download buttons deep-link to
  `releases/download/<tag>/<asset>`. This keeps downloads tied to the version
  shown on the page, including when a build uses cached release data.
  Platforms that lack assets in that release link to the releases page.
  `releases.fallback.json` keeps offline builds working. A release with
  fewer assets than the currently baked one never replaces it.
- **Asset paths under basePath** — Next 16 does not apply `basePath`
  uniformly, so each case is handled where it differs:
  - `next/image` srcs (unoptimized) → prefixed by hand via
    `NEXT_PUBLIC_BASE_PATH` (see `src/lib/tajarib/content.ts`);
  - OG/Twitter metadata images → left relative; basePath is added
    automatically by the metadata resolver;
  - `@font-face` `url()` in `globals.css` → prefixed by hand; plain CSS
    never receives the asset prefix.
- **Screenshots** — full-resolution masters live in `../docs/images/screens/`;
  `bun run images` regenerates WebP / AVIF / PNG variants (1600 / 1280 /
  1024) into `public/screens/`.
- **Fonts** — SA Hazm TTFs live in `fonts-src/` (the same files ship with the
  app in `../ui/public/fonts/`); `bun run fonts` subsets them into one compact
  WOFF2 face per weight in `public/fonts/`. `globals.css` declares the exact
  codepoints the typeface carries, so a Latin-only page does not download it.

## Deployment

The website job in `.github/workflows/ci.yml` installs from the lockfile,
lints and builds the static export. Publish `out/` to GitHub Pages under
`/OraxDesk` to make that export available publicly.
