// First picture availability is independent of how an established session ended.
// A cancelled request with no picture is neither a successful dial nor a failure.
export function performanceSummary(sessions) {
  const samples = sessions.map(s => s.first_ms).filter(n => Number.isFinite(n) && n > 0).sort((a,b) => a-b);
  const pending = sessions.filter(s => s.first_ms == null && ["starting","active"].includes(s.state)).length;
  const cancelled = sessions.filter(s => s.first_ms == null && s.state === "cancelled").length;
  const eligible = sessions.length - pending - cancelled;
  const drawn = samples.length;
  const fast = samples.filter(ms => ms < 2000).length;
  const rate = n => eligible ? Math.floor(1000 * n / eligible) / 10 + "%" : "—";
  return {
    pending, cancelled, eligible, drawn, fast,
    availability: rate(drawn), fastRate: rate(fast),
    median: drawn ? (samples[Math.floor((drawn-1)/2)] + samples[Math.floor(drawn/2)]) / 2 : "—",
    p95: samples[Math.ceil(0.95 * drawn)-1] ?? "—",
  };
}
