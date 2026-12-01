import type { ReactNode } from "react";
import { SiteDocument, siteMetadata, viewport } from "../site-document";

export { viewport };
export const metadata = siteMetadata("ar");

export default function Layout({ children }: { children: ReactNode }) {
  return <SiteDocument lang="ar">{children}</SiteDocument>;
}
