// Small building blocks on NSH base components, styled only with theme tokens.
import type { JSX } from "nsh";
import { Image, Text, View, colorScheme, effect, platform, signal } from "nsh";
import { Button } from "nsh/base";
import { icons, type IconName } from "../icons";
import panelClosed from "../icons/panel-closed.svg";
import { attention as attentionGlyphs, controlGlyphs, fold, sidebarGlyphs, structure, verbGlyphs } from "../gen/theme";
import { statusGlyphs, attention, spinner as spinnerFrames, shimmerColors, shimmerMotion } from "../gen/theme";
import { brailleField } from "./manager/braille";
import { config, isNarrow, phone, settingsEdit, settingsSegs } from "../store";

// Unified type scale (whole pixels only). Radius scale: --radius 3px (controls, rows, inputs, tiles),
// --radius-card 4px (cards, modals, popovers, code blocks); rounded-full only for circular controls.
// Spacing: gap-1.5/gap-2/gap-3 inside rows, px-3 on controls, 32px desktop rows (44px on touch).
const desk = platform.os === "web" || platform.os === "macos";
const ui = " font-sans";
const code = "font-mono";
const bodySize = desk ? "text-[14px] leading-5" : "text-[15px] leading-[21px]";
const secondarySize = desk ? "text-[14px] leading-5" : "text-[13px] leading-[18px]";
const metaSize = "text-[12px] leading-4";
const sectionSize = "text-[11px] leading-4 font-semibold uppercase tracking-[0.06em]";
const monoSize = desk ? "text-[12px] leading-[18px]" : "text-[13px] leading-[19px]";
export const TS = {
  display: (desk ? "text-[20px] leading-7 font-semibold" : "text-[28px] leading-[34px] font-bold") + " tracking-[-0.02em]" + ui,
  title: (desk ? "text-[16px] leading-[22px]" : "text-[17px] leading-[22px]") + " font-semibold tracking-[-0.01em]" + ui,
  prose: "text-[16px] leading-6" + ui,
  body: bodySize + ui,
  base: bodySize + ui,
  secondary: secondarySize + ui,
  meta: `${metaSize} tabular-nums${ui}`,
  section: `${sectionSize}${ui}`,
  mono: `${code} ${monoSize}`,
  code: `${code} ${monoSize}`,
};
// Colour roles on top of the shared sizes: a modal or settings pane picks a role, not a size.
export const T = {
  display: `${TS.display} text-foreground`,
  title: `${TS.title} text-foreground`,
  prose: `${TS.prose} text-foreground`,
  body: `${TS.body} text-foreground`,
  base: `${TS.base} text-foreground`,
  label: `${TS.base} font-medium text-foreground`,
  sec: `${TS.base} text-foreground-secondary`,
  meta: `${TS.meta} text-muted-foreground`,
  section: `${TS.section} text-muted-foreground`,
  secondary: `${TS.secondary} text-foreground-secondary`,
  mono: `${TS.mono} text-foreground-secondary`,
};
/** Interface text uses the system font (the --font-ui stack); native text needs no override. */
export const UI_FONT: { fontFamily?: string } = {};
export const FOCUS = "focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-ring";

export const iconGlyphs: Record<IconName, string> = {
  "panel-left": sidebarGlyphs.left_open.unicode,
  "panel-right": sidebarGlyphs.right_open.unicode,
  sessions: sidebarGlyphs.tab_sessions.unicode, files: sidebarGlyphs.tab_files.unicode,
  projects: sidebarGlyphs.tab_projects.unicode, settings: controlGlyphs.settings.unicode,
  plus: controlGlyphs.plus.unicode, search: controlGlyphs.search.unicode,
  more: controlGlyphs.more.unicode, x: structure.close.unicode,
  "chevron-right": fold.closed.unicode, "chevron-left": "◂", "chevron-down": fold.open.unicode,
  "chevron-up": controlGlyphs.up.unicode, "arrow-up": controlGlyphs.up.unicode,
  "arrow-down": "↓",
  "arrow-left": controlGlyphs.back.unicode, stop: controlGlyphs.stop.unicode,
  play: controlGlyphs.play.unicode, bell: attentionGlyphs.unread.unicode,
  branch: controlGlyphs.branch.unicode, worktree: controlGlyphs.worktree.unicode, info: controlGlyphs.info.unicode,
  archive: controlGlyphs.archive.unicode, trash: controlGlyphs.trash.unicode,
  pencil: verbGlyphs.edit.unicode, copy: controlGlyphs.copy.unicode,
  check: statusGlyphs.done.unicode, alert: statusGlyphs.error.unicode,
  command: verbGlyphs.code.unicode, read: verbGlyphs.read.unicode,
  edit: verbGlyphs.edit.unicode, shell: verbGlyphs.shell.unicode,
  code: verbGlyphs.code.unicode, ask: verbGlyphs.ask.unicode,
  session: verbGlyphs.session.unicode, web: verbGlyphs.web.unicode,
  mic: controlGlyphs.mic.unicode, "mic-off": "⊘", manager: "∿", diamond: statusGlyphs.waiting.unicode,
  lock: "🔒", unlock: "🔓", gauge: "◔",
};

