import { releases } from "./releases";

export type Lang = "ar" | "en";

export interface Slide {
  img: string;
  imgDark?: string;
  alt: string;
  title: string;
  copy: string;
}

export interface LinkItem {
  label: string;
  href: string;
}

/** One honest capability card — every claim traced to README.md. */
export interface Fact {
  title: string;
  copy: string;
}

/** A platform download row with assets from the release used for this build. */
export interface PlatformItem {
  key: "windows" | "macos" | "linux";
  label: string;
  note: string;
  installNote: string;
  preview?: { version: string; href: string };
  assets: { label: string; href: string }[];
}

export interface Dict {
  brand: string;
  langSwitch: string;
  skipToContent: string;
  previewLabel: string;
  useCases: [Fact, Fact];
  installation: { title: string; steps: Fact[] };
  whatsNew: { title: string; version: string; items: string[] };
  navLabel: string;
  nav: LinkItem[];
  localNav: {
    download: string;
  };
  hero: {
    titleLines: [string, string];
    sub: string;
    cta: string;
    more: string;
    img: string;
    imgDark?: string;
    alt: string;
  };
  highlights: {
    title: string;
    link: string;
    slides: Slide[];
    pause: string;
    play: string;
    goTo: string;
  };
  ai: {
    kicker: string;
    statement: string;
    copy: string;
    link: string;
    img: string;
    imgDark?: string;
    alt: string;
  };
  facts: {
    kicker: string;
    title: string;
    sub: string;
    cards: Fact[];
  };
  download: {
    kicker: string;
    title: string;
    sub: string;
    otherLabel: string;
    missingNote: string;
    previewLabel: string;
    pageLabel: string;
    sourceLabel: string;
    installGuide: string;
    verifyNote: string;
    checksumLabel: string;
    releaseNotes: string;
    platforms: PlatformItem[];
  };
  pricing: {
    title: string;
    price: string;
    summary: string;
    comparison: string;
    columns: [string, string, string, string];
    rows: [string, string, string, string][];
  };
  footer: { emailLabel: string; links: LinkItem[] };
}

/* ------------------------------------------------------------------ */
/* Shared honest strings, built from the baked release data.           */
/* ------------------------------------------------------------------ */

const RELEASE_VERSION = releases.version.replace(/^(\d+\.\d+)\.0$/, "$1");

/* Public assets are served under the Pages project path. next/image with
   unoptimized:true does not add basePath to raw src strings, so the site
   prefixes them itself — NEXT_PUBLIC_BASE_PATH is inlined at build time
   from next.config.ts. */
const BASE = process.env.NEXT_PUBLIC_BASE_PATH ?? "";

const WEBP = {
  networkLight: `${BASE}/screens/133-network-light.webp`,
  networkDark: `${BASE}/screens/133-network-dark.webp`,
  keyboardLight: `${BASE}/screens/133-keyboard-light.webp`,
  keyboardDark: `${BASE}/screens/133-keyboard-dark.webp`,
  approvalLight: `${BASE}/screens/133-approval-light.webp`,
  approvalDark: `${BASE}/screens/133-approval-dark.webp`,
  libLight: `${BASE}/screens/134-library-grid-light.webp`,
  libDark: `${BASE}/screens/134-library-grid-dark.webp`,
  libListLight: `${BASE}/screens/134-library-list-light.webp`,
  libListDark: `${BASE}/screens/134-library-list-dark.webp`,
  aiLight: `${BASE}/screens/133-ai-light.webp`,
  aiDark: `${BASE}/screens/133-ai-dark.webp`,
};

/** GitHub deep links for the assets that exist; the releases page otherwise. */
type AssetEntry = { name: string } | null;

function releaseAssetUrl(name: string, tag = releases.tag): string {
  return `https://github.com/Mohammedorax/OraxDesk/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(name)}`;
}

function assetLinks(
  plat: Record<string, AssetEntry>,
  names: { key: string; label: string }[],
  tag = releases.tag,
): { label: string; href: string }[] {
  const links: { label: string; href: string }[] = [];
  for (const n of names) {
    const asset = plat[n.key];
    if (asset?.name) {
      links.push({
        label: n.label,
        href: releaseAssetUrl(asset.name, tag),
      });
    }
  }
  return links;
}

