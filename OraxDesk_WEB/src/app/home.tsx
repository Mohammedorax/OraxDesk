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

export function Home({ lang }: { lang: Lang }) {
  return (
    <LangProvider lang={lang}>
      <a href="#main-content" className="sr-only z-50 bg-gallery-white p-3 text-ink focus:not-sr-only focus:fixed focus:inset-s-4 focus:top-3">
        {content[lang].skipToContent}
      </a>
      <SiteHeader />
      <main id="main-content" tabIndex={-1} className="flex-1 scroll-mt-[100px]">
        <Hero />
        <Highlights />
        <AIFeature />
        <Comparison />
        <DownloadSection />
        <PricingSection />
      </main>
      <SiteFooter />
    </LangProvider>
  );
}
