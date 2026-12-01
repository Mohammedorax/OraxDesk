"use client";

import { useLang } from "./lang";
import { Section } from "./shared";

export function PricingSection() {
  const { t } = useLang();
  const p = t.pricing;

  return (
    <Section id="pricing" tone="white">
      <div className="mx-auto max-w-[800px] px-4 text-center sm:px-6">
        <h2 className="t-feature-heading text-ink">{p.title}</h2>
        <p className="mt-4 text-2xl font-semibold text-apple-blue">{p.price}</p>
        <p className="t-feature-copy mx-auto mt-2 max-w-[36ch] text-slate">{p.summary}</p>

        <div className="mt-8 overflow-hidden rounded-2xl border border-hairline-silver text-start">
          <table className="w-full table-fixed border-collapse text-xs text-ink sm:text-sm">
            <caption className="bg-studio-mist px-3 py-3 text-start font-medium sm:px-5">{p.comparison}</caption>
            <thead>
              <tr className="border-y border-hairline-silver">
                {p.columns.map((column, index) => (
                  <th key={column} scope="col" className={`p-2 text-start font-semibold leading-snug wrap-break-word sm:p-4 ${index === 1 ? "bg-apple-blue/8" : ""}`}>
                    {column}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {p.rows.map(([label, ...values]) => (
                <tr key={label} className="border-b border-hairline-silver last:border-b-0">
                  <th scope="row" className="p-2 text-start font-medium sm:p-4">{label}</th>
                  {values.map((value, index) => (
                    <td key={p.columns[index + 1]} className={`p-2 wrap-break-word sm:p-4 ${index === 0 ? "bg-apple-blue/8 font-medium" : "text-slate"}`}>
                      {value}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </Section>
  );
}
