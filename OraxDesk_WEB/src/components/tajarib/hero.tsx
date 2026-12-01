"use client";

import { useLang } from "./lang";
import { BluePill, TextLink, Screenshot } from "./shared";

export function Hero() {
  const { t } = useLang();

  return (
    <section id="top" className="bg-gallery-white">
      <div className="mx-auto w-full max-w-[1200px] px-6 pt-12 text-center">
        {/* Product label + launch marker */}
        <p className="t-product-kicker anim-rise text-ink">
          {t.hero.kicker}
          <span className="t-compact ms-3 align-middle font-medium text-launch-orange">
            {t.hero.newLabel}
          </span>
        </p>

        {/* Display statement */}
        <h1 className="t-hero-display anim-rise mt-4 max-w-[900px] text-balance text-ink [animation-delay:100ms]">
          {t.hero.titleLines[0]}
          <br />
          {t.hero.titleLines[1]}
        </h1>

        <p className="t-feature-copy anim-rise mx-auto mt-5 max-w-[620px] text-pretty text-slate [animation-delay:200ms]">
          {t.hero.sub}
        </p>

        <div className="anim-rise mt-7 flex flex-wrap items-center justify-center gap-x-6 gap-y-4 [animation-delay:300ms]">
          <BluePill href="#download">{t.hero.cta}</BluePill>
          <TextLink href="#highlights">{t.hero.more}</TextLink>
        </div>

        <p className="t-body-small anim-rise mt-4 text-slate [animation-delay:400ms]">
          {t.hero.avail}
        </p>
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
