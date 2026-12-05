"use client";

import { ChevronDown, Download, Monitor } from "lucide-react";
import { checksumHref, releaseNotesHref, supportDownloads, type Dict, type PlatformItem } from "@/lib/tajarib/content";
import { releases } from "@/lib/tajarib/releases";
import { useLang } from "./lang";
import { Section } from "./shared";

const installGuide = "https://github.com/Mohammedorax/OraxDesk/blob/main/docs/INSTALL.md";

function DownloadCard({ platform, copy }: { platform: PlatformItem; copy: Dict["download"] }) {
  const primary = platform.key === "windows";
  const preview = platform.preview && (
    <a
      href={platform.preview.href}
      className="t-body-small mt-3 inline-flex min-h-10 items-center gap-1 rounded-sm font-medium text-apple-blue underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-apple-blue"
    >
      {copy.previewLabel} <bdi>{platform.preview.version}</bdi>
    </a>
  );
  return (
    <article className={`rounded-2xl border border-hairline-silver p-5 sm:p-7 ${primary ? "site-glass-download" : "bg-gallery-white"}`}>
      <div className="flex items-center gap-3">
        {primary && (
          <span className="grid size-11 shrink-0 place-items-center rounded-xl border border-hairline-silver bg-gallery-white/60 text-apple-blue">
            <Monitor className="size-5" aria-hidden="true" />
          </span>
        )}
        <div>
          <h3 className="t-product-kicker text-ink">{platform.label}</h3>
          {platform.note !== platform.label && <p className="t-compact mt-1 text-slate"><bdi>{platform.note}</bdi></p>}
        </div>
      </div>
      {!primary && preview}
      {platform.assets.length > 0 ? (
        <div className="mt-4 flex flex-wrap gap-2">
          {platform.assets.map((asset, index) => (
            <a
              key={asset.href}
              href={asset.href}
              className={index === 0
                ? "t-compact inline-flex min-h-11 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-apple-blue items-center gap-2 rounded-full bg-pricing-blue px-4 text-white hover:bg-[var(--cta-blue-hover)]"
                : "t-compact inline-flex min-h-11 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-apple-blue items-center rounded-full border border-hairline-silver px-4 text-ink hover:border-ink"}
            >
              {index === 0 && <Download className="size-4" aria-hidden="true" />}
              <bdi>{asset.label}</bdi>
            </a>
          ))}
        </div>
      ) : (
        <p className="t-body-small mt-3 text-slate">{copy.missingNote}</p>
      )}
      {primary && preview}
      <p className="t-body-small mt-4 text-slate">{platform.installNote}</p>
    </article>
  );
}

export function DownloadSection() {
  const { t } = useLang();
  const [windows, ...other] = t.download.platforms;

  return (
    <Section id="download" tone="mist">
      <div className="mx-auto w-full max-w-[800px] px-6">
        <h2 className="t-feature-heading text-center text-ink">{t.download.title}</h2>
        <p className="t-feature-copy mx-auto mt-3 max-w-xl text-center text-slate">{t.download.sub}</p>

        <div className="mt-8">
          <DownloadCard platform={windows} copy={t.download} />
        </div>
        <details className="group mt-3 rounded-2xl border border-hairline-silver bg-gallery-white">
          <summary className="flex min-h-12 cursor-pointer list-none items-center justify-between gap-4 rounded-2xl px-5 text-sm font-medium text-ink hover:bg-ink/5 [&::-webkit-details-marker]:hidden">
            {t.download.otherLabel}
            <ChevronDown className="size-4 shrink-0 transition-transform group-open:rotate-180 motion-reduce:transition-none" aria-hidden="true" />
          </summary>
          <div className="grid gap-3 px-3 pb-3 sm:grid-cols-2">
            {other.map((platform) => <DownloadCard key={platform.key} platform={platform} copy={t.download} />)}
          </div>
        </details>

        {supportDownloads.length > 0 && (
          <aside className="mt-5 rounded-2xl border border-hairline-silver bg-gallery-white px-5 py-4">
            <h3 className="font-semibold text-ink">{t.download.supportTitle}</h3>
            <p className="t-body-small mt-1 text-slate">{t.download.supportCopy}</p>
            <div className="mt-2 flex flex-wrap gap-x-5 gap-y-1">
              {supportDownloads.map(({ href, label }) => (
                <a key={label} href={href} className="inline-flex min-h-11 items-center gap-2 rounded-sm text-sm text-apple-blue underline">
                  <Download className="size-4" aria-hidden="true" /><bdi>{label}</bdi>
                </a>
              ))}
            </div>
          </aside>
        )}

        <div className="mt-5 flex flex-wrap gap-x-5 gap-y-2 text-sm">
          <a href={releaseNotesHref} className="text-apple-blue underline">{t.download.releaseNotes}</a>
          <a href={releases.page} className="text-apple-blue underline">{t.download.pageLabel}</a>
          <a href={installGuide} className="text-apple-blue underline">{t.download.installGuide}</a>
          {checksumHref && <a href={checksumHref} className="text-apple-blue underline">{t.download.checksumLabel}</a>}
        </div>
        <p className="t-compact mt-2 text-slate">{t.download.verifyNote}</p>

        <div className="mt-10 border-t border-hairline-silver pt-7">
          <h3 className="text-lg font-semibold text-ink">{t.quickStart.title}</h3>
          <ol className="mt-4 grid gap-5 sm:grid-cols-3">
            {t.quickStart.steps.map((step) => (
              <li key={step.title}>
                <h4 className="text-sm font-semibold text-ink">{step.title}</h4>
                <p className="t-body-small mt-1 text-slate">{step.copy}</p>
              </li>
            ))}
          </ol>
        </div>
      </div>
    </Section>
  );
}
