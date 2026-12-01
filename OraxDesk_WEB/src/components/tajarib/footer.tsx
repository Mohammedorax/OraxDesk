"use client";

import { LanguageLink, useLang } from "./lang";
import { BrandMark } from "./shared";

export function SiteFooter() {
  const { t } = useLang();
  const linkStyle = "t-compact inline-flex min-h-11 items-center text-slate hover:text-ink hover:underline";

  return (
    <footer id="support" tabIndex={-1} className="mt-auto scroll-mt-[100px] border-t border-hairline-silver bg-studio-mist">
      <div className="mx-auto flex w-full max-w-[1100px] flex-wrap items-center justify-between gap-x-6 gap-y-2 px-6 py-5">
        <div className="flex items-center gap-2.5">
          <BrandMark />
          <span className="t-product-nav-title text-ink">{t.brand}</span>
        </div>
        <ul className="flex flex-wrap items-center gap-x-5">
          {t.footer.links.map((link) => (
            <li key={link.href}><a href={link.href} className={linkStyle}>{link.label}</a></li>
          ))}
          <li><a href="mailto:orax2004@gmail.com" className={linkStyle}>{t.footer.emailLabel}</a></li>
        </ul>
        <LanguageLink />
      </div>
    </footer>
  );
}