export const checksumHref = releases.checksums
  ? releaseAssetUrl(releases.checksums.name)
  : undefined;

export const releaseNotesHref = `https://github.com/Mohammedorax/OraxDesk/releases/tag/${encodeURIComponent(releases.tag)}`;

const windowsSetup = releases.platforms.windows.nsis;
export const windowsSetupHref = windowsSetup ? releaseAssetUrl(windowsSetup.name) : undefined;

const windowsAssets = assetLinks(releases.platforms.windows, [
  { key: "nsis", label: "Windows · Setup (exe)" },
  { key: "msi", label: "Windows · MSI" },
  { key: "portable", label: "Windows · portable exe" },
]);
const macosAssets = assetLinks(releases.platforms.macos, [
  { key: "dmg", label: "macOS · dmg (universal)" },
]);
function previewLink(preview: { version: string; tag: string } | null | undefined) {
  if (!preview) return undefined;
  return {
    version: preview.version,
    href: new URL(`tag/${encodeURIComponent(preview.tag)}`, releases.page).href,
  };
}

const linuxPreview = releases.linuxPreview;
const linuxAssets = assetLinks(linuxPreview?.packages ?? releases.platforms.linux, [
  { key: "deb", label: "Linux · deb" },
  { key: "rpm", label: "Linux · rpm" },
  { key: "appImage", label: "Linux · AppImage" },
], linuxPreview?.tag);