export function Icon(p: { name: IconName; size?: number; class?: string; selected?: boolean }) {
  const size = p.size ?? 16;
  return <Image src={p.selected === false && (p.name === "panel-left" || p.name === "panel-right") ? panelClosed : icons[p.name]} style={{ width: size, height: size }} class={`shrink-0 ${p.class ?? "tint-foreground-secondary"}`} accessible={false} />;
}

function IconButtonBase(p: { icon: IconName; label: string; onPress?: () => void; onLongPress?: () => void; disabled?: boolean; selected?: boolean; testID?: string; class?: string; tint?: string; reason?: string; tip?: JSX.Element }) {
  return (
    <Button
      onPress={p.onPress} disabled={p.disabled} selected={p.selected} accessibilityLabel={p.label} testID={p.testID}
      tooltip={p.tip ?? <Text class={`${TS.base} text-popover-foreground bg-popover rounded-(--radius) px-2 py-1`}>{p.reason ? `${p.label}: ${p.reason}` : p.label}</Text>}
      class={`items-center justify-center ${phone ? "rounded-(--radius)" : "rounded-(--radius)"} hover:bg-accent active:bg-row-selected focus-visible:bg-row-selected disabled:opacity-50 ${isNarrow() ? "size-11" : "size-8"} ${FOCUS} ${p.class ?? ""}`}
    >
      <Icon name={p.icon} selected={p.selected} class={p.tint ?? "tint-foreground-secondary"} />
    </Button>
  );
}

/** A long press (phone only) needs a plain pressable view: the base Button does not forward `onLongPress`. */
export function IconButton(p: Parameters<typeof IconButtonBase>[0]) {
  if (!p.onLongPress) return <IconButtonBase {...p} />;
  return (
    <View role="button" focusable onPress={() => { if (!p.disabled) p.onPress?.(); }} onLongPress={() => { if (!p.disabled) p.onLongPress?.(); }}
      accessibilityLabel={p.label} testID={p.testID}
      class={`items-center justify-center rounded-full active:bg-row-selected ${p.disabled ? "opacity-50" : ""} size-11 ${FOCUS} ${p.class ?? ""}`}>
      <Icon name={p.icon} selected={p.selected} class={p.tint ?? "tint-foreground-secondary"} />
    </View>
  );
}

/** Text button: primary (accent fill), default (raised, hairline) or danger. */
export function Btn(p: { initial?: boolean; label: string; onFocus?: () => void; onPress?: () => void; kind?: "primary" | "default" | "danger" | "ghost"; disabled?: boolean; reason?: string; testID?: string; busy?: boolean; icon?: IconName; class?: string; ref?: (node: any) => void }) {
  const k = p.kind ?? "default";
  // Secondary buttons carry a hairline so they read as buttons on every surface, light or dark.
  // The phone is neutral (plans/05 5.5): its primary action is the text colour, a secondary one a quiet fill.
  const skin = k === "primary" ? (phone ? "bg-foreground border border-transparent" : "bg-primary border border-transparent") : k === "ghost" ? "hover:bg-accent border border-transparent" : phone ? "bg-phone-control border border-transparent" : "bg-secondary hover:bg-accent border border-border";
  const fg = k === "primary" ? (phone ? "text-background" : "text-on-accent") : k === "danger" ? "text-error" : "text-foreground";
  return (
    <View role="button" focusable ref={p.ref}
      onFocus={p.onFocus} onPress={p.onPress} disabled={p.disabled || p.busy} testID={p.testID} accessibilityLabel={p.reason && p.disabled ? `${p.label}, unavailable: ${p.reason}` : p.label}
      class={`flex-row items-center justify-center gap-1.5 rounded-(--radius) ${phone ? "px-4" : "px-3"} ${isNarrow() ? "min-h-11" : "min-h-8"} disabled:opacity-50 ${k === "primary" ? (phone ? "active:opacity-80" : "active:bg-primary") : "active:bg-row-selected focus-visible:bg-row-selected"} ${skin} ${p.initial ? "border-ring" : ""} ${p.class ?? ""} ${FOCUS}`}
    >
      <If when={p.icon}>{() => <Icon name={p.icon!} class={k === "primary" ? (phone ? "tint-background" : "tint-on-accent") : k === "danger" ? "tint-error" : "tint-foreground-secondary"} />}</If>
      <Text class={`${TS.base} font-medium ${fg}`}>{p.busy ? "Working…" : p.label}</Text>
    </View>
  );
}

