import { agentColor } from "../agent-color";
import { List, PanResponder, Scroll, computed, effect, signal, Text, untracked, View } from "nsh";
import { activityCountsText, phoneRow, phoneActivityStatus, type GroupCount } from "../mobile";
import { Image } from "nsh";
import { Button, TextView } from "nsh/base";
import type { TextViewCodeBlock, TextViewInline, TextViewTable } from "nsh/base";
import { Btn, CompactingWave, FOCUS, Icon, IconButton, PROSE as KitPROSE, Shimmer, Status, StatusRail, T, TS } from "./kit";
import { DiffView } from "./diff";
import { disabledOf, startingSections, StartingContext, worktreeStatus, zmxSections, type WorktreeStatus } from "./newsession";
import type { CtxSection } from "./newsession";
import { activityIconSize, ACTIVITY_CHEVRON, CARD_INSET, TEXT_INDENT, TURN_INSET, USER_BAND_INSET, TimelineColumn } from "./reading-column";
import { byId, copyText, jump, keyLabel, openLinked, run, turnNav } from "../commands";
import { pendingTurns, stickyShown, tick, config, contextDetail, firstPin, firstPrompts, focusedTool, imagePreview, isNarrow, m, model, modelCatalog, scrolledUp, scrollBarOn, selectSession, streamRev, subagentDone, timelineDetail, timelineOpen, toolOutputAll, touch, turnRailOn, viewed, phone } from "../store";
import { clockTime } from "../time";
import type { CoreEvent, Message, Part, SubagentNotice, TurnSummary } from "../core/api";
import { floorIndex, groupRequests, sumUsage, toolTimes, turnsIn } from "../core/turns";
import { apiUrl } from "../core/transport";
import { imageSrc } from "../artifacts";
import type { IconName } from "../icons";
import { motionDurations, roles, statusGlyphs } from "../gen/theme";
import { pasteLabel } from "../pastes";
import { keepIdentity } from "./keep-identity";
import { openMarkdownLink } from "../markdown-links";
import { listSlots } from "./list-slots";
import { END_SLOP, followsAfterScroll, mayFollowQueued, timelineEndGap } from "../scroll-follow";
import { adjacentUser, railLabel, railLayout, railScrubTop, revealTop, rowGeometry, type RailLayout } from "../turn-rail";
import { closedFenceSources, mermaidImage, mermaidText, toneClass } from "../mermaid";
import { WORDS } from "../manager";
import { originLabel } from "../origin";
import { Modal, ModalTitle, modalBodyHeight } from "./modal";
import { PhoneActivityRow, PhoneChildRow } from "./mobile/activity";
import "../../fonts/MonaspaceArgon-Regular.otf";
import "../../fonts/MonaspaceArgon-Medium.otf";
import "../../fonts/MonaspaceArgon-Bold.otf";

type Tone = "info" | "accent" | "warning" | "error";
/** The timeline uses the kit's one type scale; the table wrapper needs a grouping hook. */
const PROSE = { ...KitPROSE, table: "group/table" };
/** Phone prose reads at the phone scale in the same system font; code and commands keep the mono face. */
const PHONE_PROSE = {
  root: "font-sans text-[16px] leading-6 text-foreground gap-1.5",
  paragraph: "font-sans text-[16px] leading-6",
  heading1: "font-sans text-[20px] leading-7 font-semibold",
  heading2: "font-sans text-[18px] leading-6 font-semibold",
  heading3: "font-sans text-[17px] leading-6 font-semibold",
  heading4: "font-sans text-[16px] leading-6 font-semibold",
  heading5: "font-sans text-[16px] leading-6 font-semibold text-foreground-secondary",
  heading6: "font-sans text-[16px] leading-6 font-semibold text-foreground-secondary",
  listMarker: "font-sans text-[16px] leading-6 text-foreground-secondary",
  tableCell: "font-sans text-[16px] leading-6",
  tableHeaderCell: "font-sans text-[16px] leading-6 text-foreground font-semibold",
  tableHead: "bg-card",
  code: "font-mono text-[14px] leading-[22px] rounded-[3px] bg-card text-foreground",
};
type TurnStatus = "running" | "done" | "error" | "interrupted" | "step_limit";
type Diff = { add: number; del: number };
const META = `${T.meta}`;
const TOOL_TEXT = "text-[14px] leading-5 font-sans";
/** A tool argument or error line: a path or command you could type. */
const ARG = "font-mono text-[12px] leading-5 text-foreground-secondary";
/** A tappable row: finger-sized on a phone, its desktop height otherwise. */
const hit = (base: string) => (isNarrow() ? "min-h-11" : base);

/** `inherited`: a row of a fork's open inherited block, indented under its chevron like a group's contents. */
type Row = RowKind & { inherited?: boolean };
type RowKind =
  | { key: string; kind: "footer"; segments: { text: string }[]; copy: string; copyAll: string; error?: string; interrupted: boolean }
  | {
      key: string; kind: "user"; delivery?: string | null; origin?: string | null; images?: { name: string; data_url?: string; artifact?: string; mime?: string }[]; pastes?: { marker: string; text: string }[]; inline?: { text: string; label?: string }[]; n: number; time: string; text: string; turnKey: string; folded: boolean;
      tools: number; duration: string; status: TurnStatus;
    }
  | {
      key: string; kind: "context"; reconstructed?: boolean; worktree?: WorktreeStatus | null;
      sections: CtxSection[]; total: number; window?: number;
    }
  | { key: string; kind: "notice"; text: string; label: string; tone: Tone; subagent?: SubagentNotice }
  | { key: string; kind: "handoff"; from: string; summary: string; time: string }
  | { key: string; kind: "assistant"; text: string; streaming?: boolean }
  | { key: string; kind: "reasoning"; text: string; encrypted?: boolean; open: boolean; running?: boolean }
  | {
      key: string; kind: "activity"; summary: string; items: (Extract<Row, { kind: "tool" }> | Extract<Row, { kind: "reasoning" }>)[];
      /** The group's members from every item, before a running group truncates `items`; a phone summary counts these. */
      counts: GroupCount[]; toolCount: number; waiting: boolean;
      open: boolean; defaultOpen: boolean; running: boolean; hidden: number; denied: number; diff?: Diff;
    }
  | {
      key: string; kind: "tool"; id: string; name: string; arg: string; summary: string; tone: Tone;
      state: "running" | "done" | "error" | "waiting" | "denied"; duration?: string; seconds?: number; diff?: Diff; output?: string;
      /** The file an edit counts toward in its group's summary (the call id without a path). */
      editFile?: string; exit?: number; errorLine?: string;
      /** A `fork` call's session, once known: the open row ends with a link to it. */
      forkId?: string;
      detail: ToolDetailLine[];
      raw: string; open: boolean; clipped: boolean; showAll: boolean;
      /** Images the tool returned (K8): artifacts Core stored, shown beside the output. */
      media: { artifact: string; mime: string; name: string }[];
    }
  | {
      key: string; kind: "child"; childId?: string; agent: string; title: string; state: "running" | "done" | "idle";
      background: boolean; stale: boolean; meta: string; liveSince?: number; outcome: string;
    }
  | { key: string; kind: "diag"; text: string; label: string; detail?: string; tone: Tone; count?: number }
  | { key: string; kind: "pending"; text: string }
  | { key: string; kind: "compacting"; text: string }
  /** A fork's inherited prefix: one foldable row over the messages copied from its parent. */
  | { key: string; kind: "fork"; parent: string; count: number; open: boolean }
  | { key: string; kind: "older"; text: string; action?: "load-older" }
  | { key: string; kind: "empty" };

export type ToolDetailLine = { text: string; tone: "plain" | "add" | "del" | "info" | "error" | "accent" | "command" | "muted" | "show-all" | "show-less" };
const DETAIL_HEAD = 100;
const DETAIL_TAIL = 100;
const HIGH_HEAD = 30;
const HIGH_TAIL = 20;
const HIDDEN_MARK = "lines hidden · show all (o)";
/** Output rows kept at the end of a tool's detail, and the command rows kept at its start (the TUI's `OUTPUT_TAIL` and `COMMAND_ROWS`). */
const OUTPUT_TAIL = 8;
const COMMAND_ROWS = 2;
/** The result Core stores when the user declines a tool call. */
const DECLINED = "the user declined this tool call";
/** How long a finished group's chevron flashes the accent (the TUI's six animation frames), from theme.toml. */
const FLASH_MS = motionDurations.flash_ms;

/** UI-only cap: the model's separate output clip stays untouched. */
export function capToolDetail(lines: ToolDetailLine[], showAll: boolean, head = DETAIL_HEAD, tail = DETAIL_TAIL): ToolDetailLine[] {
  if (showAll || lines.length <= head + tail + 20) return lines;
  const hidden = lines.length - head - tail;
  return [
    ...lines.slice(0, head),
    { text: `… ${hidden} ${HIDDEN_MARK}`, tone: "show-all" },
    ...lines.slice(-tail),
  ];
}

/** Command and output detail: `head` command rows are never cut, and long output keeps its last rows. */
export function capToolOutput(lines: ToolDetailLine[], showAll: boolean, head: number): ToolDetailLine[] {
  const rows = lines.length - head;
  if (rows <= OUTPUT_TAIL + 2) return lines;
  if (showAll) return [...lines.slice(0, head), { text: `↑ showing all ${rows} lines · o show less`, tone: "show-less" }, ...lines.slice(head)];
  return [
    ...lines.slice(0, head),
    { text: `↑ ${rows - OUTPUT_TAIL} earlier lines · enter show all`, tone: "show-all" },
    ...lines.slice(-OUTPUT_TAIL),
  ];
}

const NOTICE = /^(?:\[(Nexus notice|Nexus recovery|Notification)|→ Background Shell Done:)/;
const closedTurns = signal<Record<string, boolean>>({});
// Layout and scroll state belong to the session that measured it. A height or
// offset from the root must never place the sticky header in a child session.
const rowHeights = signal<Record<string, number>>({});
const scrollY = signal<Record<string, number>>({});
/** The viewport height of each session's timeline; a switch must not reuse another's geometry. */
const viewH = signal<Record<string, number>>({});
const viewHOf = (sid: string) => viewH()[sid] ?? 0;
/** The list's real content height per session, as the last scroll event reported it. */
const contentH = signal<Record<string, number>>({});
const contentHOf = (sid: string) => contentH()[sid] ?? 0;
/** Whether that session's last scroll put it at the end (an unseen session opens there). */
const atEndOf = signal<Record<string, boolean>>({});
const sessionId = () => model.selected?.sessionId ?? "";
const heightKey = (sid: string, key: string) => `${sid}\u0000${key}`;
const scrollOf = (sid: string) => scrollY()[sid] ?? 0;
const setScroll = (sid: string, y: number) => scrollY.update((all) => all[sid] === y ? all : { ...all, [sid]: y });
const focusedBand = signal<string | null>(null);
/** The user message the rail marks and turn.prev/turn.next act from, per session. */
const selectedTurn = signal<Record<string, string | null>>({});
/** A phone's user message whose time, number, copy and fold controls a long press revealed. */
const revealedBand = signal<string | null>(null);
const LIST_PAD = 4;
/** Blank room under a running timeline: rows collapsing at the end (a finished thought) leave the view where it is. */
const STREAM_SLACK = 200;
const ROW_ESTIMATE = 72; // the list's estimatedItemSize, for rows not laid out yet
// The timeline's own scroll bar (Settings › Scroll bar): a quiet thumb shown
// while scrolling, then dimmed and hidden. The TUI draws the same cue in its
// right gutter for the same timings.
const scrollBar = signal<{ top: number; height: number } | null>(null);
const scrollBarFading = signal(false);
let scrollBarFade: ReturnType<typeof setTimeout> | undefined;
let scrollBarHide: ReturnType<typeof setTimeout> | undefined;
function hideScrollBar() {
  clearTimeout(scrollBarFade);
  clearTimeout(scrollBarHide);
  scrollBar.set(null);
  scrollBarFading.set(false);
}
function flashScrollBar(y: number, contentH: number, viewH: number) {
  clearTimeout(scrollBarFade);
  clearTimeout(scrollBarHide);
  if (!scrollBarOn() || viewH <= 0 || contentH <= viewH) {
    hideScrollBar();
    return;
  }
  const thumb = Math.max(8, Math.round((viewH * viewH) / contentH));
  const travel = Math.max(0, viewH - thumb);
  const top = Math.round((travel * Math.max(0, Math.min(y, contentH - viewH))) / Math.max(1, contentH - viewH));
  scrollBar.set({ top, height: thumb });
  scrollBarFading.set(false);
  scrollBarFade = setTimeout(() => scrollBarFading.set(true), motionDurations.scrollbar_visible_ms);
  scrollBarHide = setTimeout(() => { scrollBar.set(null); scrollBarFading.set(false); }, motionDurations.scrollbar_visible_ms + motionDurations.scrollbar_fade_ms);
}
effect(() => { if (!scrollBarOn()) hideScrollBar(); });

function open(key: string, fallback: boolean): boolean {
  const v = timelineOpen()[key];
  return v === undefined ? fallback : v;
}
function toggle(key: string, fallback: boolean) {
  const now = open(key, fallback);
  timelineOpen.update((o) => ({ ...o, [key]: !now }));
}
function toggleFold(key: string) {
  closedTurns.update((o) => ({ ...o, [key]: !(o[key] ?? false) }));
}

/**
 * The target of a patch for a one-line arg: the path of the first `*** Update|Add|Delete File: <path>`
 * header (trimmed), plus ` +N file(s)` when the patch names more than one distinct path. `null` when
 * the text has no such header.
 */
export function patchArg(patch: string): string | null {
  const paths: string[] = [];
  for (const m of patch.matchAll(/^\s*\*\*\* (?:Update|Add|Delete) File:[ \t]*(.+?)[ \t]*$/gm)) {
    if (!paths.includes(m[1])) paths.push(m[1]);
  }
  if (!paths.length) return null;
  return paths.length > 1 ? `${paths[0]} +${paths.length - 1} file${paths.length === 2 ? "" : "s"}` : paths[0];
}
function preview80(line: string): string {
  const chars = [...line];
  return chars.length > 80 ? `${chars.slice(0, 80).join("")}...` : line;
}
/** A row's argument: which field names the call, by tool, as the TUI's `tool_summary`. */
function toolArg(name: string, args: string | undefined): string {
  let o: any;
  try { o = JSON.parse(args ?? "null"); } catch { return ""; }
  if (!o || typeof o !== "object") return "";
  const first = (v: unknown) => typeof v === "string" ? (v.split(/\r?\n/)[0] ?? "") : "";
  const str = (v: unknown) => typeof v === "string" ? v : "";
  switch (name) {
    case "edit": case "write": case "read": return str(o.path);
    case "patch": return typeof o.patch === "string" ? patchArg(o.patch) ?? "" : "";
    case "bash": return preview80(first(o.command));
    case "code": return "";
    case "firecrawl": return [str(o.action), str(o.url)].filter(Boolean).join(" ");
    case "ask": return str(o.questions?.[0]?.question);
    case "fork": return preview80(first(o.title) || first(o.prompt));
    case "browser_exec": return preview80((str(o.code).split(/\r?\n/).find((l) => l.trim()) ?? "").trim());
    case "browser_screenshot": return o.full === true ? "full page" : "";
    default: return str(o.pattern ?? o.path ?? o.query ?? o.url ?? o.name);
  }
}
/** The code from a bash result's `[exit code N]` status line (after an optional cwd line). */
function bashExit(output: string | undefined): number | undefined {
  for (const line of (output ?? "").split("\n").slice(0, 2)) {
    const m = line.match(/^\[exit code (-?\d+)\]/);
    if (m) return Number(m[1]);
  }
  return undefined;
}
const capitalize = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
function firstLine(s: string): string {
  return (s.split("\n").find((l) => l.trim().length > 0) ?? "").trim();
}

/** One-line previews drop raw Markdown emphasis (`**bold**`, `_italic_`, `~~gone~~`). */
export function stripEmphasis(text: string): string {
  return text
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/__([^_]+)__/g, "$1")
    .replace(/~~([^~]+)~~/g, "$1")
    .replace(/\*([^*]+)\*/g, "$1")
    .replace(/(^|[^\p{L}\p{N}])_([^_]+)_(?=$|[^\p{L}\p{N}])/gu, "$1$2");
}

