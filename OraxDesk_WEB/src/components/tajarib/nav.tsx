"use client";

import { Menu } from "lucide-react";
import { useEffect, useRef, useState, type MouseEvent } from "react";
import { LanguageLink, useLang } from "./lang";
import { BrandMark, BluePill } from "./shared";

function focusSection(event: MouseEvent<HTMLAnchorElement>, closeMenu: () => void) {
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const id = event.currentTarget.hash.slice(1);
  closeMenu();
  window.requestAnimationFrame(() => document.getElementById(id)?.focus({ preventScroll: true }));
}

export function SiteHeader() {
  const { t } = useLang();
  const header = useRef<HTMLElement>(null);
  const [active, setActive] = useState("#top");
  const mobileMenu = useRef<HTMLDetailsElement>(null);
  const mobileTrigger = useRef<HTMLElement>(null);

  useEffect(() => {
    const sections = Array.from(document.querySelectorAll<HTMLElement>("main > section[id], footer#support"));
    let frame = 0;

    function update() {
      frame = 0;
      const threshold = (header.current?.getBoundingClientRect().bottom ?? 0) + 24;
      let current = "#top";
      for (const section of sections) {
        if (section.getBoundingClientRect().top > threshold) break;
        current = `#${section.id}`;
      }
      const last = sections.at(-1);
      const atBottom = window.scrollY > 0 && document.documentElement.scrollHeight - window.innerHeight - window.scrollY <= 2;
      setActive(atBottom && last ? `#${last.id}` : current);
    }

    function schedule() {
      if (!frame) frame = window.requestAnimationFrame(update);
    }

    schedule();
    window.addEventListener("scroll", schedule, { passive: true });
    window.addEventListener("resize", schedule);
    window.addEventListener("hashchange", schedule);
    return () => {
      window.cancelAnimationFrame(frame);
      window.removeEventListener("scroll", schedule);
      window.removeEventListener("resize", schedule);
      window.removeEventListener("hashchange", schedule);
    };
  }, []);

  return (
    <header ref={header} className="sticky top-0 z-40 px-4 pt-4 pb-3 sm:px-6">
      <nav
        aria-label={t.navLabel}
        className="site-glass-nav glass-strong mx-auto flex h-14 w-full max-w-[1024px] items-center justify-between gap-3 rounded-full border border-hairline-silver/60 pe-2 ps-4 sm:pe-3"
      >
        <a
          href="#top"
          aria-label={t.brand}
          aria-current={active === "#top" ? "location" : undefined}
          className="flex shrink-0 items-center gap-2.5 rounded-lg focus-visible:outline-2 focus-visible:outline-apple-blue"
        >
          <BrandMark />
          <span className="t-global-nav hidden font-medium text-ink sm:inline">
            {t.brand}
          </span>
        </a>

        <ul className="hidden items-center gap-1 md:flex lg:gap-2">
          {t.nav.map((item) => (
            <li key={item.href}>
              <a
                href={item.href}
                aria-current={active === item.href ? "location" : undefined}
                className="site-glass-link t-global-nav inline-flex min-h-10 items-center rounded-full px-3 text-ink/80 hover:text-ink focus-visible:outline-2 focus-visible:outline-apple-blue"
              >
                {item.label}
              </a>
            </li>
          ))}
        </ul>

        <div className="flex items-center gap-1.5">
          <details
            ref={mobileMenu}
            className="md:hidden"
            onKeyDown={(event) => {
              if (event.key === "Escape" && mobileMenu.current?.open) {
                mobileMenu.current.open = false;
                mobileTrigger.current?.focus();
              }
            }}
          >
            <summary
              ref={mobileTrigger}
              aria-label={t.navLabel}
              title={t.navLabel}
              className="grid size-11 cursor-pointer list-none place-items-center rounded-full text-ink/70 hover:text-ink focus-visible:outline-2 focus-visible:outline-apple-blue [&::-webkit-details-marker]:hidden"
            >
              <Menu className="size-4" aria-hidden="true" />
            </summary>
            <ul className="absolute inset-x-4 top-full max-h-[calc(100dvh-6rem)] overflow-y-auto rounded-2xl border border-hairline-silver bg-gallery-white p-2 shadow-lg sm:inset-x-6">
              {t.nav.map((item) => (
                <li key={item.href}>
                  <a
                    href={item.href}
                    aria-current={active === item.href ? "location" : undefined}
                    className="site-glass-link t-global-nav block rounded-lg px-3 py-2 text-ink/80 focus-visible:outline-2 focus-visible:outline-apple-blue"
                    onClick={(event) => focusSection(event, () => {
                      if (mobileMenu.current) mobileMenu.current.open = false;
                    })}
                  >
                    {item.label}
                  </a>
                </li>
              ))}
            </ul>
          </details>
          <LanguageLink />
          <BluePill href="#download" className="inline-flex" current={active === "#download"}>
            {t.localNav.download}
          </BluePill>
        </div>
      </nav>
    </header>
  );
}