/** Status mark: glyph + word, colour from the same token table as the TUI. */
export const TONE: Record<string, string> = {
  "text.primary": "text-foreground", "status.success": "text-success", "status.error": "text-error", "interactive.accent": "text-primary",
  "status.warning": "text-warning", "text.muted": "text-muted-foreground", "status.info": "text-info",
};
/** TextView part classes: a calm hierarchy told apart by weight and colour. */
export const PROSE = {
  root: `${TS.prose} text-foreground`,
  heading1: `${ui} text-[20px] leading-7 font-semibold`,
  heading2: `${ui} text-[18px] leading-6 font-semibold`,
  heading3: `${ui} text-[17px] leading-6 font-semibold`,
  heading4: `${ui} text-[16px] leading-6 font-semibold`,
  heading5: `${ui} text-[16px] leading-6 font-semibold text-foreground-secondary`,
  heading6: `${ui} text-[16px] leading-6 font-semibold text-foreground-secondary`,
  listMarker: `${TS.prose} text-foreground-secondary`,
  tableCell: TS.prose,
  tableHeaderCell: "text-foreground font-semibold",
  tableHead: "bg-card",
  code: `font-mono text-[14px] leading-[22px] rounded-[3px] bg-card text-foreground`,
};

/** The shared travelling highlight, on the same clock and curve as the TUI. */
export function Shimmer(p: { text: string; reduced: boolean; testID?: string; mono?: boolean }) {
  effect(() => { if (!p.reduced) return holdSpinner(); });
  // The whole word fades together: a colour per letter splits the text into separate runs, which loses kerning and
  // makes the letters appear to shift as the highlight travels.
  const color = () => {
    const colors = shimmerColors[colorScheme() === "light" ? "light" : "dark"];
    const phase = (spinnerFrame() % shimmerMotion.cycle_frames) / shimmerMotion.cycle_frames;
    const amount = 0.5 - 0.5 * Math.cos(2 * Math.PI * phase);
    const channel = (hex: string, at: number) => parseInt(hex.slice(at, at + 2), 16);
    return "#" + [1, 3, 5].map((at) => Math.round(channel(colors.base, at) + (channel(colors.peak, at) - channel(colors.base, at)) * amount).toString(16).padStart(2, "0")).join("");
  };
  return <Text class={`${p.mono ? TS.mono : TS.base} font-normal text-foreground`} accessibilityLabel={p.text} testID={p.testID ?? "working-shimmer"}
    style={p.reduced ? {} : { color: color() }}>{p.text}</Text>;
}

/** The spinner phase, advanced for as long as at least one running mark is mounted. */
const spinnerFrame = signal(0);
let spinnerHolders = 0;
let spinnerTimer: ReturnType<typeof setInterval> | undefined;
function holdSpinner() {
  spinnerHolders++;
  if (!spinnerTimer) {
    const start = Date.now();
    spinnerTimer = setInterval(() => spinnerFrame.set(Math.floor((Date.now() - start) / shimmerMotion.frame_ms)), shimmerMotion.frame_ms);
  }
  return () => {
    spinnerHolders--;
    if (spinnerHolders === 0 && spinnerTimer) {
      clearInterval(spinnerTimer);
      spinnerTimer = undefined;
      spinnerFrame.set(0);
    }
  };
}

