import type { Metadata, Viewport } from "next";
import type { ReactNode } from "react";
import type { Lang } from "@/lib/tajarib/content";
import "./globals.css";

const siteUrl = "https://mohammedorax.github.io/OraxDesk/";
const languageUrls = { ar: siteUrl, en: siteUrl + "en/" };

export function siteMetadata(lang: Lang): Metadata {
  const title = lang === "ar" ? "OraxDesk — كل أجهزتك في نافذة واحدة" : "OraxDesk — All your devices in one window";
  const description = lang === "ar"
    ? "إدارة الأجهزة البعيدة عبر VNC وRDP وSSH من نافذة واحدة. تعرّف على أوراكس ديسك ونزّل الحزم المتاحة."
    : "Manage remote devices over VNC, RDP and SSH from one window. Explore OraxDesk and download the available packages.";
  const url = languageUrls[lang];
  const image = new URL("screens/133-library-dark.webp", siteUrl).href;

  return {
    metadataBase: new URL(siteUrl),
    title,
    description,
    alternates: { canonical: url, languages: { ...languageUrls, "x-default": siteUrl } },
    icons: { icon: new URL("oraxdesk.svg", siteUrl).href },
    openGraph: {
      title, description, type: "website", url, siteName: "OraxDesk",
      locale: lang === "ar" ? "ar_SA" : "en_US",
      images: [{ url: image, width: 1600, height: 1000, alt: title }],
    },
    twitter: { card: "summary_large_image", title, description, images: [image] },
  };
}

export const viewport: Viewport = {
  themeColor: [
    { media: "(prefers-color-scheme: light)", color: "#ffffff" },
    { media: "(prefers-color-scheme: dark)", color: "#000000" },
  ],
};

export function SiteDocument({ children, lang }: { children: ReactNode; lang: Lang }) {
  return (
    <html lang={lang} dir={lang === "ar" ? "rtl" : "ltr"} suppressHydrationWarning>
      <body className="antialiased">
        {/* Follow the system color scheme before first paint — and keep
            following it live (no manual override, no flash). */}
        <script
          dangerouslySetInnerHTML={{
            __html: `(function(){try{var m=window.matchMedia("(prefers-color-scheme: dark)");var f=function(){document.documentElement.classList.toggle("dark",m.matches)};f();if(m.addEventListener)m.addEventListener("change",f);else if(m.addListener)m.addListener(f);}catch(e){}})();`,
          }}
        />
        {children}
      </body>
    </html>
  );
}
