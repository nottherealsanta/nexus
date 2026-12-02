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

type Win = { label?: string; used_percent?: number | null; kind?: string; resets_at?: number | null; period_seconds?: number | null };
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

export type ReserveLevel = "red" | "orange" | "gray" | "green";
/** Shared with the TUI (`usage::reserve_level`): green at +3% or more, gray from -2% to +2%, orange down to -14%, red at -15% or worse. */
export const RESERVE_AHEAD = 3, RESERVE_BEHIND = -3, RESERVE_FAR_BEHIND = -15;
export const reserveLevel = (value: number | null | undefined): ReserveLevel => {
  if (!finite(value)) return "gray";
  const n = even(value);
  return n >= RESERVE_AHEAD ? "green" : n > RESERVE_BEHIND ? "gray" : n > RESERVE_FAR_BEHIND ? "orange" : "red";
};
/** Theme text tokens for the levels (`status.error`, `status.warning`, muted, `status.success`). */
export const reserveTone: Record<ReserveLevel, string> = { red: "text-error", orange: "text-warning", gray: "text-muted-foreground", green: "text-success" };

/** One compact line per provider for the rail's Usage preview: remaining budget of the gating windows, and the weekly reserve. */
export const usagePreview = (providers: Prov[], now = Date.now() / 1000) => {
  const out: { id: string; label: string; before: string; reserve: { text: string; level: ReserveLevel } | null; after: string; error: boolean }[] = [];
  for (const p of providers) {
    const label = p.label ?? p.id;
    if (p.error) { out.push({ id: p.id, label, before: p.error.slice(0, 40), reserve: null, after: "", error: true }); continue; }
    const parts: string[] = [];
    let weekly = -1, reserve: { text: string; level: ReserveLevel } | null = null;
    for (const [kind, tag] of [["five_hour", "5h"], ["weekly", "wk"], ["monthly", "mo"]] as const) {
      const w = (p.windows ?? []).find((x) => !hiddenWindow(x) && x.kind === kind && x.used_percent != null);
      if (!w) continue;
      parts.push(`${tag} ${leftPercent(w.used_percent)}`);
      if (kind === "weekly") {
        const value = reservePercent(w.used_percent, w.resets_at, w.period_seconds, now);
        if (value != null) { weekly = parts.length; reserve = { text: ` ${reserveText(value)}`, level: reserveLevel(value) }; }
      }
    }
    if ((p.reset_credits?.available ?? 0) > 0) parts.push(`${p.reset_credits!.available} resets`);
    if (!parts.length) continue;
    const split = weekly >= 0 ? weekly : parts.length;
    out.push({ id: p.id, label, before: parts.slice(0, split).join(" · "), reserve, after: split < parts.length ? ` · ${parts.slice(split).join(" · ")}` : "", error: false });
  }
  return out;
};