/** Subagents use braille; other running marks use a compact ring. */
export function Spinner(p: { class?: string; label?: string; testID?: string; variant?: "default" | "shell" | "subagent" }) {
  const reduced = () => !!config()?.values?.ui?.reduced_motion;
  effect(() => {
    if (reduced() || p.variant !== "subagent") return;
    return holdSpinner();
  });
  const glyph = () => reduced() ? statusGlyphs.running.unicode : spinnerFrames.subagent[spinnerFrame() % spinnerFrames.subagent.length];
  return <If when={p.variant === "subagent" || reduced()} else={
    <View class={`items-center justify-center ${p.class ?? ""}`} testID={p.testID} accessibilityLabel={p.label ?? statusGlyphs.running.label}>
      <View class="size-3 rounded-full border-2 border-current border-t-transparent animate-spin" />
    </View>
  }><Text class={p.class} testID={p.testID} accessibilityLabel={p.label ?? statusGlyphs.running.label}>{glyph()}</Text></If>;
}

/** The Compacting mark: the Manager's braille wave on the spinner clock (the TUI's `compacting_row`), still under reduced motion. */
export function CompactingWave(p: { class?: string }) {
  const reduced = () => !!config()?.values?.ui?.reduced_motion;
  effect(() => { if (!reduced()) return holdSpinner(); });
  const field = () => brailleField(reduced() ? 0 : spinnerFrame() * shimmerMotion.frame_ms / 1000, "thinking", 0.5);
  return <Text class={`font-mono text-[13px] leading-[18px] ${TONE[statusGlyphs.running.token]} ${p.class ?? ""}`} style={{ numberOfLines: 1 }} testID="compacting-wave" accessibilityLabel="Compacting">{field()}</Text>;
}

export function Status(p: { kind: keyof typeof statusGlyphs; word?: boolean; class?: string; text?: string; mono?: boolean; variant?: "default" | "shell" | "subagent" }) {
  const g = statusGlyphs[p.kind];
  const label = p.text ?? g.label;
  return (
    <View class="flex-row items-center gap-1" accessible accessibilityLabel={label}>
      <If when={p.kind === "running"} else={<Text class={`w-3.5 text-center ${TS.base} ${TONE[g.token]} ${p.class ?? ""}`}>{g.unicode}</Text>}>
        <Spinner variant={p.variant} class={`w-3.5 text-center ${p.mono ? TS.mono : TS.base} ${TONE[g.token]} ${p.class ?? ""}`} label={label} />
      </If>
      <If when={p.word}><Text class={`${TS.base} ${TONE[g.token]}`}>{label}</Text></If>
    </View>
  );
}
export function AttentionMark(p: { kind: keyof typeof attention }) {
  const g = attention[p.kind];
  return <Text class={`w-3.5 text-center ${TS.base} ${TONE[g.token]}`} accessibilityLabel={p.kind}>{g.unicode}</Text>;
}

/**
 * An invisible (transparent, 1 px) marker that only exposes which row holds the keyboard cursor or is
 * the active block (a test and automation hook). Selection is drawn as the row's
 * `bg-row-selected` fill, never as a left bar.
 */
export function CursorMark(p: { testID?: string }) {
  return <View testID={p.testID} class="absolute left-0 top-0 bottom-0 w-px bg-transparent" style={{ pointerEvents: "none" }} />;
}

/**
 * The status rail on a card that carries status: 3 px wide, fully rounded, inset 6 px from the
 * left and 12 px from the top and bottom. The parent must be `relative`. Only the square user
 * band keeps its flush rail.
 */
/** `join` runs the rail to the edge it shares with the panel above or below (plan 47: a question docked over the composer line draws one rail). */
export function StatusRail(p: { color?: string; testID?: string; join?: "top" | "bottom" }) {
  const ends = p.join === "bottom" ? "top-3 bottom-0 rounded-t-full" : p.join === "top" ? "top-0 bottom-3 rounded-b-full" : "top-3 bottom-3 rounded-full";
  return <View class={`absolute left-[6px] ${ends} w-[3px] ${p.color ?? "bg-primary"}`} testID={p.testID} accessible={false} />;
}

/** The one segmented control: a square muted well with square options and the selected one on the selection band. */
/** A segmented choice. With an `id` (a Settings row) it is driven from the keyboard by the row, not by its own focus stops:
 * Enter flips a switch or edits an enum in place; the underline shows the draft without moving the saved fill. */