const ar: Dict = {
  brand: "أوراكس ديسك",
  skipToContent: "انتقل إلى المحتوى",
  previewLabel: "واجهة أوراكس ديسك 1.3.4 ببيانات عرض",
  whatsNew: {
    title: "ما الجديد؟",
    version: "1.3.4",
    items: [
      "اضغط Alt لإظهار شريط القوائم في ويندوز أو إخفائه.",
      "تظهر آخر لقطة محفوظة للأجهزة في عرض الشبكة والقائمة، ويحفظ التطبيق اختيار العرض عند إعادة الفتح.",
      "انسخ رقم الجهاز من المكتبة أو «الأخيرة»، وغيّر الاسم أو احفظ الجهاز من قائمة خياراته.",
      "تحقّق من جاهزية الجهاز قبل الاتصال، وانسخ الملفات المستلمة من التطبيق للصقها حيث تريد.",
    ],
  },
  installation: {
    title: "دليل التثبيت المختصر",
    steps: [
      { title: "Windows", copy: "افتح ‎EXE‎ واتبع خطوات التثبيت. اختر ‎MSI‎ إذا كنت تدير التثبيت مركزيًا." },
      { title: "macOS", copy: "افتح ‎DMG‎ واسحب OraxDesk إلى «التطبيقات». الحزمة تدعم Intel وApple Silicon." },
      { title: "Linux", copy: "ثبّت ‎DEB‎ على ديبيان وأوبونتو أو ‎RPM‎ على فيدورا، أو امنح ‎AppImage‎ إذن التنفيذ وافتحه." },
    ],
  },
  langSwitch: "التبديل إلى الإنجليزية",
  navLabel: "أقسام الموقع",
  nav: [
    { label: "المزايا", href: "#highlights" },
    { label: "المساعد الذكي", href: "#ai" },
    { label: "تحت الغطاء", href: "#facts" },
    { label: "الأسعار", href: "#pricing" },
    { label: "الدعم", href: "#support" },
  ],
  localNav: {
    download: "تنزيل",
  },
  hero: {
    titleLines: ["اتصـل بأجهزتك", "من مكانٍ واحد"],
    sub: "ابحث عن أجهزتك المحفوظة أو اتصل برقم الجهاز. افتح جلسات VNC وRDP وSSH في مكتبة واحدة، من دون حساب.",
    cta: "تنزيل الآن",
    more: "خيارات التنزيل",
    img: WEBP.libLight,
    imgDark: WEBP.libDark,
    alt: "شبكة الأجهزة المحفوظة في أوراكس ديسك، مع زر نسخ رقم محطة الدعم",
  },
  useCases: [
    { title: "ساعد مستخدمًا برقم جهازه", copy: "أرسل رابط حزمة الاستقبال، ثم اتصل برقم الجهاز وانتظر موافقة صاحبه." },
    { title: "أدر خوادمك من مكتبة واحدة", copy: "اجمع أجهزة ويندوز عبر RDP، وأسطح المكتب عبر VNC، والخوادم عبر SSH." },
  ],
  highlights: {
    title: "أبرز المزايا",
    link: "استكشف المزيد",
    slides: [
      {
        img: WEBP.libListLight,
        imgDark: WEBP.libListDark,
        alt: "عرض الأجهزة في قائمة، مع زر نسخ رقم محطة الدعم وإشعار يؤكد النسخ",
        title: "كل المضيفين في شاشة واحدة",
        copy: "اعرض أجهزتك في شبكة أو قائمة، وانسخ رقم الجهاز من صفه أو بطاقته.",
      },
      {
        img: WEBP.approvalLight,
        imgDark: WEBP.approvalDark,
        alt: "طلب اتصال يعرض الصلاحيات وزر قبول أخضر وزر رفض أحمر",
        title: "موافقة واضحة قبل بدء الدعم",
        copy: "راجع صلاحيات التحكم والحافظة ونقل الملفات، ثم اقبل الطلب أو ارفضه.",
      },
      {
        img: WEBP.keyboardLight,
        imgDark: WEBP.keyboardDark,
        alt: "لوحة المفاتيح الذكية داخل جلسة الدعم",
        title: "أرسل اختصاراتك بسهولة",
        copy: "اختر مفاتيح التعديل ثم أرسل الاختصار إلى الجهاز البعيد من اللوحة الذكية.",
      },
      {
        img: WEBP.networkLight,
        imgDark: WEBP.networkDark,
        alt: "إعدادات الشبكة وفيها خيار إيقاظ ثم اتصال",
        title: "إيقاظ الأجهزة المهيّأة",
        copy: "فعّل «إيقاظ ثم اتصال» لإرسال حزمة Wake-on-LAN قبل الاتصال بجهاز محفوظ يدعم الإيقاظ.",
      },
    ],
    pause: "إيقاف التمرير التلقائي",
    play: "تشغيل التمرير التلقائي",
    goTo: "الانتقال إلى الشريحة",
  },
  ai: {
    kicker: "مستوى التحكم للوكلاء",
    statement: "دَع الوكيل يقود نفس الجهاز الذي تقودَه أنت.",
    copy: "أوراكس ديسك يصل وكلاء مثل Claude Code وOpenCode بجلساتك عبر VNC وRDP وSSH — بلا تثبيت أي شيء على الجهاز البعيد. النظر والتقاط مجانيان، أما فتح جهاز أو تنفيذ أمر فلا يحدثان إلا بموافقتك، ويمكنك سحب العجلة من الوكيل بنقرة واحدة في أي لحظة.",
    link: "اعرف أكثر عن الطبقة",
    img: WEBP.aiLight,
    imgDark: WEBP.aiDark,
    alt: "لوحة وكلاء الذكاء الاصطناعي في أوراكس ديسك بالوضع الداكن: الموافقات والأجهزة المصرّح بها",
  },
  facts: {
    kicker: "تحت الغطاء",
    title: "بُني ليعمل بلا مفاجآت.",
    sub: "ثلاثة أنوية بروتوكول مكتوبة هنا من الصفر — ليست أغلفة حول مكتبات الغير.",
    cards: [
      {
        title: "أنوية بروتوكول أصيلة",
        copy: "VNC ‏(RFB 3.3–3.8 مع كل الترميزات الشائعة وVeNCrypt وRA2)، وRDP بنظام NLA، وSSH بمحطة تنجو من الانقطاع وSFTP — مقابل خوادم حقيقية: x11vnc وTigerVNC وQEMU وRealVNC ومشاركة شاشة macOS.",
      },
      {
        title: "كلمات السر في خزنة نظامك",
        copy: "الأسرار تعيش في Keychain وCredential Manager وSecret Service — لا في قاعدة بيانات بجوار الملفات الشخصية، مع اختبار يضمن ألا يُكتب شيء حسّاس فيها.",
      },
      {
        title: "فكّ ترميز في Rust ورسم عبر WebGL2",
        copy: "الإطارات الكاملة لا تعبر حدود العملية، وH.264 يُفكّك بتسريع عتادي حيث تتيح الواجهة — فتبقى الحركة سلسة والذاكرة هادئة.",
      },
      {
        title: "جلسات متعددة في نافذة واحدة",
        copy: "كل جلسة تبويب، وكل تبويب ينقسم ألواحًا يحمل كلًّا منها جهازًا وبروتوكولًا مختلفًا: سطح Windows عبر RDP بجوار سطر أوامر SSH أمرٌ عادي هنا.",
      },
      {
        title: "الصورة تعود إن قُطعت",
        copy: "الجلسة التي تنقطع تعود من تلقاء نفسها وتخبرك بما حدث، وعجلة التمرير واللوحة الملموسة تتصرفان على البعيد كما تتصرفان على جهازك.",
      },
      {
        title: "بلا حساب ولا تتبّع",
        copy: "لا حساب، ولا قياسات استخدام، ولا شريحة مدفوعة تحجز ميزة. المشروع حر ومفتوح المصدر تحت MIT أو Apache-2.0.",
      },
    ],
  },
  download: {
    kicker: "التنزيل",
    title: "احصل على أوراكس ديسك.",
    sub: `إصدار ويندوز المستقر ${RELEASE_VERSION}. اختر «أنظمة أخرى» لتنزيل حزمة نظامك.`,
    otherLabel: "أنظمة أخرى",
    previewLabel: "معاينة تجريبية",
    missingNote: "لا توجد حزمة عامة لهذا النظام في هذا الإصدار.",
    pageLabel: "صفحة الإصدارات",
    sourceLabel: "المصدر (ZIP)",
    installGuide: "دليل التثبيت الكامل",
    verifyNote: "تجد تفاصيل التوقيع والتوثيق في ملاحظات الإصدار.",
    checksumLabel: "ملف التحقق SHA‑256",
    releaseNotes: "ملاحظات آخر إصدار",
    platforms: [
      {
        key: "windows",
        label: "Windows",
        note: "Windows 10 أو 11 · ‏x64",
        installNote: "قد يعرض ويندوز تنبيهًا عن الناشر. راجع ملاحظات الإصدار للتأكد من حالة التوقيع.",
        preview: previewLink(releases.windowsPreview),
        assets: windowsAssets,
      },
      {
        key: "macos",
        label: "macOS",
        note: "Intel · Apple Silicon",
        installNote: "راجع إرشادات فتح التطبيق إذا ظهر تنبيه macOS.",
        assets: macosAssets,
      },
      {
        key: "linux",
        label: "Linux",
        note: linuxPreview ? "Ubuntu 24.04 ‏x64 أو توزيعة متوافقة" : "‏deb · rpm · AppImage",
        installNote: "حزم x64 لأوبونتو 24.04 أو توزيعة بمكتبات نظام متوافقة.",
        preview: previewLink(linuxPreview),
        assets: linuxAssets,
      },
    ],
  },
  pricing: {
    title: "الأسعار",
    price: "مجاني",
    summary: "استخدم التطبيق بلا اشتراك، واطّلع على مصدره بترخيص MIT أو Apache 2.0.",
    comparison: "مقارنة مع نوعين شائعين من البدائل",
    columns: ["الميزة", "أوراكس ديسك", "أداة لبروتوكول واحد", "خدمة مرتبطة بحساب"],
    rows: [
      ["الاتصال", "VNC · RDP · SSH", "بروتوكول واحد", "حسب الخدمة"],
      ["الحساب", "غير مطلوب", "حسب الأداة", "مطلوب"],
      ["السعر", "مجاني", "حسب الأداة", "حسب الخطة"],
    ],
  },
  footer: {
    emailLabel: "تواصل معنا",
    links: [
      { label: "المصدر على GitHub", href: "https://github.com/Mohammedorax/OraxDesk" },
      { label: "الإبلاغ عن مشكلة", href: "https://github.com/Mohammedorax/OraxDesk/issues" },
    ],
  },
};

