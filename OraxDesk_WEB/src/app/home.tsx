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
import { BluePill, Section, TextLink } from "@/components/tajarib/shared";
import Image from "next/image";

const previewHref = "https://github.com/Mohammedorax/OraxDesk/releases/tag/v1.4.0-rc.2";
const previewCopy = {
  ar: {
    link: "استكشف معاينة ويندوز",
    title: "رقم جهازك وجلساتك في مكان واحد",
    description: "انقر على رقم جهازك لنسخه، واتصل بأحد أجهزتك المفضلة مباشرة من لوحة التحكم. راجع الجلسات الأخيرة وتابع الجلسات النشطة من الشريط الجانبي.",
    caution: "هذه معاينة اختيارية للتثبيت اليدوي. ملف تثبيت ويندوز غير موقّع رقميًا، وقد يظهر الناشر على أنه غير معروف.",
    action: "عرض ملفات المعاينة على GitHub",
    alt: "لوحة تحكم OraxDesk بالعربية تعرض رقم الجهاز والأجهزة المفضلة والجلسات الأخيرة.",
  },
  en: {
    link: "Explore the Windows preview",
    title: "Your device number and sessions in one place",
    description: "Click your device number to copy it, or connect to a favorite directly from the dashboard. Use the sidebar to review recent sessions or return to an active one.",
    caution: "This optional preview requires a manual download. The Windows installer is unsigned, so Windows may show an unknown publisher.",
    action: "View preview downloads on GitHub",
    alt: "OraxDesk dashboard showing the device number, favorite devices and recent sessions.",
  },
};

function WindowsPreview({ lang }: { lang: Lang }) {
  const copy = previewCopy[lang];
  const base = process.env.NEXT_PUBLIC_BASE_PATH ?? "";
  return (
    <Section id="windows-preview">
      <div className="mx-auto grid max-w-[1200px] items-center gap-9 px-6 lg:grid-cols-[minmax(0,2fr)_minmax(0,3fr)] lg:gap-12">
        <div className="text-start">
          <p className="t-compact font-semibold text-apple-blue">
            {lang === "ar" ? "نسخة تجريبية" : "Preview"} · <bdi dir="ltr">Windows 1.4.0 RC2</bdi>
          </p>
          <h2 className="t-feature-heading mt-3 text-balance text-ink">{copy.title}</h2>
          <p className="t-feature-copy mt-4 text-pretty text-slate">{copy.description}</p>
          <p className="t-body-small mt-5 border-s-2 border-hairline-silver ps-4 text-slate">{copy.caution}</p>
          <BluePill href={previewHref} className="mt-6 min-h-11 text-center">{copy.action}</BluePill>
        </div>
        <Image
          src={base + (lang === "ar" ? "/rc2-ar.png" : "/rc2-en.png")}
          alt={copy.alt}
          width={1600}
          height={900}
          unoptimized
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
          <TextLink href="#windows-preview" className="min-h-11 rounded-full bg-studio-mist px-5 py-2 text-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-apple-blue">
            <span>{previewCopy[lang].link} <bdi dir="ltr">1.4.0 RC2</bdi></span>
          </TextLink>
        </div>
        <Hero />
        <Highlights />
        <AIFeature />
        <Comparison />
        <WindowsPreview lang={lang} />
        <DownloadSection />
        <PricingSection />
      </main>
      <SiteFooter />
    </LangProvider>
  );
}