/** Core's old notice text: `Sub agent ses_… (agent build) finished.` */
export function parseSubagentNotice(text: string): { sessionId: string; agent: string; state: SubagentNotice["state"] } | null {
  if (!text.startsWith("[Notification: sub agent finished]")) return null;
  const line = text.split("\n").slice(1).map((l) => l.trim()).find(Boolean);
  if (!line) return null;
  const m = /^Sub agent (\S+) \(([^)]+)\) (finished|failed:|was interrupted by the user)/.exec(line);
  if (!m) return null;
  const state = m[3] === "finished" ? "finished" : m[3] === "failed:" ? "failed" : "interrupted";
  const label = m[2].startsWith("agent ") ? m[2].slice(6) : m[2];
  return { sessionId: m[1], agent: label, state } as const;
}

/** Structured Core metadata first; an older notice falls back to its text and the child session. */
export function subagentNoticeOf(msg: Message, text: string): SubagentNotice | null {
  const meta = msg.notices?.find((n) => n.kind === "subagent");
  const parsed = meta ? null : parseSubagentNotice(text);
  if (!meta && !parsed) return null;
  const sessionId = meta?.session_id || parsed!.sessionId;
  const agent = meta?.agent || parsed!.agent;
  const state = (meta?.state || parsed!.state) as SubagentNotice["state"];
  const child = model.sessions.get(sessionId);
  const title = meta?.title || child?.title || "";
  const ref = meta?.model || child?.model || "";
  const effort = meta?.effort || child?.effort || "";
  const modelRef = effort && !["default", "none"].includes(effort) && ref ? `${ref}/${effort}` : ref;
  const duration = typeof meta?.duration === "number"
    ? fmtDuration(meta.duration)
    : child ? fmtDuration(Math.max(0, child.updated - child.created)) : "";
  return { sessionId, agent, title, model: modelRef, duration, state, known: !!child };
}
function fmtCount(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 100_000) return `${Math.round(n / 1000)}K`;
  if (n >= 1000) return `${(n / 1000).toFixed(1)}K`;
  return String(n);
}
function bareModel(ref: string): string { return ref.split("/").at(-1) ?? ref; }
/** The catalog's name for a model, else its bare id (as the TUI does). */
function modelName(ref: string): string {
  const name = catalogModel(ref, true)?.name;
  return typeof name === "string" && name ? name : bareModel(ref);
}
function effectiveModelRef(): string {
  const s = viewed();
  return s?.model ? String(s.model) : "";
}
function catalogModel(ref: string, matchBareId = false): any | undefined {
  const models = modelCatalog();
  return models.find((entry) => entry.ref === ref)
    ?? (matchBareId ? models.find((entry) => bareModel(String(entry.ref ?? "")) === bareModel(ref)) : undefined);
}
/** Durations: `0.4s`, `4.2s`, `12s`, `1m 05s`, `1h 02m`. Never `<1 s`. */
export function fmtDuration(s: number): string {
  if (!isFinite(s) || s < 0) s = 0;
  if (s < 9.95) return `${s.toFixed(1)}s`;
  const whole = Math.round(s);
  if (s < 59.5) return `${whole}s`;
  if (s < 3599.5) return `${Math.floor(whole / 60)}m ${String(whole % 60).padStart(2, "0")}s`;
  return `${Math.floor(whole / 3600)}h ${String(Math.floor((whole % 3600) / 60)).padStart(2, "0")}m`;
}
/** A stored timestamp as a local clock time; empty when it is missing or unparsable (the TUI's `local_clock`). */
function clock(sec: number | string | null | undefined): string {
  const at = typeof sec === "string" ? Number(sec) : sec;
  if (typeof at !== "number" || !Number.isFinite(at) || at <= 0) return "";
  return clockTime(new Date(at * 1000));
}
/** The TUI's delivery tags: the start of a queued turn and a steer inside one, never Core's raw enum. */
function deliveryTags(delivery?: string | null): string[] {
  return delivery === "steer" || delivery === "queued" ? [delivery] : [];
}
/** A child session's model and effort, as its card names them (`model/effort`). */
function childModel(child: any): string {
  const model = typeof child?.model === "string" && child.model && child.model !== "default" ? child.model : "";
  const effort = typeof child?.effort === "string" && child.effort !== "none" && child.effort !== "default" ? child.effort : "";
  return [model, effort].filter(Boolean).join("/");
}
/** Thinking seconds per assistant message: only when one completed request produced that message. */
function text(m: Message): string {
  const labelled = m.parts.some((p) => p.type === "text" && p.collapsed && p.label !== undefined);
  const parts = m.parts.filter((p, i) => p.type === "text" && !(m.role === "user" && p.collapsed === true && p.label === undefined) && !(m.role === "user" && !labelled && /^\[Image [A-Z]\]$/.test(p.text ?? "") && m.parts[i + 1]?.type === "image")).map((p) => m.role === "user" && p.collapsed && p.label !== undefined ? `[${p.label}]` : p.text ?? "");
  // A user prompt's text parts are the pieces around its pastes and images, not paragraphs.
  return parts.join(m.role === "user" ? "" : "\n");
}
/** The collapsed pastes of a user message, as clickable markers. */
function pastesOf(m: Message): { marker: string; text: string }[] {
  return m.parts.filter((p) => p.type === "text" && p.collapsed === true && p.label === undefined).map((p) => ({ marker: pasteLabel(p.text ?? ""), text: p.text ?? "" }));
}

function inlineParts(m: Message): { text: string; label?: string }[] {
  const labelled = m.parts.some((p) => p.type === "text" && p.collapsed && p.label !== undefined);
  return m.parts.flatMap((p, i) => p.type !== "text" || (p.collapsed && p.label === undefined) || (!labelled && /^\[Image [A-Z]\]$/.test(p.text ?? "") && m.parts[i + 1]?.type === "image") ? [] : [{ text: p.text ?? "", ...(p.collapsed && p.label !== undefined ? { label: p.label } : {}) }]);
}

/** `kind: message`, or the message alone (first letter capitalized) when it already says the kind. */
export function errorText(kind: unknown, message: unknown): string {
  const k = String(kind ?? "error");
  const msg = String(message ?? "");
  if (!msg) return k;
  if (msg.toLowerCase().includes(k.toLowerCase())) return msg.charAt(0).toUpperCase() + msg.slice(1);
  return `${k}: ${msg}`;
}
/** An approval or question the Manager answered on the user's words: what was decided, `via Manager`, and what it heard. */
function viaManager(what: "approval" | "question", d: any, key: string, label: string): Extract<Row, { kind: "diag" }> {
  const outcome = d.outcome === "cancelled" ? "cancelled"
    : what === "question" ? "answered" : d.allow === false || d.outcome === "denied" ? "denied" : "approved";
  const heard = typeof d.heard === "string" && d.heard.trim() ? `heard “${d.heard.trim()}”` : undefined;
  return { key, kind: "diag", label, text: `${what} ${outcome} ${WORDS.via}`, detail: heard, tone: outcome === "denied" ? "warning" : "info" };
}
const DIAG_TYPES = new Set(["session.error", "retry_scheduled", "retry_started", "retry_exhausted", "turn.recovered", "session.directory_changed", "session.notified", "permission.replied", "question.replied"]);
export function diag(e: CoreEvent): Extract<Row, { kind: "diag" }> | null {
  const d = e.data ?? {};
  const k = `ev-${e.id}`;
  const label = roles.diagnostic.label;
  switch (e.type) {
    case "session.error": return { key: k, kind: "diag", label, text: errorText(d.kind, d.message), detail: d.status ? `HTTP ${d.status}` : undefined, tone: d.kind === "interrupted" ? "warning" : "error" };
    case "turn.recovered": return { key: k, kind: "diag", label, text: `turn ${d.outcome ?? "interrupted"}: ${d.reason ?? "daemon restarted"}`, tone: "warning" };
    case "session.directory_changed": return { key: k, kind: "diag", label, text: `directory changed: ${d.from ?? ""} → ${d.to ?? ""}`, tone: "info" };
    case "session.notified": return { key: k, kind: "diag", label, text: `child finished: ${d.from ?? "child"}`, tone: "info" };
    case "permission.replied": if (d.origin === "manager") return viaManager("approval", d, k, label);
      return d.outcome === "cancelled" ? { key: k, kind: "diag", label, text: "approval cancelled: interrupted", tone: "warning" } : null;
    case "question.replied": if (d.origin === "manager") return viaManager("question", d, k, label);
      return d.outcome === "cancelled" ? { key: k, kind: "diag", label, text: "question cancelled: interrupted", tone: "warning" } : null;
    default: return null;
  }
}

/** A closed turn's retry, error and recovery rows, from its summary (never from stored events). */
export function summaryDiags(t: TurnSummary): { t: number; row: Extract<Row, { kind: "diag" }> }[] {
  if (t.status === "running") return [];
  const label = roles.diagnostic.label;
  const out: { t: number; row: Extract<Row, { kind: "diag" }> }[] = [];
  if (t.error) {
    const e = t.error;
    out.push({ t: t.finished ?? t.started, row: { key: `error-${t.id}`, kind: "diag", label, text: errorText(e.kind, e.message), detail: e.status ? `HTTP ${e.status}` : undefined, tone: e.kind === "interrupted" ? "warning" : "error" } });
  }
  if (t.recovery === "done") {
    out.push({ t: (t.finished ?? t.started) + 0.00005, row: { key: `recovered-${t.id}`, kind: "diag", label, text: `turn ${t.status}: recovered after a daemon restart`, tone: "warning" } });
  }
  return out;
}

type TurnMeta = {
  n: number; start: number; end: number; startTime: number; endTime: number; finishedTime?: number | null;
  input: number; cached: number; output: number; reasoning: number; steps: number;
  /** Finished requests that reported no usage, and requests with usage known. */
  unknown: number; known: number;
  tools: number; models: string[]; stop?: string; error?: { kind: string; message: string };
  /** The turn's summaries: the loop ended it, Core's status, and whether any summary exists. */
  endEvent: boolean; status?: string; summarized: boolean;
  followed: boolean; running: boolean;
};
/**
 * One meta per user message (the turn header): the summaries of Core turns that start in its
 * message range (continuations and notice turns join the user turn they follow), and the live
 * scratch for the newest one.
 */
/** A real user prompt opens a turn; notices, delivered steers and handoffs belong to the turn around them (the TUI's `is_turn_start`). */
function isTurnStart(m: Message): boolean {
  return m.role === "user" && m.delivery !== "steer" && m.delivery !== "handoff" && !NOTICE.test(text(m));
}

