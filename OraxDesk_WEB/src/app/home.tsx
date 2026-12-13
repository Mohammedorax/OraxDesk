import { LangProvider } from "@/components/tajarib/lang";
import { content, type Lang } from "@/lib/tajarib/content";
import { SiteHeader } from "@/components/tajarib/nav";
import { Hero } from "@/components/tajarib/hero";
import { Highlights } from "@/components/tajarib/highlights";
import { Comparison } from "@/components/tajarib/comparison";
import { AIFeature } from "@/components/tajarib/features";
import { DownloadSection } from "@/components/tajarib/pricing";
import { PricingSection } from "@/components/tajarib/plan";
import { SiteFooter } from "@/components/tajarib/footer";
import { BluePill, Section, TextLink, Screenshot } from "@/components/tajarib/shared";


import { releaseNotesHref } from "@/lib/tajarib/content";
const highlightsCopy = {
  ar: {
    link: "جديد OraxDesk",
    title: "رقم جهازك وجلساتك في مكان واحد",
    description: "انقر على رقم جهازك لنسخه، واتصل بأحد أجهزتك المفضلة مباشرة من لوحة التحكم. راجع الجلسات الأخيرة وتابع الجلسات النشطة من الشريط الجانبي.",
    caution: "اختر حزمة نظامك من قسم التنزيلات. عند الترقية من 1.3.6، ثبّت الحزمة يدويًا مرة واحدة.",
    action: "ملاحظات الإصدار على GitHub",
    alt: "بطاقات الأجهزة المحفوظة في OraxDesk مع خيارات الاتصال والتصفية.",
  },
  en: {
    link: "What’s new in OraxDesk",
    title: "Your device number and sessions in one place",
    description: "Click your device number to copy it, or connect to a favorite directly from the dashboard. Use the sidebar to review recent sessions or return to an active one.",
    caution: "Choose your platform below. Upgrading from 1.3.6 requires one manual installation.",
    action: "Release notes on GitHub",
    alt: "Saved devices in OraxDesk with connection and filter controls.",
  },
};

function DesktopHighlights({ lang }: { lang: Lang }) {
  const copy = highlightsCopy[lang];
  const base = process.env.NEXT_PUBLIC_BASE_PATH ?? "";
  return (
    <Section id="desktop-highlights">
      <div className="mx-auto grid max-w-[1200px] items-center gap-9 px-6 lg:grid-cols-[minmax(0,2fr)_minmax(0,3fr)] lg:gap-12">
        <div className="text-start">
          <p className="t-compact font-semibold text-apple-blue">
            {lang === "ar" ? "إصدار مستقر" : "Stable release"} · <bdi dir="ltr">OraxDesk {content[lang].whatsNew.version}</bdi>
          </p>
          <h2 className="t-feature-heading mt-3 text-balance text-ink">{copy.title}</h2>
          <p className="t-feature-copy mt-4 text-pretty text-slate">{copy.description}</p>
          <p className="t-body-small mt-5 border-s-2 border-hairline-silver ps-4 text-slate">{copy.caution}</p>
          <BluePill href={releaseNotesHref} className="mt-6 min-h-11 text-center">{copy.action}</BluePill>
        </div>
        <Screenshot
          light={base + "/screens/ui140/" + lang + "-grid-light.webp"}
          dark={base + "/screens/ui140/" + lang + "-grid-dark.webp"}
          alt={copy.alt}
          sizes="(max-width: 1024px) 95vw, 680px"
          className="h-auto w-full rounded-2xl border border-hairline-silver"
        />
      </div>
    </Section>
  );
}

export function Home({ lang }: { lang: Lang }) {
  return (
    <LangProvider lang={lang}>
      <a href="#main-content" className="sr-only z-50 bg-gallery-white p-3 text-ink focus:not-sr-only focus:fixed focus:inset-s-4 focus:top-3">
        {content[lang].skipToContent}
      </a>
      <SiteHeader />
      <main id="main-content" tabIndex={-1} className="flex-1 scroll-mt-[100px]">
        <div className="mx-auto mt-2 max-w-[1024px] px-4 text-center">
          <TextLink href="#desktop-highlights" className="min-h-11 rounded-full bg-studio-mist px-5 py-2 text-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-apple-blue">
            <span>{highlightsCopy[lang].link} <bdi dir="ltr">{content[lang].whatsNew.version}</bdi></span>
          </TextLink>
        </div>
        <Hero />
        <Highlights />
        <AIFeature />
        <Comparison />
        <DesktopHighlights lang={lang} />
        <DownloadSection />
        <PricingSection />
      </main>
      <SiteFooter />
    </LangProvider>
  );
}
