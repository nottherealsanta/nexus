const finite = (v: number | null | undefined): v is number => v != null && Number.isFinite(v);
const clamp = (v: number) => Math.max(0, Math.min(100, v));
const even = (v: number) => {
  const floor = Math.floor(v), fraction = v - floor;
  return fraction === 0.5 ? floor + (Math.abs(floor) % 2) : Math.round(v);
};

export const gaugeCells = (used: number | null | undefined) => {
  const eighths = even((finite(used) ? clamp(used) : 0) * 0.8);
  return Array.from({ length: 10 }, (_, i) => Math.min(8, Math.max(0, eighths - 8 * i)));
};
export const leftPercent = (used: number | null | undefined) => {
  if (!finite(used)) return "—";
  const left = 100 - clamp(used);
  const digits = left % 1 !== 0 && (left < 10 || left > 90) ? 1 : 0;
  const factor = 10 ** digits;
  return `${(even(left * factor) / factor).toFixed(digits)}%`;
};
export const reservePercent = (used: number | null | undefined, reset: number | null | undefined, period: number | null | undefined, now: number) => {
  if (!finite(used) || !finite(reset) || !finite(period) || period < 604800 || reset <= now) return null;
  return 100 * (1 - (reset - now) / period) - clamp(used);
};
export const reserveText = (value: number | null | undefined) => {
  if (!finite(value)) return "—";
  const n = even(value);
  return `${n > 0 ? "+" : ""}${n === 0 ? 0 : n}%`;
};
export const until = (at: number | null | undefined, now = Date.now() / 1000) => {
  if (!finite(at)) return "—";
  const secs = Math.max(0, Math.floor(at - now));
  const d = Math.floor(secs / 86400), h = Math.floor(secs % 86400 / 3600), m = Math.floor(secs % 3600 / 60);
  return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : m ? `${m}m` : "now";
};

type Win = { label?: string; used_percent?: number | null; kind?: string };
type Prov = { id: string; label?: string; error?: string | null; windows?: Win[]; notes?: string[]; reset_credits?: { available: number; expires_at?: number[] } | null };

/** Stale cached snapshots may still carry Claude's breakdown row, which has no usage data. */
export const hiddenWindow = (w: Win) => (w.label ?? "").startsWith("Weekly (Breakdown)") || (w.kind === "other" && w.used_percent == null);

/** `Limit resets   2 available · expires 3d 4h +1`, or null without reset credits. */
export const resetsText = (p: Prov, now = Date.now() / 1000) => {
  const available = p.reset_credits?.available ?? 0;
  if (!(available > 0)) return null;
  const at = [...new Set((p.reset_credits?.expires_at ?? []).filter((v) => Number.isFinite(v)))].sort((a, b) => a - b);
  return `Limit resets   ${available} available${at.length ? ` · expires ${until(at[0], now)}${at.length > 1 ? ` +${at.length - 1}` : ""}` : ""}`;
};

/** One compact line per provider for the rail's Usage preview: remaining budget of the gating windows. */
export const usagePreview = (providers: Prov[]) => {
  const out: { id: string; label: string; text: string; error: boolean }[] = [];
  for (const p of providers) {
    const label = p.label ?? p.id;
    if (p.error) { out.push({ id: p.id, label, text: p.error.slice(0, 40), error: true }); continue; }
    const parts: string[] = [];
    for (const [kind, tag] of [["five_hour", "5h"], ["weekly", "wk"], ["monthly", "mo"]] as const) {
      const w = (p.windows ?? []).find((x) => !hiddenWindow(x) && x.kind === kind && x.used_percent != null);
      if (w) parts.push(`${tag} ${leftPercent(w.used_percent)}`);
    }
    if ((p.reset_credits?.available ?? 0) > 0) parts.push(`${p.reset_credits!.available} resets`);
    if (parts.length) out.push({ id: p.id, label, text: parts.join(" · "), error: false });
  }
  return out;
};