const en: Dict = {
  brand: "OraxDesk",
  skipToContent: "Skip to content",
  previewLabel: "OraxDesk 1.3.4 shown with demo data",
  whatsNew: {
    title: "What’s new?",
    version: "1.3.4",
    items: [
      "Press Alt to show or hide the menu bar on Windows.",
      "See the last saved session snapshot in grid and list views. Your view choice is remembered across launches.",
      "Copy device numbers from the library or Recents, and rename or save devices from their options menu.",
      "Check whether a device is ready before connecting, and copy received files to paste where you need them.",
    ],
  },
  installation: {
    title: "Quick installation guide",
    steps: [
      { title: "Windows", copy: "Open the EXE and follow the installer. Use the MSI for managed deployment." },
      { title: "macOS", copy: "Open the DMG and drag OraxDesk to Applications. The package supports Intel and Apple Silicon." },
      { title: "Linux", copy: "Install the DEB on Debian or Ubuntu, or the RPM on Fedora. Alternatively, make the AppImage executable and open it." },
    ],
  },
  langSwitch: "Switch to Arabic",
  navLabel: "Site sections",
  nav: [
    { label: "Highlights", href: "#highlights" },
    { label: "Agent Plane", href: "#ai" },
    { label: "Under the hood", href: "#facts" },
    { label: "Pricing", href: "#pricing" },
    { label: "Support", href: "#support" },
  ],
  localNav: {
    download: "Download",
  },
  hero: {
    titleLines: ["Connect to your devices", "from one place"],
    sub: "Find your saved devices or connect by device number. Use VNC, RDP and SSH from one library without an account.",
    cta: "Download now",
    more: "Download options",
    img: WEBP.libLight,
    imgDark: WEBP.libDark,
    alt: "The OraxDesk library with the Arabic wordmark beside the centered device number and a search bar aligned with the sidebar",
  },
  useCases: [
    { title: "Help someone by device number", copy: "Share the Support download, enter their device number, and wait for their approval." },
    { title: "Manage servers from one library", copy: "Keep Windows RDP desktops, VNC desktops, and SSH servers together." },
  ],
  highlights: {
    title: "Highlights",
    link: "Explore more",
    slides: [
      {
        img: WEBP.libListLight,
        imgDark: WEBP.libListDark,
        alt: "Device list with a confirmation after copying the support device number",
        title: "Find devices in All Hosts",
        copy: "Switch between grid and list views, and copy the device number from its card or row.",
      },
      {
        img: WEBP.approvalLight,
        imgDark: WEBP.approvalDark,
        alt: "The approval dialog with permissions and separate Accept and Decline buttons",
        title: "Review access before accepting",
        copy: "Review keyboard and mouse, clipboard, and file permissions before accepting or declining.",
      },
      {
        img: WEBP.keyboardLight,
        imgDark: WEBP.keyboardDark,
        alt: "The smart keyboard inside an OraxDesk support session",
        title: "Send remote shortcuts",
        copy: "Select modifier keys and send the shortcut from the smart keyboard.",
      },
      {
        img: WEBP.networkLight,
        imgDark: WEBP.networkDark,
        alt: "Network preferences with the Wake then connect switch",
        title: "Wake supported devices",
        copy: "Enable Wake then connect to send a Wake-on-LAN packet before connecting to a configured device.",
      },
    ],
    pause: "Pause auto-advance",
    play: "Resume auto-advance",
    goTo: "Go to slide",
  },
  ai: {
    kicker: "The agent control plane",
    statement: "Let an agent drive the same machine you drive.",
    copy: "OraxDesk hands agents like Claude Code and OpenCode your sessions over VNC, RDP and SSH — nothing installed on the far end. Looking and capturing are free; opening a machine or running a command happens only with your consent, and you can take the wheel back with one click at any moment.",
    link: "More about the plane",
    img: WEBP.aiLight,
    imgDark: WEBP.aiDark,
    alt: "The OraxDesk AI agents panel in dark mode: consents and approved machines",
  },
  facts: {
    kicker: "Under the hood",
    title: "Built to work without surprises.",
    sub: "Three protocol cores written here from scratch — not wrapped around somebody else's library.",
    cards: [
      {
        title: "First-party protocol cores",
        copy: "VNC (RFB 3.3–3.8 with every common encoding, VeNCrypt, RA2), RDP with NLA, and SSH with a terminal that survives a drop and SFTP — filed against real servers: x11vnc, TigerVNC, QEMU, RealVNC and macOS Screen Sharing.",
      },
      {
        title: "Secrets in your OS keychain",
        copy: "Credentials live in Keychain Services, Credential Manager or Secret Service — not in a database next to the profiles, with a test asserting nothing sensitive is written there.",
      },
      {
        title: "Decoded in Rust, painted via WebGL2",
        copy: "Whole frames never cross the process boundary, and H.264 decodes with hardware acceleration where the webview offers it — motion stays smooth and memory stays quiet.",
      },
      {
        title: "Several machines, one window",
        copy: "Every session is a tab, and any tab splits into panes each holding a different machine and protocol: a Windows desktop over RDP next to an SSH shell is an ordinary arrangement.",
      },
      {
        title: "A session that comes back",
        copy: "A dropped session reconnects on its own and tells you what happened; your scroll wheel and trackpad behave on the remote exactly as they do on your own machine.",
      },
      {
        title: "No account, no telemetry",
        copy: "No account, no usage measurements, no paid tier holding a feature back. The project is free and open source under MIT or Apache-2.0.",
      },
    ],
  },
  download: {
    kicker: "Download",
    title: "Get OraxDesk.",
    sub: `Stable Windows release ${RELEASE_VERSION}. Find other packages under Other operating systems.`,
    otherLabel: "Other operating systems",
    previewLabel: "Preview release",
    missingNote: "There is no public package for this platform in this release.",
    pageLabel: "Releases page",
    sourceLabel: "Source (ZIP)",
    installGuide: "Full installation guide",
    verifyNote: "See the release notes for publisher signing and notarization details.",
    checksumLabel: "SHA-256 checksums",
    releaseNotes: "Latest release notes",
    platforms: [
      {
        key: "windows",
        label: "Windows",
        note: "Windows 10 or 11 · x64",
        installNote: "Windows may show a publisher warning. See the release notes for signing details.",
        preview: previewLink(releases.windowsPreview),
        assets: windowsAssets,
      },
      {
        key: "macos",
        label: "macOS",
        note: "Intel · Apple Silicon",
        installNote: "See the installation guide if macOS shows a warning.",
        assets: macosAssets,
      },
      {
        key: "linux",
        label: "Linux",
        note: linuxPreview ? "Ubuntu 24.04 x64 or compatible" : "deb · rpm · AppImage",
        installNote: "x64 packages for Ubuntu 24.04 or a distribution with compatible system libraries.",
        preview: previewLink(linuxPreview),
        assets: linuxAssets,
      },
    ],
  },
  pricing: {
    title: "Pricing",
    price: "Free",
    summary: "Use the app without a subscription. The source is available under MIT or Apache 2.0.",
    comparison: "Compare two common types of alternatives",
    columns: ["Feature", "OraxDesk", "Single-protocol tool", "Account-based service"],
    rows: [
      ["Connection", "VNC, RDP, SSH", "One protocol", "Depends on service"],
      ["Account", "Not required", "Depends on tool", "Required"],
      ["Price", "Free", "Depends on tool", "Depends on plan"],
    ],
  },
  footer: {
    emailLabel: "Contact us",
    links: [
      { label: "Source on GitHub", href: "https://github.com/Mohammedorax/OraxDesk" },
      { label: "Report an issue", href: "https://github.com/Mohammedorax/OraxDesk/issues" },
    ],
  },
};

export const content: Record<Lang, Dict> = { ar, en };
