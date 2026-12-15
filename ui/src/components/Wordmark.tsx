import { useLang } from "../lib/i18n";
import type { ReactNode } from "react";
import { classNames } from "../lib/util";

export function Wordmark({ className }: { className?: string }): ReactNode {
  const ar = useLang() === "ar";
  return (
    <span dir={ar ? "rtl" : "ltr"} className={classNames("brand-wordmark", className)}>
      {ar ? "أوراك" : "Ora"}<span className="brand-x">{ar ? "س " : "x"}</span>
      <span className="brand-desk">{ar ? "ديســـك" : "Desk"}</span>
    </span>
  );
}
