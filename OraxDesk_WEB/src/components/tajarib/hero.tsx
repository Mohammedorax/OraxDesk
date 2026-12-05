"use client";

import { windowsSetupHref } from "@/lib/tajarib/content";
import { useLang } from "./lang";
import { BluePill, TextLink, Screenshot } from "./shared";

export function Hero() {
  const { t } = useLang();

  return (
    <section id="top" tabIndex={-1} className="scroll-mt-[100px] bg-gallery-white">
      <div className="mx-auto w-full max-w-[1200px] px-6 pt-12 text-center">
        <h1 className="t-hero-display anim-rise mx-auto max-w-[900px] text-balance text-ink [animation-delay:100ms]">
          {t.hero.titleLines[0]}
          <span className="mt-1 block text-apple-blue">{t.hero.titleLines[1]}</span>
        </h1>

        <p className="t-feature-copy anim-rise mx-auto mt-5 max-w-[620px] text-pretty text-slate [animation-delay:200ms]">
          {t.hero.sub}
        </p>

        <div className="anim-rise mt-7 flex flex-wrap items-center justify-center gap-x-6 gap-y-4 [animation-delay:300ms]">
          <BluePill href={windowsSetupHref ?? "#download"} className="min-h-11 gap-2">
            {t.hero.cta}
            {windowsSetupHref && <bdi className="text-xs text-white/90">Windows · .exe</bdi>}
          </BluePill>
          {windowsSetupHref && <TextLink href="#download">{t.hero.more}</TextLink>}
        </div>
      </div>

      <div className="mx-auto mt-10 grid max-w-[880px] gap-3 px-6 text-start sm:grid-cols-2">
        {t.useCases.map((item) => (
          <div key={item.title} className="rounded-2xl border border-hairline-silver bg-studio-mist/45 px-5 py-4">
            <h2 className="font-semibold text-ink">{item.title}</h2>
            <p className="t-body-small mt-1 text-slate">{item.copy}</p>
          </div>
        ))}
      </div>

      {/* Hero product stage — no containing card */}
      <div className="anim-rise mx-auto mt-12 w-full max-w-[1020px] px-6 pb-16 [animation-delay:500ms]">
        <Screenshot
          light={t.hero.img}
          dark={t.hero.imgDark}
          alt={t.hero.alt}
          eager
          sizes="(max-width: 1020px) calc(100vw - 48px), 972px"
          className="w-full rounded-[28px] border border-hairline-silver"
        />
        <p className="t-compact mt-2 text-center text-slate">{t.previewLabel}</p>
      </div>
    </section>
  );
}