export function Seg(p: { id?: string; onFocus?: () => void; options: string[]; value: string; onPick?: (v: string) => void; disabled?: boolean; label: string; format?: (v: string) => string }) {
  const keyed = () => !!p.id && !phone && !p.disabled;
  effect(() => {
    if (!keyed()) return;
    const id = p.id!;
    settingsSegs.set(id, { options: p.options, value: () => p.value, pick: (v) => p.onPick?.(v) });
    return () => { settingsSegs.delete(id); };
  });
  const draft = () => { const e = settingsEdit(); return keyed() && e && e.id === p.id ? e.draft : null; };
  return (
    <View class="flex-row gap-0.5 rounded-(--radius) bg-muted p-0.5" role="radiogroup" accessibilityLabel={p.label}>
      <Each of={p.options} key={(o) => o}>
        {(o) => {
          const selected = () => p.value === o();
          const preview = () => draft() === o();
          return <View focusable={!keyed()} onFocus={p.onFocus} role="radio" accessibilityState={{ selected: selected() }} disabled={p.disabled} onPress={() => p.onPick?.(o())} accessibilityLabel={`${p.label}: ${(p.format ?? identity)(o())}${preview() && !selected() ? ", preview" : ""}`}
            testID={p.id ? `seg-${p.id}-${o()}` : undefined}
            class={`rounded-(--radius) px-3 min-w-12 ${isNarrow() ? "min-h-11" : "min-h-7"} items-center justify-center disabled:opacity-50 ${selected() ? "bg-row-selected" : "hover:bg-accent"} ${FOCUS}`}>
            <Text testID={preview() ? "settings-option-draft" : undefined} class={`${TS.base} ${selected() ? "text-foreground font-medium" : preview() ? "text-foreground" : "text-foreground-secondary"} ${preview() ? "underline" : ""}`}>{(p.format ?? identity)(o())}</Text>
          </View>;
        }}
      </Each>
    </View>
  );
}
const identity = (v: string) => v;

/** The one empty state: a medium title, an optional secondary line and an optional action, left-aligned. */
export function Empty(p: { title: string; body?: string; action?: JSX.Element; testID?: string }) {
  return (
    <View class="items-start gap-2 p-4" testID={p.testID}>
      <Text class={T.label}>{p.title}</Text>
      <If when={p.body}><Text class={T.sec}>{p.body}</Text></If>
      {p.action}
    </View>
  );
}

export function Rule() { return <View class="h-px bg-border" />; }

export function relTime(sec: number, now = Date.now()): string {
  if (!Number.isFinite(sec) || sec <= 0) return "";
  const d = Math.max(0, now / 1000 - sec);
  if (d < 45) return "now";
  if (d < 3600) return `${Math.round(d / 60)}m`;
  if (d < 86400) return `${Math.round(d / 3600)}h`;
  if (d < 86400 * 14) return `${Math.round(d / 86400)}d`;
  return `${Math.round(d / 604800)}w`;
}
export const abbrev = (n: number) => n >= 1_000_000
  ? `${(n / 1_000_000).toFixed(1)}M`
  : n >= 1000 ? `${(n / 1000).toFixed(1)}K` : String(n);

/** Middle truncation with an ellipsis (paths, ids): the ends carry the meaning. */
export function midTruncate(t: string, max: number): string {
  if (t.length <= max) return t;
  const keep = max - 1, tail = Math.ceil(keep * 0.6), head = keep - tail;
  return `${t.slice(0, head)}…${t.slice(t.length - tail)}`;
}

/**
 * Shorten a path: its first part, then `…`, then as many trailing folders as fit (`~/repos/…/ws/nexus-demo`,
 * `/private/…/ws/nexus-demo`). The head is `~/first` for a home path, else the first folder; the last folder is kept.
 */
export function pathTail(t: string, max: number): string {
  if (t.length <= max) return t;
  const parts = t.split("/").filter(Boolean);
  const home = t.startsWith("~");
  const n = home ? 2 : 1;
  if (parts.length <= n + 1) return midTruncate(t, max);
  const head = home ? parts.slice(0, n).join("/") : `/${parts[0]}`;
  const room = max - head.length - 3;
  let kept = "";
  for (const part of parts.slice(n).reverse()) {
    const next = kept ? `${part}/${kept}` : part;
    if (next.length > room) break;
    kept = next;
  }
  return kept ? `${head}/…/${kept}` : midTruncate(t, max);
}

/** A path with the user's home shortened to `~`, shared by the location strip and the project rows. */
export function shortPath(path: string, home: string): string {
  const h = (home ?? "").replace(/\/$/, "");
  return h && (path === h || path.startsWith(`${h}/`)) ? `~${path.slice(h.length)}` : path;
}