/** The copy format is shared with the terminal client; tool outputs are matched by call id. */
export function copyTurn(messages: Message[]): { copy: string; copyAll: string } {
  const results = new Map<string, string>();
  for (const msg of messages) for (const p of msg.parts) {
    if (p.type === "tool_result" && p.call_id) results.set(p.call_id, p.output ?? "");
  }
  const sections: string[] = [];
  let copy = "";
  const fence = (body: string) => {
    let count = 3;
    for (const match of body.matchAll(/`+/g)) count = Math.max(count, match[0].length + 1);
    const marks = "`".repeat(count);
    return `${marks}\n${body}\n${marks}`;
  };
  for (const msg of messages) {
    if (msg.role === "user") {
      const body = msg.parts.filter((p) => p.type === "text").map((p) => p.text ?? "").join("\n");
      if (body) sections.push(`## User\n\n${body}`);
    } else if (msg.role === "assistant") {
      const body = msg.parts.filter((p) => p.type === "text").map((p) => p.text ?? "").join("\n");
      if (body) copy = body;
      let pending: string[] = [];
      const flush = () => { if (pending.length) sections.push(`## Assistant\n\n${pending.join("\n")}`); pending = []; };
      for (const part of msg.parts) {
        if (part.type === "text" && part.text) pending.push(part.text);
        if (part.type === "tool_call") {
          flush();
          sections.push(`## Tool: ${part.name ?? "tool"}\n\n### Arguments\n\n${fence(part.arguments ?? "")}\n\n### Output\n\n${fence(results.get(part.id ?? "") ?? "")}`);
        }
      }
      flush();
    }
  }
  return { copy, copyAll: sections.join("\n\n") };
}

export function copyActionReveal(touchDevice: boolean, group: "table" | "footer"): string {
  if (touchDevice) return "";
  return group === "table"
    ? "opacity-0 group-hover/table:opacity-100 group-focus-within/table:opacity-100 focus:opacity-100"
    : "opacity-0 group-hover/footer:opacity-100 group-focus-within/footer:opacity-100";
}

export function tableTsv(table: TextViewTable): string {
  const plain = (items: TextViewInline[]): string => items.map((item): string => {
    if ("content" in item && item.content) return plain(item.content);
    if ("text" in item) return item.text ?? "";
    if (item.type === "code") return item.code;
    if (item.type === "image") return item.alt ?? "";
    if (item.type === "math") return item.tex;
    if (item.type === "break") return " ";
    if (item.type === "footnoteReference") return item.label;
    return "";
  }).join("");
  return [table.head, ...(table.rows ?? [])].map((row) => row.map((cell) => plain(cell.content).replace(/[\t\r\n]/g, " ")).join("\t")).join("\n");
}
function turnMeta(msgs: Message[], turns: TurnSummary[], scratch: CoreEvent[], busy: boolean): TurnMeta[] {
  const starts: number[] = [];
  msgs.forEach((m, i) => { if (m.role === "user" && !NOTICE.test(text(m)) && !(m.delivery === "steer" && starts.length) && m.delivery !== "handoff") starts.push(i); });
  return starts.map((start, n) => {
    const end = n + 1 < starts.length ? starts[n + 1] : msgs.length;
    const window = msgs.slice(start, end);
    const last = n + 1 === starts.length;
    const group = turnsIn(turns, msgs[start].seq, last ? Infinity : msgs[starts[n + 1]].seq);
    const reqs = groupRequests(group, last ? scratch : null);
    const sum = sumUsage(reqs);
    const newest = group.at(-1);
    const meta: TurnMeta = {
      n, start, end, startTime: msgs[start].created, endTime: window.length ? window[window.length - 1].created : msgs[start].created, finishedTime: newest?.finished,
      input: sum.input, cached: sum.cached, output: sum.output, reasoning: sum.reasoning, unknown: sum.unknown, known: sum.known,
      steps: 0, tools: 0, models: [], endEvent: !!newest?.ended, status: newest?.status, summarized: group.length > 0,
      followed: !last, running: busy && last,
    };
    for (const t of group) {
      meta.steps += Math.max(t.steps ?? 0, (t.requests ?? []).length);
      if (t.finished) meta.endTime = Math.max(meta.endTime, t.finished);
    }
    for (const r of reqs) {
      const model = r.model ? modelName(r.model) : null;
      if (model && !meta.models.includes(model)) meta.models.push(model);
      if (!r.running) meta.endTime = Math.max(meta.endTime, r.time);
    }
    if (newest?.ended?.stop) meta.stop = newest.ended.stop;
    if (newest?.error) meta.error = { kind: String(newest.error.kind ?? "error"), message: String(newest.error.message ?? "") };
    if (last) {
      // The running turn's error arrives live, before its summary.
      for (const e of scratch) if (e.type === "session.error") meta.error = { kind: e.data?.kind ?? "error", message: e.data?.message ?? "" };
    }
    const ids = new Set<string>();
    for (const m of window) for (const p of m.parts) if (p.type === "tool_call" && p.id) ids.add(p.id);
    meta.tools = ids.size;
    return meta;
  });
}
function statusOf(t: TurnMeta): TurnStatus {
  if (t.running) return "running";
  if (t.error && t.error.kind !== "interrupted") return "error";
  if (t.stop === "max_steps") return "step_limit";
  // No summary (older than the floor, or not loaded): nothing says it was cut off.
  if (t.stop || t.endEvent || t.followed || t.status === "completed" || !t.summarized) return "done";
  return "interrupted";
}
/** The status mark on a folded user band (no status word anywhere in the footer). */
function turnGlyph(s: TurnStatus): keyof typeof statusGlyphs | undefined {
  return s === "running" ? "running" : s === "done" ? "done" : s === "error" ? "error" : s === "interrupted" ? "interrupted" : undefined;
}

/** What one `lines` range of an edit does (TUI: `Diff::from_lines` in `diff.rs` writes the same words). */
export function lineRangeTitle(r: { start: number; end: number; text?: string }): string {
  if (r.end === r.start - 1) return `insert before line ${r.start}`;
  return `${r.text ? "replace" : "delete"} lines ${r.start}–${r.end}`;
}
/** The `+`/`-`-toned detail lines of an exact unified diff from Core (its file header is dropped by `diffItems`). */
function exactDiffLines(diff: string): ToolDetailLine[] {
  return detailLines(diff).map((l) => ({
    text: l,
    tone: l.startsWith("+") && !l.startsWith("+++") ? "add" : l.startsWith("-") && !l.startsWith("---") ? "del" : l.startsWith("@@") ? "info" : "plain",
  }));
}

function diffCounts(args: string | undefined, exact?: string): Diff | null {
  if (exact) {
    let add = 0, del = 0;
    for (const l of exactDiffLines(exact)) { if (l.tone === "add") add++; else if (l.tone === "del") del++; }
    return { add, del };
  }
  if (!args) return null;
  try {
    const o = JSON.parse(args);
    if (Array.isArray(o.lines)) {
      let add = 0, del = 0;
      for (const r of o.lines) { add += detailLines(String(r.text ?? "")).length; del += Math.max(0, r.end - r.start + 1); }
      return { add, del };
    }
    if (typeof o.patch === "string") {
      let add = 0, del = 0;
      for (const l of o.patch.split("\n")) {
        if (l.startsWith("+") && !l.startsWith("+++")) add++;
        else if (l.startsWith("-") && !l.startsWith("---")) del++;
      }
      return { add, del };
    }
    if (typeof o.content === "string") return { add: detailLines(o.content).length, del: 0 };
    const oldS = (o.old_string ?? o.old ?? "") as string;
    const newS = (o.new_string ?? o.new ?? "") as string;
    return { add: detailLines(newS).length, del: detailLines(oldS).length };
  } catch { return null; }
}
function detailLines(value: string): string[] {
  if (!value) return [];
  const lines = value.split(/\r\n|\n/);
  if (lines[lines.length - 1] === "") lines.pop();
  return lines;
}
/** A command's first rows, ahead of its output: `$ cmd`, then a continuation. */
function commandRows(name: string, args: string | undefined): ToolDetailLine[] {
  if (name !== "bash" && name !== "code" && name !== "fork") return [];
  let command: unknown;
  try { const o = JSON.parse(args ?? "{}"); command = name === "bash" ? o.command : name === "fork" ? o.prompt : o.code; } catch { return []; }
  if (typeof command !== "string") return [];
  const lines = detailLines(command);
  return lines.slice(0, COMMAND_ROWS).map((line, i) => ({
    text: `${i === 0 && name === "bash" ? "$ " : "  "}${line}${i + 1 === COMMAND_ROWS && lines.length > COMMAND_ROWS ? " …" : ""}`,
    tone: "command" as const,
  }));
}
/** Claude's own subagent nested in its calling tool's card (external worker), read-only. */
export function sidechainLines(side: any): ToolDetailLine[] {
  if (!side || !Array.isArray(side.entries)) return [];
  const clip = (text: unknown, limit: number) => {
    const line = String(text ?? "").split("\n")[0].trim();
    const chars = Array.from(line);
    return chars.length > limit ? `${chars.slice(0, limit - 1).join("")}…` : line;
  };
  const head = ["Claude subagent", side.agent_type ? clip(side.agent_type, 60) : "", side.description ? clip(side.description, 60) : "", side.finished === true ? "" : "not finished when the turn ended"].filter(Boolean);
  const out: string[] = [`╭ ${head.join(" · ")}`];
  for (const e of side.entries) {
    if (e.kind === "prompt") out.push(`│ prompt: ${clip(e.text, 110)}`);
    else if (e.kind === "text") out.push(`│ ${clip(e.text, 120)}`);
    else if (e.kind === "tool") out.push(`│ ${e.name ?? ""} ${clip(e.input, 100)}`);
    else if (e.kind === "result") out.push(`│ → ${e.error === true ? "error: " : ""}${clip(e.output, 110)}`);
  }
  if (side.clipped === true) out.push("│ … later entries were not recorded");
  out.push("╰ read-only; Nexus did not run these tools");
  return out.map((text) => ({ text, tone: "muted" as const }));
}

export function detailOf(name: string, args: string | undefined, output: string | undefined, raw: boolean, failed = false, error?: string, finished = output !== undefined, side?: unknown, diff?: string): ToolDetailLine[] {
  const outputTone = "plain" as const;
  if (raw) {
    const lines = detailLines(args ?? "").map((l) => ({ text: l, tone: "plain" as const }));
    return [...lines, ...detailLines(output ?? "").map((l) => ({ text: l, tone: outputTone }))];
  }
  if ((name === "edit" || name === "patch") && diff) return exactDiffLines(diff);
  if (name === "edit" || name === "patch") {
    try {
      const o = JSON.parse(args ?? "{}");
      if (Array.isArray(o.lines)) {
        const out: ToolDetailLine[] = [];
        for (const r of o.lines) {
          out.push({ text: `@@ ${lineRangeTitle(r)}`, tone: "info" });
          for (const l of detailLines(String(r.text ?? ""))) out.push({ text: `+${l}`, tone: "add" });
        }
        return out;
      }
      if (typeof o.patch === "string") {
        return detailLines(o.patch).map((l: string) => ({
          text: l,
          tone: l.startsWith("+") && !l.startsWith("+++") ? "add" : l.startsWith("-") && !l.startsWith("---") ? "del" : l.startsWith("@@") ? "info" : "plain",
        }));
      }
      const out: { text: string; tone: "add" | "del" | "info" }[] = [{ text: `@@ ${o.path ?? ""}`, tone: "info" }];
      for (const l of detailLines(String(o.old_string ?? o.old ?? ""))) out.push({ text: `-${l}`, tone: "del" });
      for (const l of detailLines(String(o.new_string ?? o.new ?? ""))) out.push({ text: `+${l}`, tone: "add" });
      return out;
    } catch { /* fall through to the output */ }
  }
  if (name === "write") {
    try {
      const o = JSON.parse(args ?? "{}");
      const out: { text: string; tone: "add" | "info" }[] = [{ text: `+ ${o.path ?? ""}`, tone: "info" }];
      for (const l of detailLines(String(o.content ?? ""))) out.push({ text: `+${l}`, tone: "add" });
      return out;
    } catch { /* fall through */ }
  }
  if (name === "code") {
    try {
      const code = JSON.parse(args ?? "{}").code;
      const lines = typeof code === "string" ? detailLines(code).map((text) => ({ text: `  ${text}`, tone: "command" as const })) : [];
      return [...lines, ...(output || error ? [{ text: "Output hidden · raw to view", tone: "muted" as const }] : [])];
    } catch { /* fall through */ }
  }
  const head = commandRows(name, args);
  if (finished) return [...head, ...detailLines(output ?? "").map((l) => ({ text: l, tone: outputTone })), ...sidechainLines(side)];
  return [...head, error ? { text: error, tone: "plain" as const } : { text: "no output", tone: "muted" as const }];
}

function buildStableRows(): Row[] {
  m();
  const sel = model.selected;
  if (!sel) return [];
  const results = new Map<string, Part>();
  for (const msg of sel.messages) for (const p of msg.parts) if (p.type === "tool_result" && p.call_id) results.set(p.call_id, p);
  const traces = toolTimes(sel.turns, sel.scratch);
  const waiting = new Set([...model.approvals.values(), ...model.questions.values()].map((a: any) => a.call_id));
  // Approval replies name approvals, not calls, so join the live records; a stored denial is the result the model received.
  const approvalCalls = new Map<string, string>();
  const denied = new Set<string>();
  for (const e of sel.scratch) {
    const d: any = e.data;
    if (e.type === "permission.asked" && d?.id && d?.call_id) approvalCalls.set(d.id, d.call_id);
    if (e.type === "permission.replied" && d?.outcome === "denied" && approvalCalls.has(d.id)) denied.add(approvalCalls.get(d.id)!);
  }
  for (const [id, res] of results) if (res.is_error && res.output === DECLINED) denied.add(id);
  const busy = viewed()?.status === "busy";
  const metas = turnMeta(sel.messages, sel.turns, sel.scratch, busy);
  const sid = sel.sessionId;
  // Child session id -> the last `message_session` call that re-rendered its card (TUI parity).
  const followups = new Map<string, string>();
  for (const msg of sel.messages) {
    if (msg.role !== "assistant") continue;
    for (const p of msg.parts) {
      if (p.type === "tool_call" && p.name === "message_session") {
        try {
          const a = JSON.parse(p.arguments ?? "{}");
          if (typeof a.session === "string" && p.id) followups.set(a.session, p.id);
        } catch {}
      }
    }
  }
  const rows: { t: number; r: Row[] }[] = [];

  // Starting context, before the first turn.
  if (sel.starting) {
    const s = sel.starting;
    const session = viewed();
    const { sections, total } = session?.worker ? zmxSections(session.worker) : startingSections(s, disabledOf(session), { skills: session?.skills, mcp: session?.mcp });
    const ref = effectiveModelRef();
    const rawWindow = Number(catalogModel(ref)?.context);
    const window = Number.isFinite(rawWindow) && rawWindow > 0 ? rawWindow : undefined;
    rows.push({
      t: -1,
      r: [{
        key: `context-${sid}`, kind: "context",
        reconstructed: s.origin === "reconstructed",
        sections, total, window, worktree: worktreeStatus(session),
      }],
    });
  }

  let turnAt = 0;
  let turnStart = 0;
  let foldedTurn = false;
  // A fork's first `inherited` messages were copied from its parent: their rows fold under one block.
  const fork = model.sessions.get(sid)?.fork;
  const inheritedCount = fork && fork.inherited > 0 ? fork.inherited : 0;
  const inheritedKeys = new Set<string>();
  for (const [mi, msg] of sel.messages.entries()) {
    const out: Row[] = [];
    const before = rows.length;
    const inherited = inheritedCount > 0 && isInherited(msg, mi, inheritedCount);
    const mark = () => { if (inherited) for (const x of rows.slice(before)) for (const r of x.r) inheritedKeys.add(r.key); };
    if (msg.role === "user") {
      const body = text(msg);
      if (msg.delivery === "handoff") {
        const { from, summary } = handoffParts(body);
        out.push({ key: msg.id, kind: "handoff", from, summary, time: clock(msg.created) });
      } else if (NOTICE.test(body)) {
        const subagent = subagentNoticeOf(msg, body);
        out.push({
          key: msg.id, kind: "notice", text: body, subagent: subagent ?? undefined,
          label: subagent ? "Subagent done" : body.startsWith("[Nexus recovery") ? roles.diagnostic.label : roles.context_notice.label,
          tone: body.startsWith("[Nexus recovery") ? "warning" : "info",
        });
      } else {
        // A delivered steer is a message inside the running turn, not a new turn.
        const steer = msg.delivery === "steer" && turnAt > 0;
        const n = steer ? turnAt - 1 : turnAt;
        const meta = metas[n] ?? metas[metas.length - 1];
        if (!steer) { turnStart = mi; turnAt += 1; }
        const key = `turn:${sid}:${n}`;
        const folded = closedTurns()[key] ?? false;
        foldedTurn = folded;
        out.push({
          key: msg.id, kind: "user", delivery: msg.delivery, origin: msg.origin, images: msg.parts.filter((p) => p.type === "image") as any, pastes: pastesOf(msg), inline: inlineParts(msg), n: n + 1, time: clock(msg.created), text: body, turnKey: key, folded,
          tools: meta?.tools ?? 0, duration: meta ? fmtDuration(meta.endTime - meta.startTime) : "",
          status: meta ? statusOf(meta) : "running",
        });
        if (folded) { rows.push({ t: msg.created, r: out }); mark(); continue; }
      }
    } else if (msg.role === "assistant") {
      if (foldedTurn) { rows.push({ t: msg.created, r: out }); mark(); continue; }
      msg.parts.forEach((p, i) => {
        const key = `${msg.id}-${i}`;
        if (p.type === "text" && (p.text ?? "").trim()) out.push({ key, kind: "assistant", text: p.text ?? "" });
        else if (p.type === "reasoning") {
          const summary = p.summary ?? "";
          out.push({ key, kind: "reasoning", text: summary, encrypted: !summary.trim(), open: !!summary.trim() && open(`reason:${key}`, false) });
        } else if (p.type === "tool_call") {
          const id = p.id ?? key;
          // A `fork` is a minor task run like a tool call: it is a tool row (below), not a child card.
          if (p.name === "session" || p.name === "message_session") {
            let a: any = {};
            try { a = JSON.parse(p.arguments ?? "{}"); } catch {}
            const follow = p.name === "message_session";
            const child = follow ? model.sessions.get(a.session) : model.childForCall(sid, id);
            const res = results.get(id);
            const latest = child ? followups.get(child.id) : undefined;
            const stale = child ? (follow ? latest !== id : latest !== undefined) : false;
            const waits = child ? [...model.approvals.values(), ...model.questions.values()].some((w) => w.session_id === child.id) : false;
            const running = !stale && (child ? model.running.has(child.id) || child.status === "busy" : false);
            const background = follow || a.wait === false || res?.output?.startsWith("Started sub agent ") === true;
            // A background start returns at once with a start notice, not the outcome: the row follows the child until it stops.
            const done = res && !(background && running && !res.is_error) ? res : undefined;
            const failure = done?.is_error ? (firstLine(done.output ?? "").split("failed:").at(-1) ?? "").trim() : "";
            const liveSince = running && child && child.created > 0 ? child.created : undefined;
            const meta = child ? [child.worker?.label, childModel(child), !running && child.created > 0 ? fmtDuration(child.updated - child.created) : ""].filter(Boolean).join(" · ") : "";
            const key = `child:${id}`;
            const title = (follow ? "" : a.title || firstLine(a.prompt ?? "")) || child?.title || "";
            out.push({
              key, kind: "child", childId: child?.id, agent: child?.fork || a.agent === "fork" ? "fork" : child?.agent ?? a.agent ?? "child",
              title: title.length > 48 ? `${title.slice(0, 47)}…` : title,
              state: running && !waits && !done ? "running" : done ? "done" : "idle", background: background && !follow, stale, meta, liveSince,
              outcome: done?.is_error ? (failure ? `failed ${failure.length > 60 ? `${failure.slice(0, 59)}…` : failure}` : "failed") : waits && !done ? "waiting for input" : "",
            });
          } else {
            const res = results.get(id);
            const tr = traces.get(id);
            const isDenied = denied.has(id);
            const state: "running" | "done" | "error" | "waiting" | "denied" = waiting.has(id) ? "waiting" : isDenied ? "denied"
              : res?.is_error || tr?.isError ? "error" : res || tr?.end || !busy ? "done" : "running";
            const name = p.name ?? "tool";
            const isEdit = name === "edit" || name === "patch" || name === "write";
            const counts = isEdit && state !== "error" && state !== "denied" ? diffCounts(p.arguments, (res as any)?.diff || undefined) : null;
            let summary = "";
            let args: any = {};
            try { args = JSON.parse(p.arguments ?? "{}") ?? {}; } catch {}
            if (state === "waiting" || state === "denied" || state === "error" || name === "bash") summary = "";
            else if (name === "edit" || name === "patch") summary = counts ? `+${counts.add} −${counts.del}` : "";
            else if (name === "write") summary = typeof args.content === "string" ? `+${detailLines(args.content).length}` : "";
            else if (name === "read") { if (res) { const n = detailLines(res.output ?? "").length; summary = `${n} line${n === 1 ? "" : "s"}`; } }
            else if (name === "ask" && Array.isArray(args.questions) && args.questions.length) summary = "question";
            const media = ((res as any)?.media ?? []).filter((x: any) => /^image\//.test(x?.mime ?? ""));
            if (media.length && !waiting.has(id)) summary = [summary, `${media.length} image${media.length === 1 ? "" : "s"}`].filter(Boolean).join(" · ");
            const seconds = tr?.start !== undefined && tr?.end !== undefined ? tr.end - tr.start : undefined;
            const key = `tool:${id}`;
            const rawOpen = open(`${key}:raw`, false);
            const showAll = toolOutputAll()[key] ?? false;
            const detailLevel = timelineDetail();
            const head = detailLevel === "high" ? HIGH_HEAD : DETAIL_HEAD;
            const tail = detailLevel === "high" ? HIGH_TAIL : DETAIL_TAIL;
            const failed = state === "error";
            const allDetail = detailOf(name, p.arguments, res?.output, rawOpen, failed, tr?.error, !!res, (res as any)?.raw?.sidechain, (res as any)?.diff || undefined);
            // Output keeps its command rows and last rows; a diff or the raw view keeps a head and a tail.
            const tailCap = !rawOpen && !isEdit && name !== "code";
            const commandHead = tailCap ? commandRows(name, p.arguments).length : 0;
            const clipped = tailCap ? allDetail.length - commandHead > OUTPUT_TAIL + 2 : allDetail.length > head + tail + 20;
            const capped = tailCap ? capToolOutput(allDetail, showAll, commandHead) : capToolDetail(allDetail, showAll, head, tail);
            const detail: ToolDetailLine[] = !tailCap && clipped && showAll
              ? [{ text: `↑ showing all ${allDetail.length} lines · o show less`, tone: "show-less" }, ...capped]
              : capped;
            const exitCode = name === "bash" ? bashExit(res?.output) : undefined;
            const forkId = name === "fork" ? model.childForCall(sid, id)?.id : undefined;
            out.push({
              key, kind: "tool", id, name, arg: toolArg(name, p.arguments), summary, forkId,
              editFile: isEdit ? (typeof args.path === "string" ? args.path : id) : undefined,
              exit: exitCode !== undefined && exitCode !== 0 ? exitCode : undefined,
              errorLine: failed ? preview80(firstLine(res?.output ?? "")) : undefined,
              tone: counts ? (counts.add >= 0 ? "accent" : "info") : "info",
              state, duration: name === "bash" && seconds !== undefined && seconds >= 1 ? fmtDuration(seconds) : undefined, seconds,
              diff: counts ?? undefined, output: res?.output,
              detail,
              raw: rawOpen ? JSON.stringify({ arguments: p.arguments ?? "", output: res?.output ?? "" }, null, 2) : "",
              open: open(key, detailLevel === "high"), clipped, showAll, media,
            });
          }
        }
      });
    } // tool-role messages are shown through their call's row
    rows.push({ t: msg.created, r: out });
    // A turn's footer belongs after its last message.
    if (turnAt > 0 && (msg === sel.messages[sel.messages.length - 1] || (() => { const next = sel.messages[sel.messages.indexOf(msg) + 1]; return !!next && isTurnStart(next); })())) {
      const meta = metas[turnAt - 1];
      // A running turn has no footer: it appears only once the turn is done, as in the TUI.
      if (meta && !foldedTurn && !meta.running) {
        const v = viewed();
        const segments: { text: string }[] = [];
        if (meta.models.length) segments.push({ text: meta.models.join(" → ") });
        else if (v?.model && String(v.model) !== "default") segments.push({ text: modelName(String(v.model)) });
        segments.push({ text: `${meta.tools} tool${meta.tools === 1 ? "" : "s"}` });
        if (meta.known > 0) {
          // Unknown usage is never counted as zero: the total says it is a floor.
          segments.push({ text: `${fmtCount(meta.input)}i` });
          segments.push({ text: `${fmtCount(meta.output)}o` });
          segments.push({ text: `${fmtCount(meta.reasoning)}r` });
          if (meta.input > 0) segments.push({ text: `${Math.round(100 * meta.cached / meta.input)}%c` });
        } else if (meta.unknown) {
          segments.push({ text: "usage unknown" });
        }
        segments.push({ text: fmtDuration(meta.endTime - meta.startTime) });
        if (!meta.running && meta.finishedTime != null) {
          const finished = clock(meta.finishedTime);
          if (finished) segments.push({ text: finished });
        }
        const status = statusOf(meta);
        const error = status === "error" ? (firstLine(meta.error?.message ?? "") || meta.error?.kind) : undefined;
        const copied = copyTurn(sel.messages.slice(turnStart, mi + 1));
        rows.push({
          t: msg.created + 0.0001,
          r: [{ key: `footer:${sid}:${meta.n}`, kind: "footer", segments, ...copied, error, interrupted: status === "interrupted" }],
        });
      }
    }
    mark();
  }
  // Closed turns: errors from their summaries. The running turn: live diagnostics
  // (its scratch), replaced by its summary when it closes.
  for (const e of sel.scratch) {
    if (!DIAG_TYPES.has(e.type) || e.data?.origin !== "manager") continue;
    const r = diag(e);
    if (r) rows.push({ t: e.time, r: [r] });
  }
  const floorAt = floorIndex(sel.messages, sel.floor);
  if (floorAt !== null) {
    const next = sel.messages[floorAt];
    const prev = sel.messages[floorAt - 1];
    rows.push({
      t: next ? next.created - 0.0002 : (prev?.created ?? 0) + 0.0002,
      r: [{ key: `floor-${sid}`, kind: "older", text: next
        ? "Turns above have no details (tokens, models, timings): their records were pruned or predate turn summaries."
        : "These turns have no details (tokens, models, timings): their records were pruned or predate turn summaries." }],
    });
  }
  rows.sort((a, b) => a.t - b.t);
  const flat = rows.flatMap((x) => x.r);
  if (sel.starting) {
    // Context is always first, even when the first turn starts immediately.
    const i = flat.findIndex((r) => r.kind === "context");
    if (i > 0) flat.unshift(...flat.splice(i, 1));
  }
  if (inheritedCount > 0 && fork) foldInherited(flat, inheritedKeys, sid, fork.parent_id, inheritedCount);
  if (sel.messagesMore) flat.unshift({ key: `older-messages:${sid}`, kind: "older", text: "Older messages are not loaded", action: "load-older" });
  if (sel.turnsGap) flat.unshift({ key: `turns-gap:${sid}`, kind: "older", text: `${sel.turnsGap[0].toUpperCase()}${sel.turnsGap.slice(1)}.` });
  return mergeDiagnostics(footersLast(flat));
}

/** Whether a fork's message was copied from its parent: its sequence (1-based, per session) or, without one, its place. */
function isInherited(msg: Message, index: number, inherited: number): boolean {
  return typeof msg.seq === "number" && msg.seq > 0 ? msg.seq <= inherited : index < inherited;
}

/** The parent's title for a fork's block, or its id while the parent is unknown. */
function forkParentTitle(parentId: string): string {
  return model.sessions.get(parentId)?.title || parentId;
}

/**
 * A fork's inherited prefix as one row, `Forked from ‹parent› · N messages`, folded by default. It sits where the
 * first inherited row was (after the starting context); open, the copied messages follow it as ordinary rows.
 */
function foldInherited(flat: Row[], inheritedKeys: Set<string>, sid: string, parentId: string, count: number) {
  const key = `fork:${sid}`;
  const isOpen = open(key, false);
  const first = flat.findIndex((r) => inheritedKeys.has(r.key));
  const afterContext = flat.findIndex((r) => r.kind !== "context");
  const at = first >= 0 ? first : afterContext < 0 ? flat.length : afterContext;
  const header: Row = { key, kind: "fork", parent: forkParentTitle(parentId), count, open: isOpen };
  if (!isOpen) {
    const kept = flat.filter((r) => !inheritedKeys.has(r.key));
    flat.length = 0;
    flat.push(...kept);
    const pos = Math.min(at, flat.length);
    flat.splice(pos, 0, header);
  } else {
    // Open, the copied rows sit under the block's chevron, indented as a group's members are.
    for (let i = 0; i < flat.length; i++) if (inheritedKeys.has(flat[i].key)) flat[i] = { ...flat[i], inherited: true };
    flat.splice(at, 0, header);
  }
}

/** The block's wording, shared with the TUI: `Forked from ‹parent› · 1 message` / `· N messages`. */
export function forkSummary(parent: string, count: number): string {
  return `Forked from ${parent} · ${count} message${count === 1 ? "" : "s"}`;
}

/** A turn's diagnostics (its interrupt, error, retries) come before its footer, as in the TUI: the footer closes the turn. */
function footersLast(flat: Row[]): Row[] {
  const out = [...flat];
  for (let i = 0; i < out.length; i++) {
    if (out[i].kind !== "footer") continue;
    let j = i + 1;
    while (j < out.length && out[j].kind === "diag") j++;
    if (j > i + 1) out.splice(i, j - i, ...out.slice(i + 1, j), out[i]);
  }
  return out;
}

/** Consecutive identical diagnostics are one fact: `×2` on the first card. */
function mergeDiagnostics(flat: Row[]): Row[] {
  const out: Row[] = [];
  for (const row of flat) {
    const prev = out.at(-1);
    if (row.kind === "diag" && prev?.kind === "diag" && prev.text === row.text && prev.tone === row.tone) {
      prev.count = (prev.count ?? 1) + 1;
      if (row.detail && !prev.detail) prev.detail = row.detail;
    } else out.push(row);
  }
  return out;
}

/** Append the live streaming rows without rebuilding the settled history. */
/** What the live stream holds now; reading it inside a render follows each token. */
function liveStream(part: "text" | "reasoning", sid: string): string {
  streamRev();
  return model.streaming.get(sid)?.[part] ?? "";
}
// One object per session and part: a new object per token would make the list forget
// the row's height (see `keepIdentity`), and a key without the session would let a
// height measured in one session place the sticky header in another.
const streamRows = new Map<string, { reasoning: Row; text: Row }>();
function streamRow(sid: string, part: "reasoning" | "text"): Row {
  let rows = streamRows.get(sid);
  if (!rows) {
    rows = {
      reasoning: { key: `stream-r:${sid}`, kind: "reasoning", get text() { return liveStream("reasoning", sid); }, get open() { return open("reason:streaming", true); }, running: true },
      text: { key: `stream-t:${sid}`, kind: "assistant", get text() { return liveStream("text", sid); }, streaming: true },
    };
    streamRows.set(sid, rows);
  }
  return rows[part];
}

/**
 * The phase of a turn start Core has not shown yet (plan 37), from real events: Core not connected or no
 * answer yet, then busy with no output (the model), or the network wait plan 34 announces.
 */
export function pendingText(sid: string): string | null {
  m();
  streamRev();
  tick();
  const p = pendingTurns()[sid];
  if (!p) return null;
  const st = model.streaming.get(sid);
  if (st && (st.text || st.reasoning)) return null;
  const wait = [...(model.selected?.scratch ?? [])].reverse().find((e) => ["retry_scheduled", "retry_started", "step_start"].includes(e.type));
  if (wait?.type === "retry_scheduled" && wait.data?.phase === "waiting_network") {
    return `Waiting for network${typeof wait.data.delay === "number" ? ` · retrying in ${fmtDuration(wait.data.delay)}` : ""}`;
  }
  const secs = Math.max(0, Math.floor((Date.now() - p.started) / 1000));
  if (p.queued) return "Waiting for Core · not connected";
  return p.busySeen ? `Waiting for the model · ${secs}s` : `Waiting for Core · ${secs}s`;
}

function withStreaming(flat: Row[], st: { text: string; reasoning: string } | undefined, sid: string): Row[] {
  if (!st || (!st.reasoning && !st.text)) return flat;
  const out = [...flat];
  if (st.reasoning) out.push(streamRow(sid, "reasoning"));
  if (st.text) out.push(streamRow(sid, "text"));
  return out;
}

/** The complete timeline, including the live stream (tests and non-memoized callers). */
export function buildRows(): Row[] {
  m();
  const sel = model.selected;
  if (!sel) return [];
  return groupActivities(withStreaming(buildStableRows(), model.streaming.get(sel.sessionId), sel.sessionId), model.running.has(sel.sessionId));
}

type ActivityEntry = Extract<Row, { kind: "tool" }> | Extract<Row, { kind: "reasoning" }>;
function activityCounts(items: ActivityEntry[]): GroupCount[] {
  // Nouns in first-seen order. Edits count the files they touch, not the calls.
  const counts = new Map<string, number>();
  const editFiles = new Set<string>();
  for (const item of items) {
    let noun: string;
    if (item.kind === "reasoning") noun = "thought";
    else {
      if (item.editFile !== undefined) editFiles.add(item.editFile);
      noun = ({
        bash: "command", read: "read", edit: "edit", patch: "edit", write: "edit",
        code: "cell", ask: "question", web_search: "search", web_fetch: "page", firecrawl: "page", session: "session", fork: "fork",
      } as Record<string, string>)[item.name] ?? "tool";
    }
    counts.set(noun, (counts.get(noun) ?? 0) + 1);
  }
  if (counts.has("edit")) counts.set("edit", Math.max(editFiles.size, 1));
  return [...counts.entries()].map(([noun, count]) => ({ noun, count }));
}

function groupActivities(rows: Row[], busy: boolean): Row[] {
  const result: Row[] = [];
  let items: ActivityEntry[] = [];
  const flush = (trailing = false) => {
    if (!items.length) return;
    // A run of only thoughts is no activity group: each is its own `▸ Thought · preview` row (D07).
    if (items.every((item) => item.kind === "reasoning")) { result.push(...items); items = []; return; }
    const key = `group:${items[0].key}`;
    const waiting = items.some((item) => item.kind === "tool" && item.state === "waiting");
    const running = (busy && trailing) || items.some((item) => item.kind === "reasoning" ? item.running : item.state === "waiting" || (busy && item.state === "running"));
    const tools = items.filter((item): item is Extract<Row, { kind: "tool" }> => item.kind === "tool");
    // A phone's summary row has no members to count, so carry the counts and the tool count over from every item,
    // before a running group truncates `items` below.
    const counts = activityCounts(items);
    const detail = timelineDetail();
    const defaultOpen = waiting || detail === "high" || (running && detail !== "low");
    const expanded = waiting || open(key, defaultOpen);
    const explicit = timelineOpen()[key] === true;
    const hidden = running && !waiting && detail !== "high" && !explicit ? Math.max(0, items.length - 5) : 0;
    const diffs = tools.filter((tool) => tool.diff !== undefined);
    result.push({
      key, kind: "activity", summary: running ? "Working" : activityCountsText(counts), items: items.slice(hidden), inherited: items[0].inherited,
      counts, toolCount: tools.length, waiting,
      open: expanded, defaultOpen, running, hidden,
      denied: tools.filter((tool) => tool.state === "denied").length,
      diff: diffs.length ? diffs.reduce<Diff>((sum, tool) => ({ add: sum.add + (tool.diff?.add ?? 0), del: sum.del + (tool.diff?.del ?? 0) }), { add: 0, del: 0 }) : undefined,
    });
    items = [];
  };
  for (const row of rows) {
    if (row.kind === "tool" || row.kind === "reasoning") items.push(row);
    else { flush(); result.push(row); }
  }
  flush(true);
  return result;
}

const RAIL: Record<string, string> = { info: "bg-info", accent: "bg-primary", warning: "bg-warning" };

/** Row heights for the sticky bar: an item's `onLayout` frame is relative to its own container, so content offsets are summed from the heights. */
function reportHeight(row: Row, sid: string, h: number) {
  const key = heightKey(sid, row.key);
  const cur = rowHeights();
  if (cur[key] === h) return;
  rowHeights.set({ ...cur, [key]: h });
}

/** `peer`: the row is in another group's read-only timeline (plan 45); actions on the session focus that group first. */
function RowView(p: { r: () => Row; sid: string; peer?: () => void }) {
  const r = p.r;
  return (
    <TimelineColumn class="items-center" testID="timeline-row" onLayout={(b: any) => reportHeight(r(), p.sid, b.bounds?.size?.height ?? b.size?.height ?? 72)}>
      {/* The phone's session page keeps one 28 px left gutter for every row (user, 2026-11-24): text starts at its edge,
          and status icons (tool groups, subagents, the pending turn) sit inside it. */}
      <View class={`w-full ${phone ? "pl-7" : ""} ${r().inherited ? "pl-3 ml-1 border-l border-border-strong" : ""}`} testID={r().inherited ? "fork-inherited-row" : undefined}>
        <If when={r().kind === "context"}>
          {() => {
            const c = r() as Extract<Row, { kind: "context" }>;
            // A started session's header is fixed (plan 48): `/skills` and `/mcp` switch it.
            return <StartingContext fixed sections={c.sections} total={c.total} estimated window={c.window} reconstructed={!!c.reconstructed} worktreeStatus={c.worktree ?? undefined} />;
          }}
        </If>
        <If when={r().kind === "user"}>
          <View class={phone ? "pt-2.5 pb-1" : "pt-3 pb-1.5"}><UserBand r={r as () => Extract<Row, { kind: "user" }>} /></View>
        </If>
        <If when={r().kind === "footer"}>
          {() => {
            const f = r() as Extract<Row, { kind: "footer" }>;
            return (
              <View class={`group/footer w-full pt-1 pr-4 ${TEXT_INDENT}`} testID="turn-footer">
                <View class="w-full flex-row flex-wrap items-center gap-x-3 gap-y-0.5">
                  <View testID="turn-actions" class={`flex-row items-center gap-0.5 -ml-1.5 ${copyActionReveal(touch, "footer")}`}>
                    <Button onPress={() => copyText(f.copy, "Copied")} disabled={!f.copy} accessibilityLabel="Copy turn reply" testID="turn-copy" class={`rounded-(--radius) px-1.5 ${hit("min-h-6")} justify-center hover:bg-accent ${FOCUS}`}><Text class={`${META} ${f.copy ? "text-foreground-secondary" : "opacity-50"}`}>Copy</Text></Button>
                    <Button onPress={() => copyText(f.copyAll, "Copied turn")} accessibilityLabel="Copy all turn" testID="turn-copy-all" class={`rounded-(--radius) px-1.5 ${hit("min-h-6")} justify-center hover:bg-accent ${FOCUS}`}><Text class={`${META} text-foreground-secondary`}>Copy all</Text></Button>
                  </View>
                  <View class="flex-1 min-w-0 flex-row flex-wrap justify-end items-center"><Each of={f.segments} key={(s, i) => `${i}`}>
                    {(s) => (
                      <Text class={META}>
                        {`${s() === f.segments[0] ? "" : " · "}${s().text}`}
                      </Text>
                    )}
                  </Each></View>
                </View>
              </View>
            );
          }}
        </If>
        <If when={r().kind === "handoff"}>
          <View class="py-2"><HandoffCard r={r as any} sid={p.sid} /></View>
        </If>
        <If when={r().kind === "notice"}>
          <If when={!!(r() as any).subagent} else={<NoticeRow text={() => (r() as any).text} />}>
            <SubagentDoneRow text={() => (r() as any).text} notice={() => (r() as any).subagent} />
          </If>
        </If>
        <If when={r().kind === "assistant"}>
          <View class={phone ? "py-2.5 pr-1" : `py-2 pr-4 ${TURN_INSET}`} testID="msg-assistant">
            <TextView
              selectable onLinkPress={({ url }) => openMarkdownLink(url)} markdown={(r() as any).text} options={{ streaming: !!(r() as any).streaming }}
              renderCodeBlock={(block) => {
                const source = (r() as any).text as string;
                return block.language === "mermaid" && closedFenceSources(source).includes(block.code.trimEnd())
                  ? <MermaidFence block={block} />
                  : <CodeFence block={block} />;
              }}
              renderTableActions={phone ? undefined : (table) => <TableCopy table={table} />}
              classes={phone ? PHONE_PROSE : PROSE}
              styles={{ root: { fontSize: 16, lineHeight: 24 } }}
            />
          </View>
        </If>
        <If when={r().kind === "reasoning"}>
          <ReasoningRow x={r as () => Extract<Row, { kind: "reasoning" }>} />
        </If>
        <If when={r().kind === "activity"}>
          {() => phone
            // A phone gets one compact, non-expandable summary per group: no members, no tool detail.
            ? <PhoneActivityRow
                counts={() => (r() as Extract<Row, { kind: "activity" }>).counts}
                running={() => (r() as Extract<Row, { kind: "activity" }>).running}
                waiting={() => (r() as Extract<Row, { kind: "activity" }>).waiting}
                denied={() => (r() as Extract<Row, { kind: "activity" }>).denied}
                diff={() => (r() as Extract<Row, { kind: "activity" }>).diff}
              />
            : <ActivityRow r={r as () => Extract<Row, { kind: "activity" }>} />}
        </If>
        <If when={r().kind === "fork"}>
          <ForkRow r={r as () => Extract<Row, { kind: "fork" }>} />
        </If>
        <If when={r().kind === "tool"}>
          <ToolRow r={r as () => Extract<Row, { kind: "tool" }>} />
        </If>
        <If when={r().kind === "child"}>
          {() => {
            // The row is live: the child and its result arrive after the card, so every field (and the press) reads
            // the current row rather than the one this branch mounted with.
            const c = () => r() as Extract<Row, { kind: "child" }>;
            // Only the visible metadata subscribes to the clock, not the stable timeline rows.
            const meta = computed(() => {
              const { meta, liveSince } = c();
              if (liveSince === undefined) return meta;
              tick();
              return [meta, fmtDuration(Date.now() / 1000 - liveSince)].filter(Boolean).join(" · ");
            });
            if (phone) {
              return <PhoneChildRow agent={() => c().agent} title={() => c().title} state={() => c().state} outcome={() => c().outcome ?? ""}
                meta={meta} background={() => !!c().background} childId={() => c().childId} onOpen={() => { const id = c().childId; if (id) void selectSession(id); }} />;
            }
            return (
              <View class={`py-1.5 ${TURN_INSET}`}><Button onPress={() => { const id = c().childId; if (id) void selectSession(id); }} disabled={!c().childId} testID="child-card" accessibilityLabel={`${c().agent} ${c().title}`}
                class={`items-start rounded-(--radius) -ml-1 pl-1 pr-4 py-0.5 hover:bg-accent ${FOCUS}`}>
                <View class="flex-row items-center max-w-full">
                  <View class={ACTIVITY_CHEVRON}>
                    <If when={c().state === "running"}><Status kind="running" variant="subagent" /></If>
                    <If when={c().state === "done"}><Text class={`${TS.base} ${c().stale ? "text-muted-foreground" : agentColor(c().agent)}`}>⣿</Text></If>
                  </View>
                  <Text class={`shrink-0 ${TOOL_TEXT} font-medium ${c().stale ? "text-muted-foreground" : agentColor(c().agent)}`}>{capitalize(c().agent)}</Text>
                  <Text style={{ numberOfLines: 1 }} class={`ml-2 shrink min-w-0 ${TOOL_TEXT} ${c().stale ? "text-muted-foreground" : "text-foreground-secondary"}`}>{c().title}</Text>
                  <If when={c().background}><Text class="ml-2 shrink-0 rounded-(--radius) bg-sidebar px-1.5 text-[12px] leading-[18px] font-mono tabular-nums text-foreground-secondary">Background</Text></If>
                </View>
                <If when={!!meta()}><View class="pl-[18px]"><Text testID="child-meta" class={`${TOOL_TEXT} text-muted-foreground tabular-nums`}>{meta()}</Text></View></If>
                <If when={!!c().outcome}><View class="pl-[18px]"><Text testID="child-outcome" class={`${TOOL_TEXT} text-muted-foreground tabular-nums`}>{c().outcome}</Text></View></If>
              </Button></View>
            );
          }}
        </If>
        <If when={r().kind === "pending"}>
          <View class={`flex-row items-center gap-2 py-1.5 ${phone ? "" : TURN_INSET}`} testID="pending-turn" accessible accessibilityLabel={(r() as Extract<Row, { kind: "pending" }>).text}>
            <If when={phone} else={<Status kind="running" />}><View class="w-7 -ml-7 -mr-2 items-center"><Status kind="running" /></View></If>
            <Text style={{ numberOfLines: 1 }} class={T.secondary} testID="pending-turn-text">{(r() as Extract<Row, { kind: "pending" }>).text}</Text>
          </View>
        </If>
        <If when={r().kind === "compacting"}>
          <View class={`flex-row items-center gap-2 py-1.5 ${phone ? "" : TURN_INSET}`} testID="compacting-row" accessible accessibilityLabel={(r() as Extract<Row, { kind: "compacting" }>).text}>
            <CompactingWave />
            <Text style={{ numberOfLines: 1 }} class={T.secondary} testID="compacting-text">{(r() as Extract<Row, { kind: "compacting" }>).text}</Text>
          </View>
        </If>
        <If when={r().kind === "diag"}>
          {() => {
            const d = r() as Extract<Row, { kind: "diag" }>;
            return (
              <NoteLine tone={d.tone} label={d.label} text={d.text} detail={d.detail} count={d.count} testID="msg-diag" />
            );
          }}
        </If>
        <If when={r().kind === "older"}>
          <If when={(r() as any).action === "load-older"} else={<Text class={`${META} py-2 ${TEXT_INDENT}`} testID="timeline-older">{(r() as any).text}</Text>}>
            <View class={`flex-row items-center py-2 ${TEXT_INDENT}`} testID="timeline-older">
              <Button onPress={() => { if (p.peer) p.peer(); else void run("turn.load_older"); }} testID="load-older" accessibilityLabel="Load older messages" class={`rounded-(--radius) px-2 -ml-2 ${hit("min-h-6")} justify-center hover:bg-accent ${FOCUS}`}>
                <Text class={`${TS.base} text-foreground-secondary`}>Load older messages</Text>
              </Button>
            </View>
          </If>
        </If>
      </View>
    </TimelineColumn>
  );
}

/** One-line diagnostics and notices, as the TUI draws them: a plain row at the text edge, a coloured glyph, muted text, the detail after a dot. */
function NoteLine(p: { tone: Tone; label: string; text: string; detail?: string; count?: number; testID: string }) {
  const glyph = p.tone === "error" ? statusGlyphs.error : p.tone === "warning" ? statusGlyphs.interrupted : null;
  const color = p.tone === "error" ? "text-error" : p.tone === "warning" ? "text-warning" : "text-info";
  return (
    <View class={`flex-row items-start gap-2 py-1 pr-4 ${TEXT_INDENT}`} testID={p.testID} accessible accessibilityLabel={p.label}>
      <Text class={`w-3.5 text-center ${T.sec} ${color}`}>{glyph?.unicode ?? "i"}</Text>
      <Text style={{ userSelect: "text" }} class={`flex-1 min-w-0 ${T.sec} ${p.tone === "error" ? "text-error" : ""}`}>
        {p.text}
        <If when={(p.count ?? 1) > 1}><Text class={META}>{` ×${p.count}`}</Text></If>
        <If when={!!p.detail && !p.text.includes(p.detail)}><Text class={META}>{` · ${p.detail}`}</Text></If>
      </Text>
    </View>
  );
}

/** `▸ context · Notification: … · show details`: one muted row whose full text opens in a dialog.
 * A finished background shell shows only its status until opened. */
function NoticeRow(p: { text: () => string }) {
  const shell = () => p.text().startsWith("→ Background Shell Done:") || p.text().startsWith("[Notification: background bash");
  const head = () => firstLine(p.text()).replace(/^→ /, "").replace(/^\[/, "").replace(/\]$/, "");
  const label = () => shell() ? "Background Shell Done" : `context · ${head()} · show details`;
  return (
    <View class={`py-1.5 ${TURN_INSET}`}>
      <Button onPress={() => contextDetail.set({ title: shell() ? "Background shell" : "Context", detail: p.text() })} testID={shell() ? "background-shell-done" : "msg-notice"} accessibilityLabel={label()}
        class={`self-stretch flex-row items-center rounded-(--radius) -ml-1 pl-1 pr-4 ${hit("min-h-6")} hover:bg-accent ${FOCUS}`}>
        <View class={ACTIVITY_CHEVRON}>
          <If when={shell()} else={<Icon name="chevron-right" size={activityIconSize("chevron-right")} class="tint-muted-foreground" />}>
            <Icon name="shell" size={activityIconSize("shell")} class="tint-muted-foreground" />
          </If>
        </View>
        <Text style={{ numberOfLines: 1 }} class={`flex-1 min-w-0 ${TS.base} text-muted-foreground`}>{label()}</Text>
      </Button>
    </View>
  );
}

/** `<icon> Build · title · failed`: one row whose modal shows the exact model text. */
function SubagentDoneRow(p: { text: () => string; notice: () => SubagentNotice }) {
  const notice = p.notice;
  const label = () => {
    const n = notice();
    return [capitalize(n.agent), n.title].filter(Boolean).join(" · ");
  };
  const outcome = () => notice().state === "failed" ? "failed" : notice().state === "interrupted" ? "interrupted" : "";
  return (
    <View class={`py-1.5 ${TURN_INSET}`}>
      <Button onPress={() => subagentDone.set({ text: p.text(), notice: notice() })} testID="subagent-done"
        accessibilityLabel={`${label()}${outcome() ? `, ${outcome()}` : ""}`}
        class={`self-stretch flex-row items-center rounded-(--radius) -ml-1 pl-1 pr-4 ${hit("min-h-6")} hover:bg-accent ${FOCUS}`}>
        <View class={ACTIVITY_CHEVRON}><Text class={`${TS.base} ${agentColor(notice().agent)}`}>⣿</Text></View>
        <Text style={{ numberOfLines: 1 }} class={`shrink min-w-0 ${TS.base} text-muted-foreground`}>{`${capitalize(notice().agent)}${notice().title ? ` · ${notice().title}` : ""}`}</Text>
        <If when={!!outcome()}><Text class={`shrink-0 ${TS.base} text-error`}>{` · ${outcome()}`}</Text></If>
      </Button>
    </View>
  );
}

/**
 * The `Subagent done` modal: the child's agent, title, model and duration, then
 * the full notice text exactly as the model received it (selectable, scrollable).
 * `Open session` is the child-card navigation; Esc closes.
 */
export function SubagentDoneModal() {
  const done = subagentDone;
  const body = () => done()!;
  const close = () => done.set(null);
  const n = () => body().notice;
  const outcome = () => n().state === "failed" ? "failed" : n().state === "interrupted" ? "interrupted" : "";
  return <If when={done()}>{() => <Modal size="large" label="Subagent done details" testID="subagent-done-modal" onCancel={close} onOpenChange={(open) => { if (!open) close(); }}>
    <View class="gap-3">
      <ModalTitle title="Subagent done" />
      <View class="gap-0.5">
        <View class="flex-row items-center gap-1.5 min-w-0">
          <Text class={`shrink-0 ${TS.base} font-medium ${agentColor(n().agent)}`}>{capitalize(n().agent)}</Text>
          <If when={!!n().title}><Text class={T.meta}>·</Text></If>
          <If when={!!n().title}><Text style={{ numberOfLines: 1 }} class={`shrink min-w-0 ${TS.base} text-foreground-secondary`}>{n().title}</Text></If>
        </View>
        <View class="flex-row flex-wrap items-center gap-x-1.5">
          <If when={!!n().model}><Text class={META}>{n().model}</Text></If>
          <If when={!!n().model && !!n().duration}><Text class={META}>·</Text></If>
          <If when={!!n().duration}><Text class={META}>{n().duration}</Text></If>
          <If when={!!outcome()}><Text class={META}>·</Text><Text class={`${META} text-error`}>{outcome()}</Text></If>
        </View>
      </View>
      <Scroll focusable ref={(node: any) => { setTimeout(() => node?.focus(), 0); }} style={{ height: Math.min(480, modalBodyHeight(56)) }} testID="subagent-done-text">
        <Text testID="subagent-done-exact" style={{ userSelect: "text" }} class={`${TS.mono} text-foreground-secondary`}>{body().text}</Text>
      </Scroll>
      <View class="flex-row items-center gap-3 pt-3">
        <Text class={T.meta}>esc close</Text>
        <View class="flex-1" />
        <Btn label="Open session" icon="session" disabled={!n().known} reason={!n().known ? "That session is no longer available" : undefined}
          onPress={() => { const id = n().sessionId; close(); void selectSession(id); }} testID="subagent-open-session" />
      </View>
    </View>
  </Modal>}</If>;
}

/** A fenced code block (DESIGN_PLAN D08): a panel card with the language and a Copy button over the code. */
export function CodeFence(p: { block: TextViewCodeBlock }) {
  const code = () => p.block.code;
  return (
    <View class="w-full my-1 bg-card border border-border/70 rounded-(--radius-card) overflow-hidden" testID="code-fence">
      <View class="flex-row items-center h-8 pl-4 pr-2 gap-2">
        <Text class={`flex-1 min-w-0 ${META}`}>{p.block.language ?? ""}</Text>
        <Button onPress={() => copyText(code(), "Copied code")} accessibilityLabel="Copy code" testID="code-copy"
          class={`flex-row items-center gap-1.5 rounded-(--radius) px-2 ${hit("min-h-6")} hover:bg-accent ${FOCUS}`}>
          <Icon name="copy" size={12} class="tint-muted-foreground" />
          <Text class={META}>Copy</Text>
        </Button>
      </View>
      <Scroll horizontal>
        <View class="gap-0 px-4 pb-4">
          {code().split("\n").map((line) => <Text style={{ userSelect: "text" }} class="font-mono text-[14px] leading-6 text-foreground">{line || " "}</Text>)}
        </View>
      </Scroll>
    </View>
  );
}

export function TableCopy(p: { table: TextViewTable }) {
  return <View class="w-full items-end"><Button onPress={() => copyText(tableTsv(p.table), "Copied table")}
    accessibilityLabel="Copy table" testID="table-copy" class={`flex-row items-center gap-1.5 rounded-(--radius) px-2 min-h-6 hover:bg-accent ${FOCUS} ${copyActionReveal(touch, "table")}`}>
    <Icon name="copy" size={12} class="tint-muted-foreground" /><Text class={META}>Copy</Text>
  </Button></View>;
}

/**
 * A Mermaid diagram as the TUI draws it: shared text rows for pie, Gantt and
 * timeline charts, otherwise the shared PNG. The source stays one control away.
 */
export function MermaidFence(p: { block: TextViewCodeBlock; /** Scale the picture down to fit this height (the Manager's diagram card). */ maxHeight?: number; centered?: boolean }) {
  const measured = signal(0);
  const columns = () => Math.max(8, Math.floor((measured() || 640) / 7.75));
  return (
    <View class={`w-full my-1 ${p.centered ? "items-center" : ""}`} testID="mermaid-fence"
      onLayout={(b: any) => measured.set(b.bounds?.size?.width ?? b.size?.width ?? 0)}>
      {() => {
        const rows = mermaidText(p.block.code, columns());
        const picture = rows ? null : mermaidImage(p.block.code, columns());
        if (!rows && !picture) return <CodeFence block={p.block} />;
        return (
          <View class={p.centered ? "items-center" : "w-full"}>
            {rows
              ? (
                <View class="gap-0" testID="mermaid-text">
                  {rows.map((row) => (
                    <Text style={{ userSelect: "text", numberOfLines: 1 }}
                      class="font-mono text-[14px] leading-6">
                      {row.runs.map((run) => <Text class={toneClass(run.tone)}>{run.text}</Text>)}
                    </Text>
                  ))}
                </View>
              )
              : (
                <Image src={picture!.url} style={fitPicture(picture!, p.maxHeight)}
                  accessibilityLabel="Mermaid diagram" testID="mermaid-diagram" />
              )}
            <Button onPress={() => copyText(p.block.code, "Copied source")} accessibilityLabel="Copy Mermaid source" testID="mermaid-copy"
              class={`self-start flex-row items-center rounded-(--radius) px-1 -ml-1 ${hit("min-h-6")} hover:bg-accent ${FOCUS}`}>
              <Text class={META}>◇ mermaid · copy source</Text>
            </Button>
          </View>
        );
      }}
    </View>
  );
}

function fitPicture(picture: { width: number; height: number }, maxHeight?: number) {
  const k = maxHeight && picture.height > maxHeight ? Math.max(0.2, maxHeight / picture.height) : 1;
  return { width: Math.round(picture.width * k), height: Math.round(picture.height * k), objectFit: "contain" as const };
}

/** `[Handoff from session ses_x]` and the summary after it. */
export function handoffParts(body: string): { from: string; summary: string } {
  const m = /^\[Handoff from session ([^\]]*)\]\s*/.exec(body);
  return m ? { from: m[1].slice(0, 12), summary: body.slice(m[0].length) } : { from: "an earlier session", summary: body };
}

/** The summary a continued session starts from: a user-message-like card of three lines; a click shows all of it. */
function HandoffCard(p: { r: () => Extract<Row, { kind: "handoff" }>; sid: string }) {
  const r = p.r;
  const lines = () => r().summary.split("\n").map((l) => l.replace(/^#+\s*/, "").trim()).filter(Boolean);
  const origin = () => { m(); const id = model.sessions.get(p.sid)?.continued_from; return id ? model.sessions.get(id) ?? null : null; };
  const name = () => origin()?.title ? `“${origin()!.title}”` : r().from;
  const open = () => contextDetail.set({ title: `Handoff from ${name()}`, detail: r().summary });
  return (
    <View class={`w-full rounded-(--radius-card) bg-raised py-3 gap-1 ${CARD_INSET}`}>
      <Button onPress={open} accessibilityLabel="Show the whole handoff summary" testID="msg-handoff" class={`w-full flex-col items-stretch gap-1 ${FOCUS}`}>
        <View class="flex-row items-center gap-3">
          <Text class={`flex-1 min-w-0 ${TS.body} font-semibold text-foreground`}>{`Continued from ${name()}`}</Text>
          <Text class={META}>{["handoff", r().time].filter(Boolean).join(" · ")}</Text>
        </View>
        <Text style={{ numberOfLines: 3 }} testID="handoff-preview" class={`${TS.body} text-foreground`}>{lines().join("\n")}</Text>
      </Button>
      <View class="flex-row gap-3">
        <Button onPress={open} class={`${FOCUS}`}><Text class={META}>Show all</Text></Button>
        <If when={!!origin()}>{() => <Button onPress={() => { if (p.sid === viewed()?.id) void openLinked("continued_from"); else void selectSession(origin()!.id); }} testID="handoff-open-original" class={`${FOCUS}`}><Text class={`${META} underline`}>Open the original session</Text></Button>}</If>
      </View>
    </View>
  );
}

function UserImages(p: { r: () => Extract<Row, { kind: "user" }> }) {
  const r = p.r;
  return <If when={!!r().images?.length}>
    <View class="flex-row flex-wrap gap-2 pb-2" testID="user-images">
      <Each of={r().images ?? []} key={(i) => i.data_url ?? i.artifact ?? i.name}>
        {(i, n) => <View class="gap-1 w-24 shrink-0">
          <Text style={{ numberOfLines: 1 }} class={`${T.meta} px-0.5`}>{i().name}</Text>
          <Button onPress={() => { const src = imageSrc(i()); if (src) imagePreview.set({ name: i().name, src }); }} accessibilityLabel={`Open ${i().name}`} testID={`user-image-${r().n}-${n()}`} class={`w-24 h-24 items-center justify-center border border-border-strong overflow-hidden ${FOCUS}`}>
            <If when={!!imageSrc(i())}><Image class="w-24 h-24" src={imageSrc(i())!} style={{ width: 96, height: 96, objectFit: "cover" }} accessibilityLabel={i().name} /></If>
          </Button>
        </View>}
      </Each>
    </View>
  </If>;
}

/** A user message: the reading column's raised card (folded: one line). Its header is the turn's header. */
function UserBand(p: { r: () => Extract<Row, { kind: "user" }> }) {
  const r = p.r;
  const fold = () => toggleFold(r().turnKey);
  const copy = () => copyText(r().text, "Copied message");
  const glyph = () => turnGlyph(r().status);
  const meta = () => [...deliveryTags(r().delivery), ...(originLabel(r().origin) ? [originLabel(r().origin)!] : []), `#${r().n}`, r().time].filter(Boolean).join(" · ");
  const big = () => r().text.length > 4096 || r().text.split("\n").length > 40;
  const full = () => open(`user:${r().key}`, false);
  return (
    <If when={r().folded} else={
      <View>
      <View class={`group/band w-full relative ${phone ? "bg-phone-user rounded-(--radius-card) px-3.5 py-2.5" : `bg-band py-2.5 ${USER_BAND_INSET}`}`} testID="msg-user"
        onFocus={() => focusedBand.set(r().key)} onBlur={() => { if (focusedBand() === r().key) focusedBand.set(null); }}
        onLongPress={phone ? () => revealedBand.update((key) => key === r().key ? null : r().key) : undefined}
        accessible={phone ? revealedBand() !== r().key : undefined}
        accessibilityLabel={phone ? `${r().text || (r().pastes ?? []).map((p) => p.marker).join(" ")}. ${meta()}` : undefined}
        accessibilityHint={phone ? (revealedBand() === r().key ? "Long press again to hide message details" : "Long press for message time, copy and fold") : undefined}>
        {/* The TUI's band rail stays visible; focus only changes its colour. */}
        <If when={!phone}><View class={`absolute left-0 top-0 bottom-0 w-0.5 ${focusedBand() === r().key ? "bg-primary" : "bg-border-strong"}`} /></If>
        <If when={!(r().inline ?? []).some((part) => part.label !== undefined)}><UserImages r={r} /></If>
        <If when={!!r().pastes?.length}>
          <View class="flex-row flex-wrap gap-1.5 pb-2" testID="user-pastes">
            <Each of={r().pastes ?? []} key={(p) => p.marker}>
              {(p, n) => <Button onPress={() => contextDetail.set({ title: "Pasted text", detail: p().text })}
                accessibilityLabel={`Open pasted text, ${p().marker}`} testID={`user-paste-${r().n}-${n()}`}
                class={`rounded-(--radius) bg-raised px-2 min-h-7 hover:bg-accent ${FOCUS}`}>
                <Text class="font-mono text-[14px] leading-6 text-foreground">{p().marker}</Text>
              </Button>}
            </Each>
          </View>
        </If>
        <View class="flex-row items-start gap-3">
          <View class="flex-1 min-w-0">
            <Text testID={`user-text-${r().n}`} style={{ userSelect: phone ? "none" : "text", ...(big() && !full() ? { numberOfLines: 6 } : {}), ...(phone ? { fontSize: 16, lineHeight: 24, fontWeight: 500 } : {}) }} class={phone ? `${T.prose} font-medium` : "text-[16px] leading-6 text-foreground"}>{phone ? r().text : (r().inline ?? []).map((part, i) => part.label === undefined ? part.text : <Button onPress={() => contextDetail.set({ title: part.label!, detail: part.text })} accessibilityLabel={`Open ${part.label}`} testID={`user-chip-${r().n}-${i}`} class={`rounded-(--radius) bg-accent px-1 ${FOCUS}`}><Text class="font-mono text-[14px] text-foreground">{`[${part.label}]`}</Text></Button>)}</Text>
            {/* A phone hides the stamp and actions behind a long press; a tablet keeps them visible. */}
            <If when={phone}>
              <If when={revealedBand() === r().key}>
                <View class="flex-row items-center justify-end gap-1 pt-1" testID={`user-details-${r().n}`}>
                  <IconButton icon="copy" label="Copy message" onPress={copy} testID={`copy-user-${r().n}`} />
                  <IconButton icon="chevron-down" label="Fold message" onPress={fold} testID={`fold-user-${r().n}`} />
                  <Text class="font-sans text-[12px] leading-4 text-muted-foreground tabular-nums pt-[3px]">{meta()}</Text>
                </View>
              </If>
            </If>
            <If when={touch && !phone}>
              <View class="flex-row items-center justify-end gap-1 pt-1">
                <IconButton icon="copy" label="Copy message" onPress={copy} testID={`copy-user-${r().n}`} />
                <IconButton icon="chevron-down" label="Fold message" onPress={fold} testID={`fold-user-${r().n}`} />
                <Text class={`${META} pt-[3px]`}>{meta()}</Text>
              </View>
            </If>
          </View>
          <If when={!touch}>
            {/* Hover icons stay out of the flow: over a small backing, hiding the stamp while they show. */}
            <Text class={`${META} pt-[3px] transition-opacity motion-reduce:transition-none ${focusedBand() === r().key ? "opacity-0" : "group-hover/band:opacity-0"}`}>{meta()}</Text>
            <View class={`absolute right-2 top-[7px] flex-row items-center gap-1 rounded-(--radius) bg-raised transition-opacity motion-reduce:transition-none ${focusedBand() === r().key ? "opacity-100" : "opacity-0 group-hover/band:opacity-100"}`}>
              <IconButton icon="copy" label="Copy message" onPress={copy} testID={`copy-user-${r().n}`} />
              <IconButton icon="chevron-down" label="Fold message" onPress={fold} testID={`fold-user-${r().n}`} />
            </View>
          </If>
        </View>
        <If when={(r().inline ?? []).some((part) => part.label !== undefined)}><UserImages r={r} /></If>
        <If when={big()}>
          <Button onPress={() => toggle(`user:${r().key}`, false)} testID={`user-full-${r().n}`} class={`items-start pt-2 ${FOCUS}`}>
            <Text class={META}>{full() ? "▾ collapse message" : "▸ show full message (sent whole)"}</Text>
          </Button>
        </If>
      </View>
      </View>
    }>
      <Button onPress={fold} accessibilityLabel={`${meta()} folded, show`} testID={`msg-user-folded-${r().n}`}
        class={`w-full flex-row items-center gap-2 rounded-(--radius) bg-band min-h-9 hover:bg-accent ${USER_BAND_INSET} ${FOCUS}`}>
        <Icon name="chevron-right" size={activityIconSize("chevron-right")} class="tint-muted-foreground" />
        <Text style={{ numberOfLines: 1 }} class={`flex-1 min-w-0 ${TS.body} text-foreground`}>{r().text || (r().pastes ?? []).map((p) => p.marker).join(" ")}</Text>
        <If when={r().tools > 0 || !!r().duration}>
          {() => <Text class={META}>{[r().tools ? `${r().tools} tool${r().tools === 1 ? "" : "s"}` : "", r().duration].filter(Boolean).join(" · ")}</Text>}
        </If>
        <If when={!!glyph()}>{() => <Status kind={glyph()!} />}</If>
        <Text class={META}>{meta()}</Text>
      </Button>
    </If>
  );
}

export function stickyUser(rows: Row[], visibleKey: string): Extract<Row, { kind: "user" }> | null {
  const at = rows.findIndex((row) => row.key === visibleKey);
  if (at < 0 || rows[at].kind === "user") return null;
  for (let i = at - 1; i >= 0; i--) if (rows[i].kind === "user") return rows[i] as Extract<Row, { kind: "user" }>;
  return null;
}

export function visibleRowKey(rows: Row[], visible: { sid: string; key: string; index: number } | null, sid: string): string | null {
  if (!visible) return null;
  if (visible.sid === sid && rows.some((row) => row.key === visible.key)) return visible.key;
  return rows[visible.index]?.key ?? null;
}

/** The last user message above the visible rows, without guessing virtual-list offsets. */
function StickyBar(p: { rows: () => Row[]; firstVisible: () => { sid: string; key: string; index: number } | null; scrollTo: (key: string) => void }) {
  const current = computed(() => {
    const rows = p.rows();
    const key = visibleRowKey(rows, p.firstVisible(), sessionId());
    return key === null ? null : stickyUser(rows, key);
  });
  effect(() => { stickyShown.set(!!current()); });
  return (
    <If when={!!current()}>
      {() => {
        const band = current()!;
        return (
          <View class="absolute left-0 right-0 top-0 items-start" style={{ pointerEvents: "box-none" }} testID="sticky-user">
            <TimelineColumn>
              <Button onPress={() => p.scrollTo(band.key)} accessibilityLabel={`Scroll to message ${band.n}: ${firstLine(band.text)}`} testID="sticky-user-button"
                class={`relative w-full flex-row items-center gap-3 bg-band ${hit("min-h-7")} hover:bg-accent ${USER_BAND_INSET} ${FOCUS}`}>
                <View class="absolute left-0 top-0 bottom-0 w-0.5 bg-border-strong" />
                <Text style={{ numberOfLines: 1 }} class={`flex-1 min-w-0 ${TS.base} text-foreground-secondary`}>{firstLine(band.text)}</Text>
                <Text class={`${META} shrink-0`}>{`↑ #${band.n}`}</Text>
              </Button>
            </TimelineColumn>
          </View>
        );
      }}
    </If>
  );
}

function ToolTone(tone: string): string {
  return tone === "add" ? "text-success" : tone === "del" ? "text-error" : tone === "info" ? "text-info" : tone === "error" ? "text-error" : tone === "accent" ? "text-primary" : tone === "command" ? "text-foreground" : tone === "muted" ? "text-muted-foreground" : "text-foreground-secondary";
}

/** Member label and the verb icon (the status glyph replaces it while running, failed or waiting). */
const VERB: Record<string, string> = {
  bash: "Shell", read: "Read", edit: "Edit", patch: "Edit", write: "Write", code: "Code", ask: "Ask",
  web_search: "Search", web_fetch: "Fetch", firecrawl: "Firecrawl", fork: "Fork",
  browser_exec: "Browser", browser_screenshot: "Screenshot",
};
function verbLabel(name: string): string { return VERB[name] ?? capitalize(name); }
function verbIcon(name: string): IconName {
  if (name === "read") return "read";
  if (name === "edit" || name === "patch" || name === "write") return "edit";
  if (name.startsWith("bash")) return "shell";
  if (name.startsWith("web_") || name === "firecrawl" || name.startsWith("browser_")) return "web";
  if (name === "grep" || name === "glob" || name === "search") return "search";
  if (name === "ask") return "ask";
  if (name === "session" || name === "fork") return "session";
  return "code";
}

function ActivityRow(p: { r: () => Extract<Row, { kind: "activity" }> }) {
  const r = p.r;
  const reduced = () => !!config()?.values?.ui?.reduced_motion;
  // A group that was live and now is not has just finished: its chevron flashes the accent.
  const flash = signal(false);
  let wasRunning = r().running;
  effect(() => {
    const running = r().running;
    if (wasRunning && !running && !reduced()) {
      flash.set(true);
      setTimeout(() => flash.set(false), FLASH_MS);
    }
    wasRunning = running;
  });
  return (
    <View class={`py-1.5 ${TURN_INSET}`}>
      <Button onPress={() => toggle(r().key, r().defaultOpen)} testID={`activity-${r().key.replaceAll(":", "-")}`}
        class={`self-stretch flex-row items-center rounded-(--radius) -ml-1 pl-1 pr-4 ${hit("min-h-7")} hover:bg-accent ${FOCUS}`}>
        <View class={ACTIVITY_CHEVRON}><Text class={`${META} ${flash() ? "text-primary" : "text-muted-foreground"}`}>{r().open ? "⏷" : "⏵"}</Text></View>
        <If when={r().running} else={<Text style={{ numberOfLines: 1 }} class={`shrink min-w-0 ${T.secondary}`}>{r().summary}</Text>}>
          <Shimmer text={r().summary} reduced={reduced()} testID="group-working" />
        </If>
        <If when={!!r().diff}>
          {() => <Text class={`${META} ml-2 shrink-0`}><Text class="text-success">{`+${r().diff!.add}`}</Text>{" "}<Text class="text-error">{`−${r().diff!.del}`}</Text></Text>}
        </If>
        <If when={r().denied > 0}><Text class={`${META} shrink-0`}>{` · ${r().denied} denied`}</Text></If>
      </Button>
      <If when={r().open}>
        <View class="ml-[3.5px] pl-3.5 mt-0.5 border-l border-border/50">
          <If when={r().hidden > 0}><Button onPress={() => timelineOpen.update((o) => ({ ...o, [r().key]: true }))} accessibilityLabel={`Show ${r().hidden} earlier activities`} class={`self-start pl-1 ${FOCUS}`}><Text class={META}>{`… ${r().hidden} earlier`}</Text></Button></If>
          <Each of={r().items} key={(item) => item.key}>
            {(item) => <ActivityItem item={item} />}
          </Each>
        </View>
      </If>
    </View>
  );
}

/** A fork's inherited block: the activity group's chevron row, folding the messages copied from the parent. */
function ForkRow(p: { r: () => Extract<Row, { kind: "fork" }> }) {
  const r = p.r;
  const summary = () => forkSummary(r().parent, r().count);
  return (
    <View class={`py-1.5 ${TURN_INSET}`}>
      <Button onPress={() => toggle(r().key, false)} testID="fork-inherited" accessibilityLabel={`${summary()}, ${r().open ? "collapse" : "expand"}`}
        class={`self-stretch flex-row items-center rounded-(--radius) -ml-1 pl-1 pr-4 ${hit("min-h-7")} hover:bg-accent ${FOCUS}`}>
        <View class={ACTIVITY_CHEVRON}><Icon name={r().open ? "chevron-down" : "chevron-right"} size={activityIconSize("chevron-down")} class="tint-muted-foreground" /></View>
        <Text style={{ numberOfLines: 1 }} class={`shrink min-w-0 ${TS.base} text-foreground-secondary`}>{summary()}</Text>
      </Button>
    </View>
  );
}

/** Members keep the group's icon and label columns; only their output is indented. */
function ActivityItem(p: { item: () => ActivityEntry }) {
  const item = p.item;
  return (
    <View testID="activity-member">
      <If when={item().kind === "tool"}>
        <ToolRow r={item as () => Extract<Row, { kind: "tool" }>} nested />
      </If>
      <If when={item().kind === "reasoning"}>
        <ReasoningRow x={item as () => Extract<Row, { kind: "reasoning" }>} nested />
      </If>
    </View>
  );
}

/**
 * Thought rows (D07): `▸ Thought · preview`; open shows the text behind a rail. A thought still arriving is open by
 * default and keeps its last 10 lines. Nested in an activity group it reads `◇ Thought · preview`.
 */
function ReasoningRow(p: { x: () => Extract<Row, { kind: "reasoning" }>; nested?: boolean }) {
  const x = p.x;
  // A thought still arriving keeps its last 10 wrapped lines; the rest is announced.
  const rows = signal(0);
  const hidden = () => x().running ? Math.max(0, rows() - 10) : 0;
  const key = () => x().running ? "reason:streaming" : `reason:${x().key}`;
  const preview = () => x().encrypted ? "encrypted, replayed to the provider" : stripEmphasis(firstLine(x().text));
  return (
    <View class={p.nested ? "" : `py-1.5 ${TURN_INSET}`}>
      <Button onPress={() => { if (!x().encrypted) toggle(key(), !!x().running); }} disabled={!!x().encrypted} accessibilityLabel={`${roles.reasoning.label}, ${x().open ? "collapse" : "expand"}`} testID="reasoning"
        class={`self-stretch flex-row items-center rounded-(--radius) -ml-1 pl-1 pr-4 ${hit("min-h-6")} hover:bg-accent ${FOCUS}`}>
        <View class={ACTIVITY_CHEVRON}><Icon name="diamond" size={activityIconSize("diamond")} class="tint-muted-foreground" /></View>
        <View class="flex-row flex-1 min-w-0 items-center gap-1.5">
          <Text class={`${TS.base} text-muted-foreground`}>{x().running ? "Thinking" : roles.reasoning.label}</Text>
          <If when={!x().open && !!preview()}>
            {() => <>
              <Text class={`${TS.base} text-muted-foreground`}>·</Text>
              <Text style={{ numberOfLines: 1 }} class={`flex-1 min-w-0 ${TS.base} italic text-muted-foreground`}>{preview()}</Text>
            </>}
          </If>
        </View>
      </Button>
      <If when={x().open && !x().encrypted}>
        <View class="relative pl-4 pr-4 py-1">
          <If when={hidden() > 0}>
            {() => <Text class={META}>{`… ${hidden()} earlier lines`}</Text>}
          </If>
          <View class={x().running ? "max-h-[200px] overflow-hidden justify-end" : ""}>
            <Text style={{ userSelect: "text" }} onLayout={(b: any) => rows.set(Math.round((b.bounds?.size?.height ?? b.size?.height ?? 0) / 24))} class={`shrink-0 ${TS.base} italic text-muted-foreground`}>
              {x().text}
            </Text>
          </View>
        </View>
      </If>
    </View>
  );
}

/** One line of a member's detail output (the hidden-lines marker is shown as the foot instead). */
function ToolDetail(p: { line: () => ToolDetailLine }) {
  return <Text style={{ userSelect: "text" }} class={`font-mono text-[12px] leading-[18px] ${ToolTone(p.line().tone)}`}>{p.line().text}</Text>;
}

function ToolRow(p: { r: () => Extract<Row, { kind: "tool" }>; nested?: boolean }) {
  const r = p.r;
  const toggleRaw = () => toggle(`${r().key}:raw`, false);
  const markFocused = () => focusedTool.set({ key: r().key, clipped: r().clipped, toggleRaw });
  const clearFocused = () => { if (focusedTool()?.key === r().key) focusedTool.set(null); };
  const open = () => r().open;
  const live = () => r().state !== "done";
  const stateKind = () => r().state === "done" ? "done" : r().state;
  const isMark = (x: ToolDetailLine) => x.tone === "show-all" || x.tone === "show-less";
  const isRaw = () => !!r().raw;
  const isDiff = () => !isRaw() && r().state !== "error" && (r().name === "edit" || r().name === "write" || r().name === "patch");
  const body = () => isDiff() ? r().detail.filter((x) => !isMark(x)) : r().detail;
  const mark = () => r().detail.find(isMark);
  const showAll = () => { markFocused(); void run("tool.show_all_output"); };
  const MarkRow = (q: { line: () => ToolDetailLine }) => (
    <Button onPress={showAll} class={`self-start rounded-(--radius) ${hit("min-h-6")} hover:bg-accent ${FOCUS}`}
      testID={q.line().tone === "show-all" ? `tool-show-all-${r().id}` : `tool-show-less-${r().id}`}>
      <Text class={`font-mono text-[12px] leading-[18px] ${q.line().text.includes(HIDDEN_MARK) ? "text-primary" : "text-muted-foreground"}`}>{q.line().text}</Text>
    </Button>
  );
  return (
    <View class={p.nested ? "" : `py-1.5 ${TURN_INSET}`}>
      <View role="button" onFocus={markFocused} onBlur={clearFocused} onPress={() => {
        markFocused();
        // Enter or a press on an open, clipped row brings the rest of its output back.
        if (open() && r().clipped && !r().showAll) showAll();
        else toggle(r().key, timelineDetail() === "high");
      }} accessibilityLabel={`${r().name} ${r().state}`} accessibilityState={{ selected: open() }}
        class={`flex-row items-center rounded-(--radius) -ml-1 pl-1 pr-4 ${hit("min-h-6")} hover:bg-accent ${FOCUS}`} testID={`tool-row-${r().id}`}>
        <View class={ACTIVITY_CHEVRON}>
        <If when={live()} else={<Icon name={verbIcon(r().name)} size={activityIconSize(verbIcon(r().name))} class="tint-muted-foreground" />}>
          {() => <View class="w-4 shrink-0 items-center">
            <If when={r().state === "error"} else={<Status kind={stateKind()} />}>
              {/* A failed call is part of the flow: marked, never red. */}
              <Text class="text-center text-[14px] leading-6 text-muted-foreground" accessibilityLabel="failed">{statusGlyphs.error.unicode}</Text>
            </If>
          </View>}
        </If>
        </View>
        <View class="flex-row flex-1 min-w-0 items-baseline gap-2">
        <Text class={`shrink-0 ${TOOL_TEXT} text-foreground-secondary`}>{verbLabel(r().name)}</Text>
        <If when={!!r().arg}><Text style={{ numberOfLines: 1, textOverflow: "ellipsis-middle" }} class={`shrink min-w-0 ${ARG}`}>{r().arg}</Text></If>
        <If when={!!r().errorLine}><Text style={{ numberOfLines: 1 }} class={`shrink min-w-0 ${ARG}`}>{r().errorLine!}</Text></If>
        <If when={!!r().summary}>
          <Text class={`${META} shrink-0`}><Text class={r().summary.startsWith("+") ? "text-success" : "text-muted-foreground"}>{r().summary.split(" −")[0]}</Text><If when={r().summary.includes(" −")}><Text class="text-error">{` −${r().summary.split(" −")[1]}`}</Text></If></Text>
        </If>
        <View class="flex-1" />
        <If when={open()}>
          <Button onPress={() => { markFocused(); toggleRaw(); }} class={`self-center rounded-(--radius) px-1 ${hit("min-h-6")} hover:bg-accent ${FOCUS}`} testID={`tool-raw-${r().id}`}>
            <Text class={`text-[12px] leading-[18px] font-mono tabular-nums ${isRaw() ? "text-primary font-medium" : "text-muted-foreground"}`}>raw</Text>
          </Button>
        </If>
        <If when={r().exit !== undefined}><Text class="text-[12px] leading-[18px] font-mono tabular-nums text-muted-foreground shrink-0">{`exit ${r().exit}`}</Text></If>
        <If when={r().exit !== undefined && (r().state !== "done" || !!r().duration)}><Text class={META}>·</Text></If>
        <If when={r().state === "waiting"}><Text class="text-[12px] leading-[18px] font-mono tabular-nums text-primary shrink-0">waiting</Text></If>
        <If when={r().state === "denied"}><Text class="text-[12px] leading-[18px] font-mono tabular-nums text-error shrink-0">denied</Text></If>
        <If when={r().state === "error"}><Text class="text-[12px] leading-[18px] font-mono tabular-nums text-muted-foreground shrink-0">failed</Text></If>
        <If when={(r().state === "done" || r().state === "running") && !!r().duration}><Text class={`${META} shrink-0`}>{r().duration!}</Text></If>
        </View>
      </View>
      <If when={open()}>
        <View class="pl-4 pr-4 pb-1" onFocus={markFocused} onBlur={clearFocused}>
          <If when={isDiff()} else={
            <Each of={body()} key={(x, i) => `${i}`}>
              {(x) => <If when={isMark(x())} else={<ToolDetail line={x} />}><MarkRow line={x} /></If>}
            </Each>
          }>
            {() => (
              <>
                <If when={mark()?.tone === "show-less"}>{() => <MarkRow line={() => mark()!} />}</If>
                <DiffView lines={body} />
                <If when={mark()?.tone === "show-all"}>{() => <MarkRow line={() => mark()!} />}</If>
              </>
            )}
          </If>
          <If when={r().media.length > 0}>
            <View class="flex-row flex-wrap gap-4 pt-2" testID={`tool-media-${r().id}`}>
              <Each of={r().media} key={(x) => x.artifact}>
                {(x) => <View class="gap-1"><Image src={apiUrl(`/api/artifact/${x().artifact}`)} style={{ width: 320, height: 240, objectFit: "contain" }} accessibilityLabel={x().name || "image"} /><Text class={META}>{x().name}</Text></View>}
              </Each>
            </View>
          </If>
          {/* A fork's own session, as the TUI's `open fork ↗` row: the only way in from the parent's timeline. */}
          <If when={!!r().forkId}>
            <Button onPress={() => r().forkId && void selectSession(r().forkId!)} testID={`tool-open-fork-${r().id}`} accessibilityLabel="open fork"
              class={`self-start rounded-(--radius) ${hit("min-h-6")} hover:bg-accent ${FOCUS}`}>
              <Text class="font-mono text-[12px] leading-[18px] text-primary">open fork ↗</Text>
            </Button>
          </If>
        </View>
      </If>
    </View>
  );
}

/** Rows wholly below the viewport (the jump pill's `N new`). */
function newBelow(rows: Row[], sid: string, slack = 0): number {
  const h = rowHeights();
  const viewBottom = scrollOf(sid) + viewHOf(sid);
  const real = contentHOf(sid);
  // Measured rows sit at the end of the list, estimated ones near the start (the list only measures what it draws), so
  // count back from the real content end: summing estimates from the top inflates the count of rows below the view.
  if (real > 0) {
    let top = real - 12 - slack, n = 0;
    for (let i = rows.length - 1; i >= 0; i--) {
      top -= h[heightKey(sid, rows[i].key)] ?? ROW_ESTIMATE;
      if (top >= viewBottom) n++; else break;
    }
    return n;
  }
  let top = LIST_PAD, n = 0;
  for (const r of rows) {
    if (top >= viewBottom) n++;
    top += h[heightKey(sid, r.key)] ?? ROW_ESTIMATE;
  }
  return n;
}

/**
 * The rail overlay. It reads its own layout so a scroll, resize or newly measured row moves the band
 * and recolours marks: capturing `rail()` once in the parent's `If` callback froze them at mount.
 */
function TurnRail(p: { layout: () => RailLayout | null; pan: any; onJump: (key: string) => void; onScrub: (y: number) => void }) {
  const layout = p.layout;
  return (
    <View testID="turn-rail" accessible={false} style={{ zIndex: 2 }} class="absolute right-0 top-0 bottom-0 w-3">
      <View {...p.pan.panHandlers} onPress={(event: any) => p.onScrub(event?.position?.y ?? event?.locationY ?? 0)}
        testID="turn-rail-track" role="button" accessibilityLabel="Message rail" class="absolute inset-0">
        <View class="absolute right-0 top-0 bottom-0 w-px bg-border" />
        <View testID="turn-rail-band" class="absolute right-0 w-1 bg-scrollbar" style={{ top: layout()?.band.top ?? 0, height: layout()?.band.height ?? 0 }} />
      </View>
      <Each of={layout()?.marks ?? []} key={(m) => m.key}>
        {(m) => {
          const label = () => railLabel(m().n, m().text);
          return (
            <View role="button" focusable onPress={() => p.onJump(m().key)} accessibilityLabel={label()} testID="turn-rail-mark"
              tooltip={<Text class={`${TS.base} text-popover-foreground bg-popover rounded-(--radius) px-2 py-1`}>{label()}</Text>}
              style={{ top: m().top, right: 0, zIndex: 1 }} class={`absolute w-3 h-2 items-center justify-end ${FOCUS}`}>
              <View testID={`turn-rail-mark-bar-${m().n}`} class={`h-[3px] w-2 rounded-full ${m().seen ? "bg-primary" : "bg-muted-foreground"}`} />
            </View>
          );
        }}
      </Each>
    </View>
  );
}

export function Timeline() {
  let ref: any;
  const firstVisible = signal<{ sid: string; key: string; index: number } | null>(null);
  // Read the session when a row is rendered or an event fires: this component
  // stays mounted across sessions, so a captured id would go stale.
  const viewId = () => sessionId();
  // Settled history is rebuilt only on structural changes; a text/reasoning delta just
  // appends the two live rows (and regroups), so a long session does not re-walk every
  // message and tool detail on every token. `computed` also stops the five or six JSX
  // accesses below from rebuilding the same timeline within one frame.
  let lastStable: Row[] = [];
  let lastRows: Row[] = [];
  const stable = computed(() => (lastStable = keepIdentity(lastStable, buildStableRows())));
  const rows = computed(() => {
    streamRev();
    const sel = model.selected;
    if (!sel) return [];
    const all = groupActivities(withStreaming(stable(), model.streaming.get(sel.sessionId), sel.sessionId), model.running.has(sel.sessionId));
    // A phone shows the session's status, the user's messages and the agent's replies, and nothing else.
    return (lastRows = keepIdentity(lastRows, phone ? all.filter(phoneRow) : all));
  });
  const withPending = computed(() => {
    const base = rows();
    const sel = model.selected;
    const text = sel ? pendingText(sel.sessionId) : null;
    const compacting = sel && model.sessions.get(sel.sessionId)?.handing_off ? [{ key: `compacting-${sel.sessionId}`, kind: "compacting" as const, text: "Compacting · a new session opens soon" }] : [];
    return text ? [...base, { key: `pending-${sel!.sessionId}`, kind: "pending" as const, text }, ...compacting] : compacting.length ? [...base, ...compacting] : base;
  });
  const slots = listSlots<Row>();
  const listRows = computed(() => slots(withPending()));
  const slack = () => viewed()?.status === "busy" ? STREAM_SLACK : 0;
  const below = computed(() => newBelow(rows(), viewId(), slack()));
  const showLatest = computed(() => {
    const sid = viewId();
    const height = contentHOf(sid), viewHeight = viewHOf(sid);
    return scrolledUp() && (!height || !viewHeight || timelineEndGap(height, scrollOf(sid), viewHeight, slack()) > END_SLOP);
  });
  // Follow state, as in the TUI: an open session and the jump follow the end, any scroll up leaves it, and only
  // scrolling back to the end returns to it. The list's `autoscrollToBottomThreshold` is not used: it pulled a reader
  // within its distance of the end back down whenever content grew, including rows measured above the viewport.
  let following = true;
  let firstHold = false;
  let firstStarted = false;
  let lastY = 0;
  let endQueued = false;
  let restoring = 0; // a session's saved offset, applied until its rows settle
  let restoringSid: string | null = null;
  // Rows measure over a few frames when a session opens; the offsets those
  // corrections produce are not the reader scrolling.
  let openedAt = 0;
  // Instant: a smooth scroll restarts each time a newly measured row moves the end, crawling for seconds on a long session.
  const toEnd = () => { try { ref?.scrollToEnd({ animated: false }); } catch {} };
  const follow = (on: boolean) => { following = on; scrolledUp.set(!on); };
  /** One command per engine turn, however many rows reported a new height. */
  const keepEnd = () => {
    if (!following || endQueued) return;
    const sid = viewId();
    endQueued = true;
    setTimeout(() => {
      endQueued = false;
      if (!mayFollowQueued(sid, viewId(), following)) return;
      if (!slack()) return toEnd();
      // While a turn runs the list ends in blank slack: follow only once the real end passes the view's bottom, so a
      // thought or tool group collapsing does not pull the whole timeline down.
      const target = rowGeometry({ rows: rows(), heights: rowHeights(), sid }).total + 24 - viewHOf(sid);
      if (target > lastY + 0.5) try { ref?.scrollToOffset({ offset: target, animated: false }); } catch {}
    }, 0);
  };
  jump.fn = () => { firstHold = false; follow(true); toEnd(); };
  const selectTurn = (key: string) => {
    const sid = viewId();
    selectedTurn.update((all) => ({ ...all, [sid]: key }));
    focusedBand.set(key);
    firstHold = false;
    restoringSid = null;
  };
  /** A rail mark: select the message and put it at the top, as the TUI's `rail_jump`. */
  const jumpToTurn = (key: string) => {
    const sid = viewId();
    const geo = rowGeometry({ rows: rows(), heights: rowHeights(), sid });
    selectTurn(key);
    const box = geo.boxes.find((b) => b.row.key === key);
    if (box) try { ref?.scrollToIndex({ index: box.index, viewOffset: 0, animated: false }); } catch {}
  };
  /** `turn.prev` / `turn.next`: select the adjacent message and scroll the least distance that shows it. */
  const navigateTurn = (delta: number) => {
    const sid = viewId();
    const key = adjacentUser(rows(), selectedTurn()[sid] ?? focusedBand(), delta);
    if (!key) return;
    const geo = rowGeometry({ rows: rows(), heights: rowHeights(), sid });
    const at = geo.boxes.findIndex((b) => b.row.key === key);
    if (at < 0) return;
    const box = geo.boxes[at];
    selectTurn(key);
    const top = revealTop(box.top, box.height, scrollOf(sid), viewHOf(sid), geo.total);
    try { ref?.scrollToIndex({ index: at, viewOffset: box.top - top, animated: false }); } catch {}
  };
  effect(() => {
    turnNav.fn = navigateTurn;
    return () => { if (turnNav.fn === navigateTurn) turnNav.fn = () => {}; };
  });
  // The rail's track: press or drag to centre the conversation at that height (the TUI's rail scrub).
  let scrubFrom: number | null = null;
  const scrubTo = (y: number) => {
    const sid = viewId();
    const trackH = viewHOf(sid);
    const total = rowGeometry({ rows: rows(), heights: rowHeights(), sid }).total;
    const top = railScrubTop(y, trackH, total, trackH);
    if (top === null) return;
    firstHold = false;
    restoringSid = null;
    try { ref?.scrollToOffset({ offset: top, animated: false }); } catch {}
  };
  const railPan = PanResponder.create({
    onStartShouldSetPanResponder: () => true,
    onMoveShouldSetPanResponder: () => true,
    onPanResponderGrant: (event: any) => { scrubFrom = event?.locationY ?? event?.nativeEvent?.locationY ?? 0; scrubTo(scrubFrom!); },
    onPanResponderMove: (_event: any, g: any) => { if (scrubFrom !== null) scrubTo(scrubFrom + g.dy); },
    onPanResponderRelease: () => { scrubFrom = null; },
    onPanResponderTerminate: () => { scrubFrom = null; },
  });
  const rail = computed(() => {
    if (phone || !turnRailOn()) return null;
    const sid = viewId();
    const trackH = viewHOf(sid);
    return railLayout({ rows: rows(), heights: rowHeights(), sid, scrollY: scrollOf(sid), viewH: trackH, trackH });
  });
  effect(() => { if (rail()) hideScrollBar(); });
  // Follow state is per view: a scroll position from the session just left must
  // not keep the next one pinned or count its unseen rows. A session opens at its
  // latest message the first time; afterwards it opens where it was left.
  const seenSessions = new Set<string>();
  let scopedSession: string | undefined;
  effect(() => {
    rows();
    const sid = sessionId();
    if (sid === scopedSession) return;
    scopedSession = sid;
    untracked(() => selectedTurn.update((all) => all[sid] ? { ...all, [sid]: null } : all));
    lastY = 0;
    openedAt = Date.now();
    const first = !seenSessions.has(sid);
    seenSessions.add(sid);
    // A session at its end (or never opened) follows; one left further up returns to its offset.
    const atEnd = first || atEndOf()[sid] !== false;
    if (untracked(firstPin) === sid || Object.values(untracked(firstPrompts)).some((p) => p.session === sid)) {
      firstStarted = true;
      firstHold = true;
      follow(false);
      scrolledUp.set(false);
      restoringSid = null;
      return;
    }
    firstStarted = false;
    firstHold = false;
    follow(atEnd);
    scrolledUp.set(atEnd ? false : true);
    restoringSid = atEnd ? null : sid;
    restoring = atEnd ? 0 : scrollOf(sid);
    if (atEnd) setTimeout(() => { if (mayFollowQueued(sid, viewId(), following)) toEnd(); }, 0);
  });
  // A history page replaces the load-older row as well as inserting rows. Keep
  // the old visible row by key, rather than applying a second height delta.
  let beforePage: { sid: string; rows: Row[]; firstSeq: number | undefined } | null = null;
  effect(() => {
    const sid = viewId();
    const current = rows();
    const previous = beforePage;
    const firstSeq = model.selected?.messages[0]?.seq;
    beforePage = { sid, rows: current, firstSeq };
    if (!previous || previous.sid !== sid || following || previous.rows[0]?.kind !== "older" || previous.rows[0].action !== "load-older") return;
    if (firstSeq === undefined || previous.firstSeq === undefined || firstSeq >= previous.firstSeq) return;
    const offset = untracked(() => scrollOf(sid));
    const heights = untracked(rowHeights);
    let top = LIST_PAD;
    let old: Row | undefined;
    for (const row of previous.rows) {
      const height = heights[heightKey(sid, row.key)] ?? ROW_ESTIMATE;
      if (top + height > offset && row.kind !== "older") { old = row; break; }
      top += height;
    }
    if (!old) return;
    const index = current.findIndex((row) => row.key === old!.key);
    if (index < 0) return;
    const key = old.key;
    const fromTop = top - offset;
    setTimeout(() => {
      if (viewId() !== sid || following) return;
      const at = rows().findIndex((row) => row.key === key);
      if (at < 0) return;
      try { ref?.scrollToIndex({ index: at, viewOffset: fromTop, animated: false }); } catch {}
    }, 0);
  });
  effect(() => {
    const sid = firstPin();
    if (sid && sid === untracked(viewId) && sid === scopedSession) {
      firstPin.set(null);
      if (!firstStarted) {
        firstStarted = true;
        firstHold = true;
        follow(false);
        scrolledUp.set(false);
      }
    }
  });
  // A restored offset is applied again as rows arrive and measure, until it holds.
  effect(() => {
    rows();
    const heights = rowHeights();
    if (restoringSid && restoringSid === viewId()) {
      const target = Math.max(0, restoring);
      try { ref?.scrollToOffset({ offset: target, animated: false }); } catch {}
      lastY = target;
      // Rows now fill the view: the offset holds once the content reaches it.
      let total = LIST_PAD;
      for (const r of rows()) total += heights[heightKey(viewId(), r.key)] ?? ROW_ESTIMATE;
      if (total >= target + viewHOf(viewId())) restoringSid = null;
    }
  });
  // The virtual list anchors measured rows itself. Only follow the end here;
  // a second height compensation would move the viewport twice.
  effect(() => {
    rowHeights();
    rows();
    untracked(keepEnd);
  });
  return (
    <View class="relative flex-1 min-h-0" testID="timeline">
      <If when={rows().length > 0} else={<EmptyTimeline />}>
        <List
          ref={(n: any) => (ref = n)} each={listRows()} keyExtractor={(x) => x.key} estimatedItemSize={72} class="flex-1" contentStyle={{ paddingTop: LIST_PAD, paddingBottom: 12 + slack() }} scrollbar={false}
          onViewableItemsChange={({ viewableItems }) => {
            const first = viewableItems.reduce<typeof viewableItems[number] | null>((best, item) => !best || item.index < best.index ? item : best, null);
            const sid = viewId();
            const next = first && rows().some((row) => row.key === first.key) ? { sid, key: first.key, index: first.index } : null;
            const previous = firstVisible();
            if (previous?.sid !== next?.sid || previous?.key !== next?.key || previous?.index !== next?.index) firstVisible.set(next);
          }}
          onLayout={(b: any) => {
            const h = b?.bounds?.size?.height ?? b?.size?.height;
            const sid = viewId();
            if (h) viewH.update((all) => all[sid] === h ? all : { ...all, [sid]: h });
            keepEnd();
          }}
          onScroll={(e) => {
            const sid = viewId();
            const y = e.offset.y, height = e.contentSize.height;
            setScroll(sid, y);
            contentH.update((all) => all[sid] === height ? all : { ...all, [sid]: height });
            // Programmatic settling (opening at the end, auto-follow, a restored
            // offset) is not the user scrolling; only an upward move or a view
            // already left the end shows the bar.
            if (restoringSid !== sid && Date.now() - openedAt > 300 && (!following || y < lastY)) flashScrollBar(y, height, e.size.height);
            viewH.update((all) => all[sid] === e.size.height ? all : { ...all, [sid]: e.size.height });
            // Past the end counts as at it: macOS reports the offset settling back there.
            const gap = Math.max(0, height - (y + e.size.height));
            const realGap = timelineEndGap(height, y, e.size.height, slack());
            // Any upward scroll leaves follow immediately; streaming content must never
            // pull a reader back. Only scrolling back down to the end resumes it.
            if (firstHold && Math.abs(y - lastY) > 0.5) firstHold = false;
            const now = firstHold ? false : followsAfterScroll({ y, lastY, gap, resumeGap: realGap, following, contentH: height, viewH: e.size.height });
            if (now !== following) follow(now);
            atEndOf.update((all) => all[sid] === (realGap <= END_SLOP) ? all : { ...all, [sid]: realGap <= END_SLOP });
            lastY = y;
            if (restoringSid === sid && Math.abs(y - restoring) <= 1) restoringSid = null;
          }}
          scrollEventThrottle={16}
        >
          {(slot) => <RowView r={() => slot().value()} sid={viewId()} />}
        </List>
      </If>
      <If when={rail()}><TurnRail layout={rail} pan={railPan} onJump={jumpToTurn} onScrub={scrubTo} /></If>
      <If when={scrollBar() && !rail()}>
        {() => {
          const b = scrollBar()!;
          return <View testID="timeline-scrollbar" accessible={false} class="absolute right-0 w-1 bg-scrollbar" style={{ top: b.top, height: b.height, pointerEvents: "none", opacity: scrollBarFading() ? 0.35 : 1 }} />;
        }}
      </If>
      <If when={!phone}>
        <StickyBar rows={rows} firstVisible={firstVisible} scrollTo={(key) => {
          const index = rows().findIndex((row) => row.key === key);
          if (index >= 0) try { ref?.scrollToIndex({ index, animated: false }); } catch {}
        }} />
      </If>
      <If when={showLatest()}>
        <View class="absolute bottom-3 left-0 right-0 items-center" style={{ pointerEvents: "box-none" }}>
          <TimelineColumn>
            <View class="w-full items-end pr-4">
              <Button onPress={() => run("session.jump_latest")} accessibilityLabel={`Jump to latest, ${below()} new`} testID="jump-latest" class={`flex-row items-center gap-2 rounded-(--radius) bg-popover px-3 ${isNarrow() ? "min-h-11" : "min-h-8"} shadow-md hover:bg-accent ${FOCUS}`}>
                <Text class={`${TS.base} text-foreground-secondary`}>↓</Text>
                <Text class={`${TS.base} text-popover-foreground`}>{below() > 0 ? `${below()} new` : "latest"}</Text>
                <If when={!phone}><Text class={META}>{`· ${keyLabel(byId.get("session.jump_latest")!) ?? "end"}`}</Text></If>
              </Button>
            </View>
          </TimelineColumn>
        </View>
      </If>
    </View>
  );
}

/**
 * The timeline of a session another group shows (plan 45, the TUI's background timeline): built from the session's
 * own pinned view, live, read-only (the composer stays with the focused group). It follows the end until the reader
 * scrolls up; pressing in the group focuses it and makes the session the viewed one.
 */
export function PeerTimeline(p: { sid: string; onFocus: () => void }) {
  let ref: any;
  let lastStable: Row[] = [];
  let lastRows: Row[] = [];
  const stable = computed(() => { m(); return (lastStable = keepIdentity(lastStable, model.withView(p.sid, buildStableRows) ?? [])); });
  const rows = computed(() => {
    streamRev();
    const sid = p.sid;
    return (lastRows = keepIdentity(lastRows, groupActivities(withStreaming(stable(), model.streaming.get(sid), sid), model.running.has(sid))));
  });
  const slots = listSlots<Row>();
  const listRows = computed(() => slots(rows()));
  const loaded = () => { m(); return !!model.viewOf(p.sid)?.loaded; };
  let following = true, lastY = 0, queued = false;
  const toEnd = () => { try { ref?.scrollToEnd({ animated: false }); } catch {} };
  const keepEnd = () => {
    if (!following || queued) return;
    queued = true;
    setTimeout(() => { queued = false; if (following) toEnd(); }, 0);
  };
  effect(() => { rowHeights(); rows(); untracked(keepEnd); });
  return (
    <View class="relative flex-1 min-h-0" testID={`peer-timeline-${p.sid}`}>
      <If when={rows().length > 0} else={<View class="flex-1 items-center justify-center p-6"><Text class={T.sec}>{loaded() ? "No messages yet" : "Loading session…"}</Text></View>}>
        <List
          ref={(n: any) => (ref = n)} each={listRows()} keyExtractor={(x) => x.key} estimatedItemSize={72} class="flex-1" contentStyle={{ paddingTop: 12, paddingBottom: 12 }} scrollbar={false}
          onLayout={() => keepEnd()}
          onScroll={(e) => {
            const y = e.offset.y, height = e.contentSize.height;
            const gap = Math.max(0, height - (y + e.size.height));
            following = followsAfterScroll({ y, lastY, gap, following, contentH: height, viewH: e.size.height });
            lastY = y;
          }}
          scrollEventThrottle={16}
        >
          {(slot) => <RowView r={() => slot().value()} sid={p.sid} peer={p.onFocus} />}
        </List>
      </If>
    </View>
  );
}

function EmptyTimeline() {
  return (
    <View class="flex-1 items-center justify-center gap-1 p-6">
      <If when={viewed() && model.selected?.loaded} else={<Text class={T.sec}>{viewed() ? "Loading session…" : "Select a session"}</Text>}>
        <Text class={`${TS.prose} font-medium text-foreground`}>No messages yet</Text>
        <Text class={T.sec}>Send a message below to start this session.</Text>
      </If>
    </View>
  );
}
