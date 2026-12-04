import { fileWatchStatus } from "./file-watch";
import { receiveBtw } from "./btw";
import { mobileClient, pwaPhone } from "./mobile";
// Reactive app state: the model (a mutable cache, versioned by `rev`), connection, banners,
// alerts (toasts + banner history), and view state (layout, tabs, centre view, overlays).
import { Storage, computed, platform, signal, windowSize } from "nsh";
import { Model, normalizeSession } from "./core/reduce";
import { PHONE_PREVIEW } from "./gen/preview";
import { PWA } from "./gen/pwa";
import { Banner, ConnectionState, MESSAGE_PAGE, Sync, SyncHost } from "./core/sync";
import { Compat, Info, Message, OlderPage, Session, SubagentNotice } from "./core/api";
import { ApiError, apiBase, localCore, request, setApiBase } from "./core/transport";
import { ClientView, ViewReporter, sameClientView } from "./core/view";
import { emptyGlobalToastState, globalEventToast } from "./skills-mcp";
import { receiveVoiceProgress } from "./voice-state";
import { receiveBrowserInstall } from "./browser-status";
import { receiveBrowserWindow, refreshBrowserWindow } from "./browser-window";
import { managerHooks } from "./core/manager-hooks";
import { inspectorHooks } from "./core/inspector-hooks";
import { playNotificationCue } from "./cues";
import { listenNotificationPresses, notifySession } from "./os-notify";
import { splashDismiss, splashFinish, splashReach, splashStart } from "./ui/splash";
import { mcpEvent } from "./ui/mcp-settings";
import { resetArtifacts } from "./artifacts";
import { emptyTranscript } from "./recorder-view";
import type { RecorderCoreInput, RecorderPage, RecorderRecentRecording, RecorderTranscriptState } from "./recorder-view";
import type { RecorderSnapshot } from "./recorder";

export type CentreView = "session" | "new_session" | "settings" | "editor";
/** `session`: the session the alert came from; its detail offers to go there (the TUI's `Notice.session`). */
export type Toast = { id: number; level: "success" | "info" | "warning" | "error"; text: string; at: number; session?: string };

export const model = new Model();
/**
 * One `changed()` per frame: a burst of events (a Core turn's tool deltas and status changes, a snapshot
 * load, a resync) applies to the model in order, then the UI recomputes once. The side effects stay in the
 * same order they had synchronously, just at the frame boundary.
 */
let changedTimer: ReturnType<typeof setTimeout> | null = null;
let changedSelected = false;
let changedLists = false;
function flushChanged() {
  changedTimer = null;
  const selected = changedSelected;
  const lists = changedLists;
  changedSelected = changedLists = false;
  finishFirstPrompt();
  if (selected) rev.update((n) => n + 1);
  if (lists) listRev.update((n) => n + 1);
  // A change with neither flag (a caller that does not scope) keeps the old full repaint.
  if (!selected && !lists) bump();
  reconcileSelection();
  autoLoadOlder();
}
function scheduleChanged(touched?: { selected?: boolean; lists?: boolean }) {
  changedSelected = changedSelected || (touched ? touched.selected !== false : true);
  changedLists = changedLists || (touched ? touched.lists !== false : true);
  if (changedTimer !== null) return;
  changedTimer = setTimeout(flushChanged, 16);
}

/** A tool, skill or server in the context modal: its description, and its full definition once opened. */
export type ContextEntry = { key: string; name: string; description: string; full?: string; load?: () => Promise<string>; markdown?: boolean };
/** `live`: opened by `/skills` or `/mcp`, so its rows follow the session or draft and switch it (plan 48). */
/** `fixed`: opened from a started session's header, so it shows state and names the command that switches it. */
export const contextDetail = signal<{ title: string; detail: string; markdown?: boolean; entries?: ContextEntry[]; focus?: string; rows?: InventoryRows; live?: "tools" | "skills" | "mcp"; fixed?: boolean; toolOff?: string[] } | null>(null);
/** The `Subagent done` modal: the exact model text and the facts Core attached to it. */
export const subagentDone = signal<{ text: string; notice: SubagentNotice } | null>(null);
/** The Skills or MCP rows a context modal shows switches for, and how to flip one. */
type InventoryRows = { rows: import("./skills-mcp").InventoryRow[]; toggle?: (kind: import("./skills-mcp").InventoryKind, name: string, locked: boolean) => void };
/** The attachment open in the full-size preview modal (composer or timeline). */
export const imagePreview = signal<{ name: string; src: string } | null>(null);
/** The composer image open in the drawing modal: its draft and id. */
export const annotating = signal<{ key: string; id: string } | null>(null);
export const rev = signal(0);
/** The session lists (sidebar, rail, switcher, tray, phone Sessions) and their counters. */
export const listRev = signal(0);
/** Bumped by text/reasoning deltas; the settled timeline does not depend on it. */
export const streamRev = signal(0);
let streamFrame: ReturnType<typeof setTimeout> | null = null;
/** Coalesce a burst of deltas into one live-row render (about one frame). */
function bumpStream() {
  if (streamFrame !== null) return;
  streamFrame = setTimeout(() => { streamFrame = null; streamRev.update((n) => n + 1); }, 16);
}
export const connection = signal<ConnectionState>({ kind: "connecting" });

// --- a turn the user started that Core has not shown yet (plan 37, D3) -------------------------
/** `/continue` and sends show a pending working row at once; real events move it through its phases. */
export type PendingTurn = {
  started: number;
  /** The call waits for Core to be connected; Esc cancels it. */
  queued: boolean;
  /** Core answered 202. */
  accepted: boolean;
  /** `session.status busy` arrived: now waiting for the model. */
  busySeen: boolean;
  /** `/continue` (resendable with its idempotency key) rather than a message send. */
  key?: string;
};
export const pendingTurns = signal<Record<string, PendingTurn>>({});
/** Why the last `/continue` was refused; the status strip shows it until the next turn starts. */
export const pendingFailed = signal<Record<string, string>>({});
export const PENDING_SLOW_MS = 10_000;
export function setPending(id: string, p: PendingTurn | null) {
  pendingTurns.update((all) => { const next = { ...all }; if (p) next[id] = p; else delete next[id]; return next; });
}
export function setPendingFailed(id: string, reason: string | null) {
  pendingFailed.update((all) => { const next = { ...all }; if (reason) next[id] = reason; else delete next[id]; return next; });
}
/** Debug timing (`prefs["debug.timing"]`): command → sent → 202 → busy → first delta, per session. */
export const timingLog = signal<{ session: string; line: string }[]>([]);
const timingMarks = new Map<string, [string, number][]>();
export function timingMark(id: string, step: string) {
  if (prefs()["debug.timing"] !== true) return;
  const now = Date.now();
  if (step === "command") timingMarks.set(id, []);
  const marks = timingMarks.get(id) ?? [];
  marks.push([step, now]);
  timingMarks.set(id, marks);
  if (step === "first_delta") {
    const line = marks.map(([name, at]) => `${name}=${at - marks[0][1]}ms`).join(" ");
    timingLog.update((all) => [...all, { session: id, line }]);
    console.info(`[nexus timing] ${id} ${line}`);
  }
}
/** Move a pending turn along from a real event; the first output, a refusal or the end clears it. */
export function settlePending(type: string, sid: string | undefined, data: any) {
  if (!sid) return;
  if (type === "session.status" && data?.status === "busy") setPendingFailed(sid, null);
  const p = pendingTurns()[sid];
  if (!p) return;
  if (type === "session.status" && data?.status === "busy") { timingMark(sid, "busy"); setPending(sid, { ...p, busySeen: true }); }
  else if (["text_delta", "reasoning_delta", "tool_call_started", "tool_args_delta", "part_done"].includes(type)) { timingMark(sid, "first_delta"); setPending(sid, null); }
  else if (type === "turn.summary" || type === "session.error") setPending(sid, null);
  else if (type === "session.status" && p.busySeen) setPending(sid, null);
}
/** Flush `/continue` calls queued while Core was not connected. Set by commands.ts. */
export const flushQueuedContinues = { fn: (() => {}) as () => void };
export const info = signal<Info | null>(null);
/** Core's running code differs from the code on disk (`/api/info` `stale`). */
export const coreStale = signal(false);
/** The sticky user-message bar is on screen (desktop/web); toasts sit below it. */
export const stickyShown = signal(false);
export const userHome = signal("");
export const modelCatalog = signal<any[]>([]);
export const catalogSource = signal("");
/** What a new session starts with, by agent: the user's last selection from `/api/model/last`. There is no default model. */
const remembered = signal<Record<string, { model: string; source?: string }>>({});
export const config = signal<any | null>(null);
export type LearnChecklist = {
  fetch_id: string;
  source: string;
  scope: "project" | "global";
  project: string;
  /** The session `/learn` ran in, if any: Core notices only that session. */
  session?: string;
  requested: string[];
  problems: any[];
  found: { name: string; description?: string; installed?: boolean; warnings?: string[] }[];
  busy?: boolean;
};
export const learnChecklist = signal<LearnChecklist | null>(null);
export type StartingInventory = {
  project: string;
  skills: any[];
  skillProblems: any[];
  servers: any[];
  loading: boolean;
  error?: string;
};
export const startingInventory = signal<StartingInventory | null>(null);
export type PendingInput = { id: string; session_id: string; mode: "steer" | "queue"; parts: any[]; held?: boolean };
export const pendingInputs = signal<Record<string, { inputs: PendingInput[]; held: boolean }>>({});
const inputSeq = new Map<string, number>();
export async function loadInputs(id: string) {
  const seq = (inputSeq.get(id) ?? 0) + 1; inputSeq.set(id, seq);
  const data = await request<{inputs: PendingInput[]; held: boolean}>("GET", `/api/session/${id}/input`);
  if (inputSeq.get(id) === seq) {
    pendingInputs.update((all) => ({ ...all, [id]: data }));
    bump();
  }
}
// Prompt history: this project's sent prompts from Core, newest first (Up in the composer).
export const promptHistory = signal<{ project: string; entries: string[] }>({ project: "", entries: [] });
export async function loadPromptHistory(project: string) {
  const data = await request<{ prompts: { text: string; image_count: number }[] }>("GET", `/api/project/${project}/prompts`, { query: { limit: 200 } });
  const entries = data.prompts.map((p) => p.image_count ? `${p.text}${p.text ? "\n" : ""}[${p.image_count} image${p.image_count === 1 ? "" : "s"}]` : p.text).filter(Boolean);
  promptHistory.set({ project, entries });
}
/** Whole-session tokens and their models.dev cost (USD; `cost` is null when a model's price is unknown). */
export interface SessionTotals { input: number; cached: number; output: number; reasoning: number; requests: number; cost: { input: number; cached: number; output: number; total: number } | null }
export const contextBudget = signal<Record<string, { used: number; window: number | null; exact: boolean; totals?: SessionTotals }>>({});
// Core builds the whole request body for a context read: one runs per session at a time, and
// requests made meanwhile coalesce into one more read, so replies also land in order.
const contextReads = new Map<string, boolean>(); // session -> another read is wanted
export async function loadContext(id: string) {
  if (contextReads.has(id)) { contextReads.set(id, true); return; }
  contextReads.set(id, false);
  try {
    do {
      contextReads.set(id, false);
      const data = await request<any>("GET", `/api/session/${id}/context`, { query: { summary: 1 } }).catch(() => null);
      if (data) contextBudget.update((all) => ({ ...all, [id]: data }));
    } while (contextReads.get(id));
  } finally { contextReads.delete(id); }
}
function applyConfig(c: any) {
  config.set(c);
  splashReach(3);
  const detail = c?.values?.ui?.detail;
  if (detail === "low" || detail === "medium" || detail === "high") timelineDetail.set(detail);
}
export async function loadConfig() { applyConfig(await request("GET", "/api/config")); }
export async function patchConfig(path: string, value: unknown) {
  try { const c = config(); if (!c) throw new Error("Configuration is not loaded"); applyConfig(await request("PATCH", "/api/config", { body: { expected_revision: c.revision, set: { [path]: value }, unset: [] } })); }
  catch (e) { void loadConfig().catch(() => {}); toast("error", e instanceof Error ? e.message : String(e)); }
}
export const agentCatalog = signal<{ project: string | null; agents: any[] }>({ project: null, agents: [] });
export const sessionWorktrees = signal<Record<string, any | null>>({});
export const projectWorktrees = signal<Record<string, any | null>>({});
/** Live kernels (compact) and background bash jobs for the location strip and its modal. */
export const kernels = signal<any[]>([]);
export const bashJobs = signal<any[]>([]);
export const resourcesError = signal<string | null>(null);
export const resourcesOpen = signal(false);
/** The agent's browser tabs (`GET /api/browser/tabs`), every session's; `viewResources` filters them to the viewed tree. */
export const browserTabs = signal<any[]>([]);
export const resourcesKind = signal<"kernels" | "shells" | "browser" | "all">("all");
let resourcesInFlight = false;
let resourcesAgain = false;
let resourcesSeq = 0;
/** Read both lists together; a burst of kernel/shell events coalesces into one more read. */
export async function loadResources(): Promise<void> {
  if (resourcesInFlight) { resourcesAgain = true; return; }
  resourcesInFlight = true;
  try {
    do {
      resourcesAgain = false;
      const seq = ++resourcesSeq;
      const [k, j] = await Promise.all([
        request<any[]>("GET", "/api/kernel", { query: { summary: "1" } }),
        request<any[]>("GET", "/api/bash"),
      ]);
      // An older Core has no browser tabs; a failed read keeps the last list and never blocks the others.
      const tabs = await request<{ tabs: any[] }>("GET", "/api/browser/tabs").then((r) => r.tabs, () => null);
      if (seq === resourcesSeq) { kernels.set(k); bashJobs.set(j); if (tabs) browserTabs.set(tabs); resourcesError.set(null); }
    } while (resourcesAgain);
  } catch (e) {
    resourcesError.set(e instanceof Error ? e.message : String(e));
  } finally {
    resourcesInFlight = false;
  }
}

const browserSessionsInFlight = new Set<string>();
/** Read which browsers a session has used and whether it holds the Chrome grant; `browser.session` keeps it live. */
export async function loadBrowserSession(id: string | null | undefined = model.selected?.sessionId): Promise<void> {
  if (!id || browserSessionsInFlight.has(id)) return;
  browserSessionsInFlight.add(id);
  try {
    const b = await request<{ browsers: string[]; chrome_granted: boolean }>("GET", `/api/session/${id}/browser`);
    model.browserSessions.set(id, { browsers: Array.isArray(b.browsers) ? b.browsers : [], chrome_granted: !!b.chrome_granted });
    bump();
    void refreshBrowserWindow();
  } catch {
    // An older Core has no per-session browser state; the header shows no chip.
  } finally {
    browserSessionsInFlight.delete(id);
  }
}

/** Revoke a session's Chrome grant (`DELETE …/browser/chrome`); the `browser.session` event confirms it. */
export async function revokeChrome(id: string): Promise<void> {
  try {
    await request("DELETE", `/api/session/${id}/browser/chrome`);
    const held = model.browserSessions.get(id);
    if (held) { model.browserSessions.set(id, { ...held, chrome_granted: false }); bump(); }
  } catch (e) {
    toast("error", e instanceof Error ? e.message : String(e));
    void loadBrowserSession(id);
  }
}

export function rootSessionId(id: string): string | null {
  let session = model.sessions.get(id);
  for (let i = 0; session && i < model.sessions.size; i++) {
    if (!session.parent_id) return session.id;
    session = model.sessions.get(session.parent_id);
  }
  return null;
}
export function sessionTreeIds(id: string): string[] {
  const root = rootSessionId(id);
  return root ? model.tree(root) : [];
}
/** Kernels created by or used in, and shells started by, the viewed session tree. */
export function viewResources(): { kernels: any[]; jobs: any[]; tabs: any[] } {
  m();
  const id = viewed()?.id;
  if (!id) return { kernels: [], jobs: [], tabs: [] };
  const tree = new Set(sessionTreeIds(id));
  return {
    kernels: kernels().filter((k) => tree.has(k.created_by) || (Array.isArray(k.users) && k.users.some((user: string) => tree.has(user)))),
    jobs: bashJobs().filter((j) => tree.has(j.root) || tree.has(j.session_id)),
    tabs: browserTabs().filter((t) => tree.has(t.session)),
  };
}
/** `(live kernels, running background shells, browser tabs)` for the strip. */
export function resourceCounts(): { kernels: number; shells: number; tabs: number } {
  const r = viewResources();
  return { kernels: r.kernels.length, shells: r.jobs.filter((j) => j.status === "running").length, tabs: r.tabs.length };
}
export const compat = signal<Compat>({ kind: "unreported" });
export const banners = signal<Banner[]>([]);
export const dismissedBanners = signal<string[]>([]);
export const toasts = signal<Toast[]>([]);
export const notifications = signal<Toast[]>([]);
export const unread = signal(0);

// --- view state ---------------------------------------------------------------------------
export const leftOpen = signal(true);
/** The project rail stays beside the sidebar, open or closed, wherever the window has room for it. */
export const railShown = () => !phone && width() >= 560;
export const rightOpen = signal<boolean | null>(null); // null = default by width
export const leftTab = signal<"sessions" | "files" | "git">("sessions");
export const centre = signal<CentreView>("session");
export const previousCentre = signal<CentreView>("session");
export const currentProject = signal<string | null>(null);
/** Sessions opened in the workspace header, in the order they were opened. */
export const openedTabs = signal<string[]>([]);
export const scopeAll = signal(false);
export const archivedFilter = signal(false);
/** Finished automation runs in the session list (off by default; running or waiting runs always show). */
export const automationFilter = signal(false);
/** Whether the session list shows this session as far as automations go (the TUI's `automation_run_listed`). */
export function automationRunListed(s: Session): boolean {
  if (s.launched_by !== "automation" || automationFilter() || model.isBusy(s.id)) return true;
  const tree = model.tree(s.id);
  for (const a of model.approvals.values()) if (tree.includes(a.session_id)) return true;
  for (const q of model.questions.values()) if (tree.includes(q.session_id)) return true;
  return false;
}
export const drawer = signal<"left" | "right" | "notifications" | null>(null);
export const paletteOpen = signal(false);
/** The session switcher (ctrl/cmd+k): every root session, or the current project's when `scopeAll` is off. */
export const switcherOpen = signal(false);
/** The query `/search <text>` asks the switcher to open with; the switcher takes it when it mounts. */
export const switcherQuery = signal("");
/** The worktree details modal (`session.worktree_info`). */
export const worktreeInfoOpen = signal(false);
/** A simple list picker for catalog-backed choices (model, effort, agent). */
export type PickerItem = { id: string; label: string; hint?: string; detail?: string[]; run: () => void | Promise<void> };
/** The composer's inline catalog list (model, agent, effort): the same data the modal Picker shows,
 * rendered in the completion overlay above the card. `own` is opened from a chip or command and owns
 * its query (typing filters it without touching the draft); `argument` follows `/model <filter>` text. */
export type InlinePickerKind = "agent" | "model" | "effort";
export type InlinePickerState = {
  kind: InlinePickerKind;
  title: string;
  mode: "own" | "argument";
  query: string;
  /** The draft as it was when an `own` list opened; typing filters and the draft is put back to this. */
  base: string;
  items: PickerItem[];
  note?: string;
};
/** The projects overview (PLAN 15.4): the selected row and the projects whose archived sessions are shown. */
export const projectsOverview = signal<null | { cursor: number; archived: string[] }>(null);
/** The keyboard flow from an empty composer: the session list, then the project rail, which holds the keys. */
/** The composer has the keyboard focus. */
export const composerFocused = signal(false);
/** A question's context line (the composer's input, plan 47) has the caret and the question has options: Esc goes back to them. */
export const questionLine = signal(false);
export const flowStage = signal<null | "sessions" | "projects">(null);
/** The project the flow's Up/Down has selected in the project list. */
/** The session the flow's Up/Down has selected in the session list. */
export const flowSession = signal<string | null>(null);
export const flowProject = signal<string | null>(null);
export const picker = signal<null | { title: string; items: PickerItem[]; note?: string }>(null);
/** The composer's inline catalog list; see InlinePickerState. */
export const inlinePicker = signal<InlinePickerState | null>(null);
export const confirmDialog = signal<null | { title: string; body: string; confirm: string; destructive: boolean; run: () => Promise<void> | void; /** A third choice between Cancel and the primary action (Discard beside Save). */ alt?: { label: string; run: () => Promise<void> | void; testID?: string }; busy?: boolean; error?: string; bracketActions?: boolean; scrollBody?: boolean }>(null);

// --- recorder (plan 54, desktop and web only) ----------------------------------------------
/** This client's capture controller snapshot; null until it is created. */
export const recorderSnapshot = signal<RecorderSnapshot | null>(null);
/** Core's authoritative public state for the recording the client is showing. */
export const recorderCore = signal<RecorderCoreInput | null>(null);
/** Durable transcript state, keyed by recording and generation. */
export const recorderTranscript = signal<RecorderTranscriptState>(emptyTranscript());
/** `GET /api/recordings?limit=50` for the Recent page and selection. */
export const recorderRecent = signal<RecorderRecentRecording[]>([]);
export const recorderRecentLimit = signal(50);
export const recorderRecentSelected = signal(0);
export const recorderOpen = signal(false);
export const recorderPage = signal<RecorderPage>("recorder");
/** A button id, `recent.<n>`, `jump_live`, or null when the focused view goes away. */
export const recorderFocus = signal<string | null>(null);
export const recorderFollow = signal(true);
/** A transcript offset per recording id, kept while the modal is minimised or closed. */
export const recorderScroll = signal<Record<string, number>>({});
/** The interrupted pill has been seen for the current recording in this client. */
export const recorderSeenInterrupted = signal(false);
export const recorderFailure = signal<{ kind?: string | null; reason?: string | null } | null>(null);
export const recorderSource = signal<{ device?: string | null; host?: string | null }>({ device: null, host: "this computer" });
/** The quit confirmation (Stop and exit / Keep recording) is open. */
export const recorderQuitPrompt = signal(false);
/** The recorder's live-region announcement. */
export const recorderAnnouncement = signal("");
/**
 * Launch recovery of pending create intents: Start stays unavailable until it
 * has run, and a full Core create guard keeps it unavailable until a restart.
 */
export const recorderStartup = signal<{
  ready: boolean;
  recovering: boolean;
  restartRequired: boolean;
  error: string | null;
  issues: string[];
  storagePersistent: boolean | null;
  storageReason: string | null;
}>({
  ready: false, recovering: true, restartRequired: false, error: null, issues: [],
  storagePersistent: null, storageReason: null,
});
/** The event stream this client is bound to, for the recorder's rebind and create calls. */
export const recorderStreamId = signal<string | null>(null);
/** Hooks the recorder UI installs; sync delivers global events and reconnects through them. */
export const recorderHooks: {
  event?: (event: { type: string; data?: any }) => void;
  connected?: () => void;
  closed?: () => void;
} = {};
/** The Automations list installs this; sync delivers `automation.*` events through it (src/automations.ts). */
export const automationHooks: { event?: (event: { type: string; data?: any }) => void } = {};
export const renaming = signal(false);
export const addProjectOpen = signal(false);
/** Choices made before a session exists; consumed by its creation request. */
/** `worktree`: ask the agent to start in a new Git worktree (plan 48); off for every new draft. */
export const sessionDraft = signal<{ agent?: string; model?: string; effort?: string; disabled_tools?: string[]; worktree?: boolean }>({});
export const firstPrompts = signal<Record<string, { text: string; images: number; session?: string; choices: ReturnType<typeof sessionDraft> }>>({});
/** The session whose first message just settled. */
export const firstPin = signal<string | null>(null);
export function pendingFirstPrompt() {
  m();
  const pending = firstPrompts()[currentProject() ?? ""];
  return pending && pending.session === model.selected?.sessionId && !(model.selected?.loaded && model.selected.messages.some((m) => m.role === "user")) ? pending : null;
}
function finishFirstPrompt() {
  const project = currentProject() ?? "";
  const pending = firstPrompts()[project];
  if (pending?.session && pending.session === model.selected?.sessionId && model.selected.loaded && model.selected.messages.some((m) => m.role === "user")) {
    firstPrompts.update((all) => { const next = { ...all }; delete next[project]; return next; });
    firstPin.set(pending.session);
    if (sessionDraft() === pending.choices) sessionDraft.set({});
  }
}
export const draft = signal<Record<string, string>>({});
/** Core's starting context (PLAN K4) for the draft in `key`; a newer draft ignores a late older answer. */
export const draftContext = signal<{ key: string; planKey: string; data: { model?: string; used: number; window: number | null; parts: { instructions: number; tools: number; instruction_file: number; skills?: number; mcp?: number; worktree?: number }; tools: string[]; skills: any[]; mcp: any[]; session?: { effort: string | null }; worktree?: WorktreeOffer } } | null>(null);
/** Core's answer about the draft's worktree switch (`POST /api/draft/context`). */
export type WorktreeOffer = { available: boolean; on?: boolean; branch?: string | null; head?: string; dirty?: boolean; changes?: number; notice?: string };
let draftSeq = 0;
export const draftContextKey = (project: string, d = sessionDraft()) => JSON.stringify([project, d.agent ?? null, d.model ?? null, d.effort ?? null, d.disabled_tools ?? null, !!d.worktree]);
/** The draft fields that change the context itself. Effort steers the model; it is not context. The worktree switch
 * adds two workspace tools, but the last plan stays on screen until Core answers, so the rows keep their places. */
export const draftContextPlanKey = (project: string, d = sessionDraft()) => JSON.stringify([project, d.agent ?? null, d.model ?? null, d.disabled_tools ?? null]);
/** Core's plan for the current draft's context. An effort change keeps it while Core re-plans. */
export function draftPlanContext(project: string) {
  const answer = draftContext();
  return answer && answer.planKey === draftContextPlanKey(project) ? answer.data : null;
}
/** The draft key last asked for: the same draft is asked once, until `force` or a failure. */
let draftAsked: string | null = null;
export async function loadDraftContext(project: string, force = false) {
  const d = sessionDraft(), key = draftContextKey(project, d);
  if (!force && key === draftAsked) return;
  draftAsked = key;
  const seq = ++draftSeq;
  try {
    const data = await request<any>("POST", "/api/draft/context", { body: { project, agent: d.agent, model: d.model || undefined, effort: d.effort, disabled_tools: d.disabled_tools, ...(d.worktree ? { worktree: true } : {}) } });
    if (seq === draftSeq) draftContext.set({ key, planKey: draftContextPlanKey(project, d), data });
  } catch {
    if (seq === draftSeq) draftAsked = null; // the client-side estimate stays; the next change asks again
  }
}
/** Core's last draft answer for the project, kept while a changed draft is asked again (so rows do not blink). */
export function draftLastAnswer(project: string) {
  const answer = draftContext();
  if (!answer) return null;
  try { return JSON.parse(answer.key)[0] === project ? answer.data : null; } catch { return null; }
}
/** Keep an off tool in the modal while Core replans after it is switched back on. */
export function draftLastToolNames(project: string): string[] {
  const answer = draftContext();
  if (!answer) return [];
  const [id, agent, model, effort, off] = JSON.parse(answer.planKey);
  const draft = sessionDraft();
  if (id !== project || agent !== (draft.agent ?? null) || model !== (draft.model ?? null) || effort !== (draft.effort ?? null)) return [];
  return [...answer.data.tools ?? [], ...((off ?? []) as string[]).filter((name) => !name.includes(":"))];
}
/** The project's worktree switch, from Core's last draft answer for it; null outside Git or before Core answers. */
export function draftWorktreeOffer(project: string): WorktreeOffer | null {
  const worktree = draftLastAnswer(project)?.worktree;
  return worktree?.available ? worktree : null;
}
/** A project-rail drag in progress: the dragged project, its insertion index among the rail's projects, and whether Esc cancelled it. */
export const railDrag = signal<{ id: string; to: number; cancelled: boolean } | null>(null);
export const waitIndex = signal(0);
export const tick = signal(Date.now());
export const settingsSection = signal<string | null>(null);
/** Whether the Settings section rail has focus (the pane is entered with Enter or a section press). */
export const settingsNavFocused = signal(true);
/** The Settings choice being edited in place (Enter on an enum row): ←/→ choose the draft, Enter sets it, Esc cancels. */
export const settingsEdit = signal<{ id: string; draft: string } | null>(null);
/** The keyboard-reachable choice rows of the open Settings pane (registered by `Seg` with an `id`), by setting id. */
export const settingsSegs = new Map<string, { options: string[]; value: () => string; pick: (value: string) => void }>();
/** Search has its own focus and results; the previous pane stays selected until a jump. */
export const settingsSearchActive = signal(false);
export const settingsQuery = signal("");
/** The agent detail page drilled into (`agents/<name>`); the section rail and page content come from `settingsSection`. */
export const settingsPage = signal<string | null>(null);
/** The provider whose connection/sign-in modal is open. */
export const providerDetail = signal<string | null>(null);
/** The last `provider.login` state per provider: pending sign-ins show their code and link on the provider's row. */
export const providerLogins = signal<Record<string, { status: string; message?: string | null; verification_uri?: string | null; user_code?: string | null }>>({});
/** Bumped by `agents.changed` and provider changes so open Settings pages reload. */
export const settingsReload = signal(0);
export const themeChoice = signal<"system" | "light" | "dark">("system");
export const prefs = signal<Record<string, boolean | number | string>>({});
export type TimelineDetail = "low" | "medium" | "high";
export const timelineDetail = signal<TimelineDetail>("medium");
/** The timeline shows a subdued scroll bar while scrolling (`appearance.scrollbar`). */
export const scrollBarOn = signal(true);
/** The message rail at the timeline's right edge (`appearance.turn_rail`). */
export const turnRailOn = signal(true);
/** Explicit open/closed state for timeline groups and tool details. */
export const timelineOpen = signal<Record<string, boolean>>({});
export const scrolledUp = signal(false);
export type SidebarRowTarget = { kind: "session" | "project"; id: string };
export const focusedSidebarRow = signal<SidebarRowTarget | null>(null);
export const sidebarRowMenu = signal<SidebarRowTarget | null>(null);
/** How the row menu opened: at the row's action button (a click, Shift+F10) or at the pointer (right click, long press). */
export const sidebarRowMenuAt = signal<"trigger" | "pointer">("trigger");
export const focusedTool = signal<{ key: string; clipped: boolean; toggleRaw: () => void } | null>(null);
export const toolOutputAll = signal<Record<string, boolean>>({});

/** The native builds talk to a Core on the network; the web build's host proxies the same-origin API. */
export const native = platform.os !== "web";
/** A phone or tablet: hover-only affordances have to stay visible, and targets stay finger-sized. */
export const touch = platform.idiom === "phone" || platform.idiom === "pad" || (platform.os === "web" && PWA);
/** Review builds only (`NEXUS_PHONE_PREVIEW=1 npm run gen`): a web build is the phone client, for screenshots in a browser. */
const previewPhone = platform.os === "web" && PHONE_PREVIEW;
/** The installable phone client (plans/63-pwa-experiment.md): `NEXUS_PWA=1` makes the web build the phone client. */
const pwaClient = pwaPhone(platform.os, PWA);
export const phone = mobileClient(native, platform.os, platform.idiom) || previewPhone || pwaClient;
export const phonePage = signal<import("./mobile").PhonePage>("sessions");
/** The saved Core address; null until the Connect screen has one. */
export const coreUrl = signal<string | null>(null);
/** True once the saved address has been read (immediately on the web, which has none). */
export const coreReady = signal(!native);
const CORE_KEY = "nexus.core";
/** The local Core's default address; macOS retries it without a Connect screen. */
const LOCAL_CORE = "http://127.0.0.1:4747";

/** `host:port`, with `http://` assumed when no scheme is given; a path prefix is kept. */
export function normalizeCoreUrl(raw: string): string {
  const text = raw.trim();
  if (!text) throw new Error("Enter the Core address");
  let url: URL;
  try { url = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(text) ? text : `http://${text}`); }
  catch { throw new Error("That is not a valid address"); }
  if (url.protocol !== "http:" && url.protocol !== "https:") throw new Error("Use an http:// or https:// address");
  return `${url.protocol}//${url.host}${url.pathname.replace(/\/+$/, "")}`;
}

/** Check that the address answers, then save it; the Connect screen shows the reason when it does not. */
export async function connectCore(raw: string): Promise<void> {
  const url = normalizeCoreUrl(raw);
  const previous = apiBase();
  setApiBase(url);
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), 8000);
  try {
    await request("GET", "/api/info", { signal: abort.signal });
  } catch (e) {
    setApiBase(previous);
    if (e instanceof ApiError && e.status === 401) {
      throw new Error(platform.os === "macos"
        ? "This Core asks for a token and ~/.nexus/daemon.json did not match it. Start Core from this Mac account, or use a LAN address."
        : "This Core asks for a token. Restart it with NEXUS_HOST=0.0.0.0 so a native app can connect without one.");
    }
    const reason = e instanceof Error ? e.message : String(e);
    const hint = /transport security|secure connection/i.test(reason)
      ? "iOS blocked plain HTTP here: use an https:// address."
      : "Check the address, that Core is running with NEXUS_HOST=0.0.0.0, and that this device can reach it.";
    throw new Error(`Nexus Core did not answer at ${url}. ${hint} (${reason})`);
  } finally {
    clearTimeout(timer);
  }
  coreUrl.set(url);
  coreReady.set(true);
  try { await Storage.setItem(CORE_KEY, url); } catch {}
  splashStart();
  sync.restart();
  loadComposerData();
}

/** A loopback address, where the macOS app uses the token in daemon.json. */
function isLoopbackUrl(url: string): boolean {
  try { const host = new URL(url).hostname; return host === "127.0.0.1" || host === "::1" || host === "[::1]" || host === "localhost"; }
  catch { return false; }
}

/**
 * Read the saved address at startup. On macOS a running local Core's daemon.json wins
 * when there is no saved address or the saved one is loopback: its token is then read
 * by the transport, so the app never asks for one. A saved LAN address stays chosen.
 */
export async function loadCoreUrl(): Promise<void> {
  if (!native) { coreReady.set(true); return; }
  let saved = "";
  try { saved = (await Storage.getItem(CORE_KEY)) ?? ""; } catch {}
  const daemon = await localCore();
  if (daemon && (!saved || isLoopbackUrl(saved))) { setApiBase(daemon.url); coreUrl.set(daemon.url); }
  else if (saved) { setApiBase(saved); coreUrl.set(saved); }
  else if (platform.os === "macos") { setApiBase(LOCAL_CORE); coreUrl.set(LOCAL_CORE); }
  coreReady.set(true);
  if (!coreUrl()) splashDismiss();
}

export const width = () => windowSize().width;
export const NARROW = 800;
export const isNarrow = computed(() => windowSize().width < NARROW);
/** At or above this width an open file or diff panel sits beside the timeline; below it, it slides over the body. */

// Per-client view settings (Settings rows with scope = "client") persist in NSH Storage.
export async function loadPrefs() {
  try {
    const raw = await Storage.getItem("nexus.prefs");
    if (raw) {
      const p = JSON.parse(raw);
      prefs.set(p.prefs ?? {});
      if (p.theme) themeChoice.set(p.theme);
      if (typeof p.leftOpen === "boolean") leftOpen.set(p.leftOpen);
      if (typeof p.rightOpen === "boolean") rightOpen.set(p.rightOpen);
      if (p.leftTab) leftTab.set(p.leftTab);
      const detail = p.timelineDetail ?? p.prefs?.["appearance.timeline_detail"];
      if (detail === "low" || detail === "medium" || detail === "high") timelineDetail.set(detail);
      if (typeof p.scrollBar === "boolean") scrollBarOn.set(p.scrollBar);
      if (typeof p.turnRail === "boolean") turnRailOn.set(p.turnRail);
    }
  } catch {}
}
export function savePrefs() {
  try { void Storage.setItem("nexus.prefs", JSON.stringify({ prefs: prefs(), theme: themeChoice(), leftOpen: leftOpen(), rightOpen: rightOpen(), leftTab: leftTab(), timelineDetail: timelineDetail(), scrollBar: scrollBarOn(), turnRail: turnRailOn() })); } catch {}
}

/** Notification sounds are on unless Settings turned them off. */
export function notificationSoundsOn(): boolean {
  return prefs()["notifications.sound"] !== false;
}
export function setNotificationSounds(on: boolean) {
  prefs.update((p) => ({ ...p, "notifications.sound": on }));
  savePrefs();
}

export function setScrollBar(on: boolean) {
  scrollBarOn.set(on);
  savePrefs();
}

export function setTurnRail(on: boolean) {
  turnRailOn.set(on);
  savePrefs();
}

export function setTimelineDetail(level: TimelineDetail) {
  timelineDetail.set(level);
  if (config()) void patchConfig("ui.detail", level);
  timelineOpen.update((open) => Object.fromEntries(Object.entries(open).filter(([key]) => !key.startsWith("group:") && !key.startsWith("tool:"))));
  toolOutputAll.set({});
  savePrefs();
  toast("info", `Detail: ${level}`);
}

export function bump() { rev.update((n) => n + 1); listRev.update((n) => n + 1); }
/** Read the model reactively: components call `m()`. */
export const m = (): Model => { rev(); return model; };

// --- catalog and location data ---------------------------------------------------------------
let modelsAsked = false;
const rememberedRequests = new Map<string, Promise<unknown>>();
const agentCache = new Map<string, any[]>();
const agentRequests = new Set<string>();
const sessionWorktreeRequests = new Set<string>();
const projectWorktreeRequests = new Set<string>();
const sessionWorktreeSeq = new Map<string, number>();
const projectWorktreeSeq = new Map<string, number>();
/** The session directory each session's worktree listing was requested for. */
const worktreeDirectories = new Map<string, string>();

/** The model a new session for this agent starts with, in any project, or "" when none was ever selected. Asks Core once per agent; `refresh` asks again. */
export function rememberedModel(_project: string | null | undefined, agent: string, refresh = false): string {
  if (refresh || !rememberedRequests.has(agent)) {
    const query = new URLSearchParams({ agent });
    const pending = request<{ model: string; source?: string }>("GET", `/api/model/last?${query}`)
      .then((r) => {
        if (rememberedRequests.get(agent) === pending) remembered.update((all) => ({ ...all, [agent]: r }));
      })
      .catch(() => { if (rememberedRequests.get(agent) === pending) rememberedRequests.delete(agent); });
    rememberedRequests.set(agent, pending);
  }
  return remembered()[agent]?.model ?? "";
}

export async function rememberSessionModel(agent: string, model: string, effort?: string) {
  await request("POST", "/api/model/last", { body: { agent, model, ...(effort !== undefined ? { effort } : {}) } });
  rememberedRequests.delete(agent);
  remembered.update((all) => ({ ...all, [agent]: { model, source: "agent" } }));
}

/** Show Core's creation plan; use the catalog and model memory while it is unavailable. */
export function draftModelRef(project = currentProject()): string {
  const chosen = sessionDraft().model;
  if (chosen) return chosen;
  const planned = project ? draftPlanContext(project)?.model : undefined;
  if (planned !== undefined) return planned;
  const agent = sessionDraft().agent ?? (config()?.values?.defaults?.agent || "build");
  const last = rememberedModel(project, agent);
  const pinned = agentCatalog().agents.find((a) => a.name === agent)?.model;
  return remembered()[agent]?.source === "agent" ? last : pinned || last;
}

export function loadComposerData(project = currentProject()) {
  if (!modelsAsked) {
    modelsAsked = true;
    void reloadModelCatalog().catch(() => { modelsAsked = false; });
  }
  const key = project ?? "";
  if (agentCache.has(key)) {
    if (agentCatalog().project !== project) agentCatalog.set({ project, agents: agentCache.get(key)! });
  } else if (!agentRequests.has(key)) {
    agentRequests.add(key);
    void request<any>("GET", "/api/agent", { query: project ? { project } : undefined }).then((r) => {
      const agents = r.agents ?? [];
      agentCache.set(key, agents);
      if ((currentProject() ?? "") === key) agentCatalog.set({ project, agents });
    }).catch(() => { agentRequests.delete(key); });
  }
}

/** Refresh the Core-backed catalog and keep the composer/settings views in sync. */
export async function reloadModelCatalog() {
  const response = await request<any>("GET", "/api/model");
  modelCatalog.set(response.models ?? []);
  catalogSource.set(response.source ?? "");
  return response;
}

export function loadSessionWorktrees(id: string, refresh = false) {
  if (!refresh && (sessionWorktreeRequests.has(id) || Object.prototype.hasOwnProperty.call(sessionWorktrees(), id))) return;
  sessionWorktreeRequests.add(id);
  const directory = model.sessions.get(id)?.directory;
  if (directory) worktreeDirectories.set(id, directory);
  const seq = (sessionWorktreeSeq.get(id) ?? 0) + 1;
  sessionWorktreeSeq.set(id, seq);
  void request<any>("GET", `/api/session/${id}/worktrees`).then((data) => {
    if (sessionWorktreeSeq.get(id) === seq) sessionWorktrees.update((all) => ({ ...all, [id]: data }));
  }).catch(() => {
    if (sessionWorktreeSeq.get(id) === seq) sessionWorktrees.update((all) => ({ ...all, [id]: null }));
  }).finally(() => {
    if (sessionWorktreeSeq.get(id) === seq) sessionWorktreeRequests.delete(id);
  });
}

export function loadProjectWorktrees(id: string, refresh = false) {
  if (!refresh && (projectWorktreeRequests.has(id) || Object.prototype.hasOwnProperty.call(projectWorktrees(), id))) return;
  projectWorktreeRequests.add(id);
  const seq = (projectWorktreeSeq.get(id) ?? 0) + 1;
  projectWorktreeSeq.set(id, seq);
  void request<any>("GET", `/api/project/${id}/worktrees`).then((data) => {
    if (projectWorktreeSeq.get(id) === seq) projectWorktrees.update((all) => ({ ...all, [id]: data }));
  }).catch(() => {
    if (projectWorktreeSeq.get(id) === seq) projectWorktrees.update((all) => ({ ...all, [id]: null }));
  }).finally(() => {
    if (projectWorktreeSeq.get(id) === seq) projectWorktreeRequests.delete(id);
  });
}

/** The most-specific checkout containing a directory (path-component aware). */
export function worktreeForDirectory(directory: string, listing: any | null | undefined): any | null {
  const trees = listing?.worktrees;
  if (!Array.isArray(trees)) return null;
  return trees
    .filter((tree: any) => {
      const root = typeof tree?.path === "string" ? tree.path.replace(/\/$/, "") : "";
      return root && (directory === root || directory.startsWith(`${root}/`));
    })
    .sort((a: any, b: any) => String(b.path).length - String(a.path).length)[0] ?? null;
}

/**
 * The listing the viewed session's directory is in: its own session listing when that contains
 * the directory, else the project's listing (a relocation can leave the session read behind).
 * One lookup feeds the strip, the linked-worktree predicate and the details modal.
 */
export function worktreeListingForSession(): any | null {
  m();
  const s = viewed();
  const p = currentProject();
  const directory = s?.directory ?? (p ? model.projects.get(p)?.path : undefined);
  const cached = s ? sessionWorktrees()[s.id] ?? null : null;
  const mine = cached && (!cached.session_directory || cached.session_directory === directory) ? cached : null;
  const project = p ? projectWorktrees()[p] ?? null : null;
  if (directory && worktreeForDirectory(directory, mine)) return mine;
  if (directory && worktreeForDirectory(directory, project)) return project;
  return null;
}

export function currentWorktree() {
  m();
  const s = viewed();
  const p = currentProject();
  const directory = s?.directory ?? (p ? model.projects.get(p)?.path : undefined);
  if (!directory) return null;
  return worktreeForDirectory(directory, worktreeListingForSession());
}

// --- alerts -----------------------------------------------------------------------------
let toastId = 1;
/** Toasts drawn at once; the rest queue behind `+N more` and start their timer when first drawn. */
export const TOAST_VISIBLE = 3;
const TOAST_QUEUE = 20;
const timed = new Set<number>();
/** The alert whose full text is open in the detail modal (D15). */
export const alertDetail = signal<Toast | null>(null);
/** One row of `GET /api/usage` (K11): a connected provider with its plan and limit windows, notes, or why it could not be read. */
export interface UsageProvider { id: string; label?: string; plan?: string; error?: string | null; notes?: string[]; dashboard_url?: string; reset_credits?: { available: number; expires_at?: number[] } | null; windows?: { label?: string; used_percent?: number | null; resets_at?: number | null; period_seconds?: number | null; kind?: string; detail?: string }[] }
/** The open provider-usage dialog (`app.usage`); `null` when closed. */
/** The last `GET /api/usage` snapshot, kept for the rail's Usage preview (read on first hover, never refreshed by it). */
export const usageSnapshot = signal<{ providers: UsageProvider[]; fetched?: number | null } | null>(null);
export const usageDialog = signal<{ providers: UsageProvider[]; loading: boolean; missing?: boolean; fetched?: number | null } | null>(null);
/**
 * The toast's `text` is the whole message and stays on the record (notifications, detail modal). The
 * card shows a title and an optional body: the first line, or the text up to an early `: `.
 */
export function splitAlert(text: string): { title: string; body: string; inline: boolean } {
  const lines = text.split("\n");
  if (lines.length > 1) return { title: lines[0], body: lines.slice(1).join(" ").trim(), inline: false };
  const i = text.indexOf(": ");
  // An early `: ` ends a bold lead-in; the text stays one run, so it reads whole to screen readers and search.
  if (i > 0 && i <= 40) return { title: text.slice(0, i), body: text.slice(i), inline: true };
  return { title: text, body: "", inline: false };
}
function startTimers() {
  for (const t of toasts().slice(0, TOAST_VISIBLE)) {
    if (timed.has(t.id)) continue;
    timed.add(t.id);
    setTimeout(() => dismissToast(t.id), t.level === "error" ? 8000 : 4000);
  }
}
export function toast(level: Toast["level"], text: string, session?: string) {
  const t: Toast = { id: toastId++, level, text, at: Date.now(), ...(session ? { session } : {}) };
  toasts.update((l) => [...l, t].slice(-TOAST_QUEUE));
  notifications.update((l) => [t, ...l].slice(0, 100));
  unread.update((n) => n + 1);
  startTimers();
}
export const openAlert = (t: Toast) => { alertDetail.set(t); dismissToast(t.id); };
export const dismissToast = (id: number) => { toasts.update((l) => l.filter((x) => x.id !== id)); timed.delete(id); startTimers(); };

// --- sync ---------------------------------------------------------------------------------
let loadingOlder = false;
const olderFailed = new Set<string>();
/** The page of messages before the oldest loaded one (`turn.load_older`); `manual` retries a session that failed. */
export async function loadOlderMessages(manual = false) {
  const sel = model.selected;
  const first = sel?.messages[0];
  if (!sel || !first || loadingOlder) return;
  loadingOlder = true;
  try {
    const page = await request<OlderPage>("GET", `/api/session/${sel.sessionId}/message`, { query: { limit: MESSAGE_PAGE, before: first.seq, turns: 1 } });
    olderFailed.delete(sel.sessionId);
    model.prependHistory(sel.sessionId, { messages: page.messages, more: page.more, turns: page.turns ?? [], turnsMoreBefore: !!page.turns_more_before, floor: page.floor ?? null });
    bump();
  } catch (e) {
    olderFailed.add(sel.sessionId);
    toast("error", `Older messages failed to load: ${e instanceof ApiError ? e.message : String(e)}`);
  }
  loadingOlder = false;
  if (!manual) autoLoadOlder();
}
/** A running session shows everything: its older pages load by themselves (an idle one waits for the button). */
function autoLoadOlder() {
  const sel = model.selected;
  if (!sel || !sel.loaded || !sel.messagesMore || loadingOlder || olderFailed.has(sel.sessionId)) return;
  if (!model.running.has(sel.sessionId)) return;
  void loadOlderMessages();
}

const host: SyncHost = {
  model,
  canStart: true,
  sessionLoaded(id, full) {
    const cur = model.sessions.get(id);
    if (cur && full.revision >= cur.revision) { model.sessions.set(id, { ...cur, ...normalizeSession(full), status: full.status ?? cur.status }); model.markChanged(); }
  },
  historyLoaded(id, info) {
    if (prefs()["debug.timing"] !== true) return;
    const line = `history ms=${info.ms} open_ms=${info.open_ms} requests=${info.requests} messages=${info.messages} turns=${info.turns}`;
    timingLog.update((all) => [...all, { session: id, line }]);
    console.info(`[nexus timing] ${id} ${line}`);
  },
  setConnection(c) {
    connection.set(c);
    if (c.kind === "live") {
      flushQueuedContinues.fn();
      splashReach(4);
      splashFinish();
    } else if (c.kind === "offline" || c.kind === "auth_failed" || c.kind === "incompatible"
      || (c.kind === "reconnecting" && c.attempt >= 2)) {
      splashDismiss();
    }
  },
  setInfo(i, c) { info.set(i); compat.set(c); coreStale.set(!!i.stale); splashReach(1); },
  setStale(stale) { coreStale.set(stale); },
  addBanner(b) { banners.update((l) => [...l.filter((x) => x.kind !== b.kind), b]); },
  changed(touched) { scheduleChanged(touched); },
  streamed() { bumpStream(); },
  inspectorEvent(e) { inspectorHooks.event?.(e); receiveBtw(e); },
  snapshotApplied() { pendingTurns.update((all) => Object.fromEntries(Object.entries(all).filter(([, p]) => !p.accepted || p.queued))); inspectorHooks.invalidate?.(); splashReach(2); reconcileSelection(); void loadConfig().catch(() => {}); void loadResources(); void loadBrowserSession(); },
  configChanged() { void loadConfig().catch(() => {}); },
  resourcesChanged() { void loadResources(); },
  settingsEvent(e) {
    if (e.type.startsWith("mcp.")) { mcpEvent(e.type, (e.data ?? {}) as Record<string, unknown>); return; }
    if (e.type === "provider.login") {
      const d = e.data as { provider: string; status: string };
      providerLogins.update((all) => ({ ...all, [d.provider]: d }));
      if (d.status === "pending") return;
    }
    settingsReload.update((n) => n + 1);
  },
  contextChanged(id) { void loadContext(id).catch(() => {}); },
  inputsChanged(id) { void loadInputs(id).catch(() => {}); },
  sessionFinished(id) { if (notificationSoundsOn()) playNotificationCue("finished"); void notifySession("finished", id, model.sessions.get(id)?.title ?? "", model.selected?.sessionId ?? null); },
  sessionInput(id) { if (notificationSoundsOn()) playNotificationCue("input"); void notifySession("input", id, model.sessions.get(id)?.title ?? "", model.selected?.sessionId ?? null); },
  handoffEvent(e) {
    if (e.type === "session.handoff_failed") { if ((e.data as any)?.reason === "auto") toast("warning", `Automatic handoff failed: ${(e.data as any)?.error ?? "unknown error"}`); return; }
    const d = e.data as { reason?: string; to?: string };
    if (d?.reason === "auto" && d.to && e.session_id === viewed()?.id) {
      toast("info", "Context was nearly full: continued in a new session");
      void selectSession(d.to);
    }
  },
  eventSeen(e) { settlePending(e.type, e.session_id ?? undefined, e.data); },
  globalEvent(e) {
    if (e.type === "voice.progress") receiveVoiceProgress(e.data);
    else if (e.type === "browser.install") receiveBrowserInstall(e.data);
    else if (e.type === "browser.window") receiveBrowserWindow(e.data);
    else if (e.type.startsWith("manager.")) managerHooks.event?.(e);
    else if (e.type.startsWith("recorder.")) recorderHooks.event?.(e);
    else if (e.type.startsWith("automation.")) automationHooks.event?.(e);
    else handleGlobalEvent(e);
  },
  streamConnected(streamId) { recorderStreamId.set(streamId); viewReporter.connected(streamId); managerHooks.connected?.(streamId); recorderHooks.connected?.(); },
  streamClosed(streamId) { if (recorderStreamId() === streamId) recorderStreamId.set(null); viewReporter.closed(streamId); managerHooks.closed?.(streamId); recorderHooks.closed?.(); },
};
export const sync = new Sync(host);
/** The sync host, exported for the coalescing test. */
export const syncHost = host;
listenNotificationPresses((id) => void selectSession(id));

/** Core's ephemeral view registry; a rejected client id asks for a fresh stream. */
export const viewReporter = new ViewReporter({ onMismatch: () => sync.forceSnapshot() });

/**
 * What this client is showing, as ids plus the shared panel label. A selected
 * session implies its project, so the reported pair is never transiently mixed.
 */
export function currentClientView(): ClientView {
  m();
  const session = viewed()?.id ?? null;
  const project = session
    ? model.sessions.get(session)?.project_id ?? currentProject()
    : currentProject();
  // NSH has no Git diff panel (the Git sidebar is a status list); the editor's
  // draft-vs-disk diff is still the file panel, never the TUI's `diff` panel.
  const panel = phone || centre() === "settings" ? null
    : openFile() !== null ? "file" as const
    : leftTab() === "files" && (isNarrow() ? drawer() === "left" : leftOpen()) ? "files" as const
    : null;
  return { project: project ?? null, session, panel };
}

let viewSent: ClientView | null = null;
/** Tell the reporter when the view changed. The stream id and retries stay its business. */
export function syncView() {
  const view = currentClientView();
  if (sameClientView(viewSent, view)) return;
  viewSent = view;
  viewReporter.setView(view);
}

function reconcileSelection() {
  closeArchivedTabs();
  if (model.selectedDeleted) {
    toast("info", "That session was deleted.");
    model.selectedDeleted = null;
    centre.set("new_session");
  }
  if (currentProject() && !model.projects.has(currentProject()!)) currentProject.set(null);
  if (!currentProject()) {
    const sel = model.selected && model.sessions.get(model.selected.sessionId);
    const p = sel?.project_id ?? (model.projectsRecent().find((x) => x.status !== "inactive") ?? model.projectsRecent()[0])?.id ?? null;
    if (p) currentProject.set(p);
  }
  const selected = model.selected?.sessionId;
  const project = selected ? model.sessions.get(selected)?.project_id : currentProject();
  if (project) loadComposerData(project);
  if (selected) {
    loadSessionWorktrees(selected);
    // A directory move updates the session view (`session.updated` after the move): reload the
    // worktrees when its directory differs from the one they were read for.
    const directory = model.sessions.get(selected)?.directory;
    const seen = worktreeDirectories.get(selected);
    if (directory && seen !== undefined && seen !== directory) loadSessionWorktrees(selected, true);
  } else if (project) {
    loadProjectWorktrees(project);
  }
}

export function startApp() {
  if (native) {
    // A native app reaches Core directly and cannot start it; the Connect screen owns the rest.
    host.canStart = false;
    void loadCoreUrl().then(() => {
      if (!coreUrl()) return;
      sync.start();
      loadComposerData();
    });
  } else {
    void fetch(`${apiBase()}/__nexus/host`).then((r) => r.json()).then((h) => {
      host.canStart = !!h.canStart;
      if (typeof h.userHome === "string") userHome.set(h.userHome);
    }).catch(() => {});
    sync.start();
    loadComposerData();
  }
  setInterval(() => { const c = connection(); if (c.kind === "reconnecting" || model.running.size || Object.keys(pendingTurns()).length) tick.set(Date.now()); }, 1000);
}

let inventorySeq = 0;
/** Load the new-session skill and MCP choices for the currently selected project. */
export function loadStartingInventory(project: string, refresh = false) {
  const cached = startingInventory();
  if (!refresh && cached?.project === project) return;
  const seq = ++inventorySeq;
  startingInventory.set({ project, skills: [], skillProblems: [], servers: [], loading: true });
  const skills = request<any>("GET", "/api/skill", { query: { project } }).catch((e) => ({ _error: String(e), skills: [], problems: [] }));
  const mcp = request<any>("GET", "/api/mcp").catch((e) => ({ _error: String(e), servers: [] }));
  void Promise.all([skills, mcp]).then(([skillData, mcpData]) => {
    if (seq !== inventorySeq) return;
    const errors = [skillData._error, mcpData._error].filter(Boolean);
    startingInventory.set({
      project,
      skills: skillData.skills ?? [],
      skillProblems: skillData.problems ?? [],
      servers: mcpData.servers ?? [],
      loading: false,
      error: errors.join(" · ") || undefined,
    });
  });
}

let pendingSkillInstalls = 0;
let deferredSkillsChanged = false;
const globalToastState = emptyGlobalToastState();
export function beginOwnSkillInstall() {
  pendingSkillInstalls++;
  globalToastState.skillInstallPending = true;
}
export function finishOwnSkillInstall() {
  pendingSkillInstalls = Math.max(0, pendingSkillInstalls - 1);
  globalToastState.skillInstallPending = pendingSkillInstalls > 0;
  globalToastState.muteSkillsUntil = Date.now() + 5000;
  deferredSkillsChanged = false;
}
export function failOwnSkillInstall() {
  pendingSkillInstalls = Math.max(0, pendingSkillInstalls - 1);
  globalToastState.skillInstallPending = pendingSkillInstalls > 0;
  if (!pendingSkillInstalls && deferredSkillsChanged) {
    if (globalToastState.muteSkillsUntil <= Date.now()) toast("info", "Skills changed. New sessions will use them.");
    deferredSkillsChanged = false;
  }
}
function handleGlobalEvent(e: import("./core/api").CoreEvent) {
  if (e.type === "skills.changed" || e.type === "mcp.changed") {
    const project = currentProject();
    if (project) loadStartingInventory(project, true);
  }
  if (["agents.changed", "skills.changed", "mcp.changed", "extensions.changed", "config.changed"].includes(e.type) && draftContext()) {
    const project = currentProject();
    if (project) void loadDraftContext(project, true);
  }
  if (e.type === "files.watch") {
    const d = e.data as { project_id?: string; workspace?: string; status?: string };
    if (d.project_id === currentProject() && d.workspace === model.projects.get(d.project_id!)?.path) fileWatchStatus.set(d.status ?? "");
  }
  if (e.type === "git.changed") {
    const project = (e.data as { project_id?: string }).project_id;
    if (project) {
      loadProjectWorktrees(project, true);
      const session = viewed();
      if (session?.project_id === project) loadSessionWorktrees(session.id, true);
    }
    if (leftTab() === "git") void loadGitPage();
  }
  if (e.type === "files.changed") {
    const d = e.data as { project_id?: string; workspace?: string; path?: string; paths?: string[]; revision?: string; polling?: boolean; all?: boolean; omitted?: number };
    if (d.project_id === currentProject() && (!d.workspace || d.workspace === model.projects.get(d.project_id!)?.path)
        && currentClientView().panel === "files") {
      void loadFiles();
      for (const path of filesExpanded()) void loadFiles(path);
    }
    const touches = (f: OpenFile) => {
      const root = f.session ? model.sessions.get(f.session)?.directory : model.projects.get(f.project ?? "")?.path;
      return !f.saving && d.project_id === f.project && (!d.workspace || d.workspace === root)
        && (d.path === f.path || !!d.paths?.includes(f.path) || !!d.polling || !!d.all || (d.omitted ?? 0) > 0)
        && (!d.revision || d.revision !== f.revision);
    };
    if (Object.values(fileBuffers()).some(touches)) void refreshChangedFile(touches);
  }
  if (e.type === "skills.changed" && pendingSkillInstalls) deferredSkillsChanged = true;
  const alert = globalEventToast(e.type, e.data, globalToastState);
  if (alert) toast(alert.level, alert.text);
}

export type FileEntry = { name: string; kind: string; git_status?: string | null; ignored: boolean };
/** One directory of the Files tree, read from Core; `""` is the project root. */
export type FileDir = { entries: FileEntry[]; error?: string; loading?: boolean };
export const selectedFileEntry = signal<{ path: string; kind: string } | null>(null);
export const fileOperation = signal<{ action: string; path: string } | null>(null);
export const fileTree = signal<{ project: string | null; dirs: Record<string, FileDir> }>({ project: null, dirs: {} });
/** Expanded directories of the Files tree, by project-relative path. Kept while the tab is open. */
export const filesExpanded = signal<ReadonlySet<string>>(new Set());
/** One project file's buffer. `draft` is set while editing (K10): the text in the editor, against `revision` as read. */
export type OpenFile = { path: string; content?: string; revision?: string; error?: string; unsupported?: boolean; draft?: string; saving?: boolean; stale?: boolean; project?: string; session?: string };
/** One buffer per file, shared by every tab that shows it (plan 45). Keyed by the file tab's id. */
export const fileBuffers = signal<Record<string, OpenFile>>({});
/** A file tab's id: the project and the project-relative path. */
export const fileTabId = (project: string, path: string) => `${project}:${path}`;
export const splitFileTabId = (id: string) => { const i = id.indexOf(":"); return { project: id.slice(0, i), path: id.slice(i + 1) }; };
/** The file tab the focused group shows, if it shows one: the file commands (save, find, preview) act on it. */
export const currentFileId = signal<string | null>(null);
/** The buffer of the focused group's file tab. */
export const openFile = computed<OpenFile | null>(() => { const id = currentFileId(); return id ? fileBuffers()[id] ?? null : null; });
const putBuffer = (id: string, f: OpenFile | null) => fileBuffers.update((all) => {
  if (f) return { ...all, [id]: f };
  const { [id]: _gone, ...rest } = all;
  return rest;
});
/** Forget a buffer (its last tab closed). */
export const dropBuffer = (id: string) => { putBuffer(id, null); sourceMode.update((s) => { const { [id]: _g, ...rest } = s; return rest; }); };
/** The file panel's find bar is open (cmd+f / editor.find) on the current file. */
export const fileFindOpen = signal(false);
const sourceMode = signal<Record<string, boolean>>({});
/** The source of a Markdown file is shown instead of its rendered preview (per file; the setter acts on the current one). */
export const fileSource = Object.assign(() => !!sourceMode()[currentFileId() ?? ""], {
  set: (on: boolean) => { const id = currentFileId(); if (id) sourceMode.update((s) => ({ ...s, [id]: on })); },
});
export const fileSourceOf = (id: string) => !!sourceMode()[id];
export const setFileSource = (id: string, on: boolean) => sourceMode.update((s) => ({ ...s, [id]: on }));
export const isMarkdownPath = (path?: string) => !!path && /\.(md|markdown)$/i.test(path);
/** The current file is Markdown, so it can be read as prose. */
export const markdownFile = () => isMarkdownPath(openFile()?.path);
export const bufferDirty = (id: string | null | undefined) => { const f = id ? fileBuffers()[id] : undefined; return !!f && f.draft !== undefined && f.draft !== f.content; };
export const fileDirty = () => bufferDirty(currentFileId());
export type GitChange = { path: string; status: string; old_path?: string; staged: boolean; unstaged: boolean; added?: number; removed?: number };
export type GitPageData = { worktree: string; branch: string; changes: GitChange[]; branches: { name: string; local: boolean; current: boolean; upstream?: string }[] };
export const gitPage = signal<{ project: string; worktree?: string; data?: GitPageData; error?: string } | null>(null);
export const gitOpen = signal<ReadonlySet<string>>(new Set());
export function toggleGitFolder(name: string) { const open = gitOpen(); gitOpen.set(open.has(name) ? new Set([...open].filter((n) => n !== name)) : new Set([...open, name])); }
export type GitGroupName = "Staged" | "Unstaged" | "Untracked";
export const gitGroups: readonly GitGroupName[] = ["Staged", "Unstaged", "Untracked"];
export const inGitGroup = (c: GitChange, group: GitGroupName) => group === "Staged" ? c.staged : group === "Untracked" ? c.status === "??" : c.status !== "??" && c.unstaged;
/** The Git tab's summary: files changed, lines, and the per-group counts. */
export function gitSummary(changes: GitChange[]) {
  const count = (group: GitGroupName) => changes.filter((c) => inGitGroup(c, group)).length;
  return { files: changes.length, added: changes.reduce((n, c) => n + (c.added ?? 0), 0), removed: changes.reduce((n, c) => n + (c.removed ?? 0), 0), staged: count("Staged"), unstaged: count("Unstaged"), untracked: count("Untracked") };
}
/** Changes grouped by top-level folder (`./` for files at the root), sorted by name. */
export function gitFolders(changes: GitChange[]) {
  const folders = new Map<string, GitChange[]>();
  for (const c of changes) { const i = c.path.indexOf("/"), name = i < 0 ? "./" : c.path.slice(0, i + 1); folders.set(name, [...(folders.get(name) ?? []), c]); }
  return [...folders].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)).map(([name, files]) => ({ name, files }));
}
export const selectedGitFile = signal<{ path: string; group: "Staged" | "Unstaged" | "Untracked" } | null>(null);
/** A Git change shown as a diff tab: its text, read from Core. */
export type GitDiff = { path: string; group: string; text?: string; clipped?: boolean; error?: string };
export const gitDiffs = signal<Record<string, GitDiff>>({});
/** A diff tab's id: the project, group and path. */
export const gitDiffId = (project: string, group: string, path: string) => `${project}:${group}:${path}`;
/** Read the selected change's diff into its buffer and return the diff tab's id (the caller opens the tab). */
export function openGitDiff(): string | null {
  const project = currentProject(), selected = selectedGitFile(); if (!project || !selected) return null;
  const { path, group } = selected;
  const id = gitDiffId(project, group, path);
  const put = (d: GitDiff) => gitDiffs.update((all) => ({ ...all, [id]: d }));
  put({ path, group });
  if (group === "Untracked") { put({ path, group, text: "Untracked file: Git has no diff for it yet." }); return id; }
  void request<{ staged: string; unstaged: string; staged_clipped?: boolean; unstaged_clipped?: boolean }>("GET", `/api/project/${project}/git/diff`, { query: { path, worktree: currentWorktree()?.path } })
    .then((data) => put({ path, group, text: group === "Staged" ? data.staged : data.unstaged, clipped: group === "Staged" ? data.staged_clipped : data.unstaged_clipped }))
    .catch((e) => put({ path, group, error: String(e) }));
  return id;
}
export const dropGitDiff = (id: string) => gitDiffs.update((all) => { const { [id]: _g, ...rest } = all; return rest; });
export const gitInput = signal<{ title: string; submit: (value: string) => void } | null>(null);
let gitPageRequest = 0;
export async function loadGitPage() {
  const project = currentProject(), worktree = currentWorktree()?.path as string | undefined;
  if (!project) { gitPage.set(null); return; }
  const seq = ++gitPageRequest;
  try {
    const data = await request<GitPageData>("GET", `/api/project/${project}/git`, { query: { worktree } });
    if (seq === gitPageRequest && currentProject() === project && currentWorktree()?.path === worktree) gitPage.set({ project, worktree, data });
  } catch (e) { if (seq === gitPageRequest && currentProject() === project) gitPage.set({ project, worktree, error: String(e) }); }
}
const fileRequests = new Map<string, number>();
/** Read one directory of the Files tree; expanding a folder keeps the ones already read. */
export async function loadFiles(path = "") {
  const project = currentProject(), session = undefined;
  if (!project) { fileTree.set({ project: null, dirs: {} }); filesExpanded.set(new Set()); return; }
  if (fileTree().project !== project) { selectedFileEntry.set(null); fileTree.set({ project, dirs: {} }); filesExpanded.set(new Set()); }
  const seq = (fileRequests.get(path) ?? 0) + 1;
  fileRequests.set(path, seq);
  const put = (dir: FileDir) => {
    if (currentProject() !== project || fileRequests.get(path) !== seq) return;
    fileTree.update((tree) => ({ project, dirs: { ...tree.dirs, [path]: dir } }));
  };
  try {
    const data = await request<{ path: string; entries: FileEntry[] }>("GET", `/api/project/${project}/files`, { query: { path, session } });
    put({ entries: data.entries ?? [] });
  } catch (e) { put({ entries: [], error: e instanceof Error ? e.message : String(e) }); }
}
/** Expand or collapse one Files tree folder; expanding reads it the first time. */
export function toggleFileDir(path: string) {
  const open = filesExpanded();
  if (open.has(path)) { filesExpanded.set(new Set([...open].filter((p) => p !== path))); return; }
  filesExpanded.set(new Set([...open, path]));
  if (!fileTree().dirs[path]) void loadFiles(path);
}
const fileOpenRequests = new Map<string, number>();
/**
 * Read a file into its buffer (one per file; reading it again for a second tab is a no-op). Returns the tab id.
 * The caller puts the tab in the layout; a failed read leaves the error in the buffer.
 */
export async function showFile(path: string, projectId = currentProject()): Promise<string | null> {
  const project = projectId, session = undefined;
  if (!project) return null;
  const id = fileTabId(project, path);
  if (fileBuffers()[id]) return id;
  const seq = (fileOpenRequests.get(id) ?? 0) + 1;
  fileOpenRequests.set(id, seq);
  putBuffer(id, { path, project, session }); drawer.set(null); sourceMode.update((s) => ({ ...s, [id]: true }));
  try {
    const data = await request<{ content: string; revision?: string }>("GET", `/api/project/${project}/file`, { query: { path, session } });
    if (fileOpenRequests.get(id) === seq && fileBuffers()[id]) putBuffer(id, { path, project, session, content: data.content, revision: data.revision, draft: data.content });
  } catch (e) { if (fileOpenRequests.get(id) === seq && fileBuffers()[id]) putBuffer(id, { path, project, session, error: String(e), unsupported: e instanceof ApiError && e.code === "not_text" }); }
  return id;
}
/** Hand a workspace file to the operating system's default application (on the machine Core runs on). */
export async function openFileWithSystem(path: string, projectId = currentProject()): Promise<boolean> {
  if (!projectId) return false;
  try {
    await request("POST", `/api/project/${projectId}/file/open`, { query: { path } });
    toast("info", `Opened ${path.split("/").pop() || path} with the system app`);
    return true;
  } catch (e) {
    toast("error", `Could not open with the system app: ${e instanceof ApiError ? e.message : String(e)}`);
    return false;
  }
}
/** Show a workspace file or folder (empty path: the workspace root) in the system file manager, on the machine Core runs on. */
export async function revealFileLocation(path: string, projectId = currentProject()): Promise<boolean> {
  if (!projectId) return false;
  try {
    await request("POST", `/api/project/${projectId}/file/open`, { query: { path, reveal: "1" } });
    toast("info", `Showed ${path.split("/").pop() || "the workspace"} in the file manager`);
    return true;
  } catch (e) {
    toast("error", `Could not open the file manager: ${e instanceof ApiError ? e.message : String(e)}`);
    return false;
  }
}
let fileRefreshPending = false, fileRefreshAgain = false;
/** A disk invalidation refreshes clean text; it never replaces an unsaved draft. Every open buffer is checked. */
async function refreshChangedFile(only?: (f: OpenFile) => boolean) {
  fileRefreshAgain = true;
  if (fileRefreshPending) return;
  fileRefreshPending = true;
  try {
    while (fileRefreshAgain) {
      fileRefreshAgain = false;
      for (const [id, f] of Object.entries(fileBuffers())) {
        if (!f.project || f.saving || (only && !only(f))) continue;
        try {
          const data = await request<{ content: string; revision?: string }>("GET", `/api/project/${f.project}/file`, { query: { path: f.path, session: f.session } });
          const cur = fileBuffers()[id];
          if (!cur || cur.saving || cur.revision !== f.revision) continue;
          if (data.revision === cur.revision) continue;
          if (cur.draft !== undefined && cur.draft !== cur.content) {
            if (!cur.stale) toast("warning", "The file changed on disk: reload before saving");
            putBuffer(id, { ...cur, stale: true });
          } else putBuffer(id, { ...cur, content: data.content, revision: data.revision, draft: cur.draft !== undefined ? data.content : undefined, stale: false, error: undefined });
        } catch (error) {
          const cur = fileBuffers()[id];
          if (cur) putBuffer(id, { ...cur, stale: true, error: String(error) });
        }
      }
    }
  } finally { fileRefreshPending = false; }
}

/** Read a file again; a clean editor follows the file, an edit keeps editing on the fresh text. */
export async function reloadFile(id = currentFileId()) {
  const f = id ? fileBuffers()[id] : undefined; if (!id || !f?.project) return;
  const editing = f.draft !== undefined;
  try {
    const data = await request<{ content: string; revision?: string }>("GET", `/api/project/${f.project}/file`, { query: { path: f.path, session: f.session } });
    if (fileBuffers()[id]) putBuffer(id, { ...f, content: data.content, revision: data.revision, draft: editing ? data.content : undefined, stale: false, error: undefined });
  } catch (e) { toast("error", `Reload failed: ${e instanceof Error ? e.message : String(e)}`); }
}
export function setDraft(text: string, id = currentFileId()) { const f = id ? fileBuffers()[id] : undefined; if (id && f && f.draft !== undefined) putBuffer(id, { ...f, draft: text }); }
/** `PUT …/file` with the revision the file was read at; a stale write keeps the text and says so. Resolves true once saved. */
export async function saveFile(id = currentFileId()): Promise<boolean> {
  const f = id ? fileBuffers()[id] : undefined; if (!id || !f || f.draft === undefined || f.saving || !f.project || !bufferDirty(id)) return false;
  putBuffer(id, { ...f, saving: true });
  try {
    const done = await request<{ revision: string }>("PUT", `/api/project/${f.project}/file`, { query: { path: f.path, session: f.session }, body: { content: f.draft, expected_revision: f.revision } });
    const cur = fileBuffers()[id];
    if (cur) putBuffer(id, { ...cur, content: f.draft, revision: done.revision, saving: false, stale: false });
    toast("success", "Saved");
    return true;
  } catch (e) {
    const cur = fileBuffers()[id];
    const stale = e instanceof ApiError && e.code === "stale_file";
    if (cur) putBuffer(id, { ...cur, saving: false, stale: stale || cur.stale });
    toast(stale ? "warning" : "error", stale ? "The file changed on disk. Reload it; your text stays." : `Save failed: ${e instanceof Error ? e.message : String(e)}`);
    return false;
  }
}

// --- derived ------------------------------------------------------------------------------
export const viewed = (): Session | null => {
  m();
  const id = model.selected?.sessionId;
  return id ? model.sessions.get(id) ?? null : null;
};
export const live = () => connection().kind === "live";

/**
 * A session and its parents, root last. A missing parent or a cycle stops the walk and
 * treats the viewed session as its own root, so malformed data cannot hide its tab.
 */
function lineage(id: string | null | undefined): Session[] {
  const start = id ? model.sessions.get(id) : undefined;
  if (!start) return [];
  const chain: Session[] = [];
  const seen = new Set<string>();
  let current = start;
  while (true) {
    seen.add(current.id);
    chain.push(current);
    if (!current.parent_id) break;
    const parent = model.sessions.get(current.parent_id);
    if (!parent || seen.has(parent.id)) return [start];
    current = parent;
  }
  return chain;
}

/** The root of a session's tree (itself when it has no parent or its chain is malformed). */
export function rootOf(id: string | null | undefined): string | null {
  return lineage(id).at(-1)?.id ?? null;
}

/** A session's ancestors and itself, root first. */
export function ancestorsOf(id: string | null | undefined): Session[] {
  return lineage(id).reverse();
}

/** Every session below `root`, oldest first: the subagent strip's entries. */
export function subagentsOf(root: string): Session[] {
  const tree = model.tree(root);
  return [...model.sessions.values()]
    .filter((s) => s.id !== root && tree.includes(s.id))
    .sort((a, b) => a.created - b.created || (a.id < b.id ? -1 : 1));
}

const lastProjectSession = new Map<string, string>();

/** Archived sessions the user explicitly reopened after a snapshot; a reconnect must not close them again. */
const reopenedArchived = new Set<string>();

/** The header's tab ids: root sessions of the current project, plus the viewed root. */
export function visibleTabIds(): string[] {
  m();
  const ids = openedTabs().filter((id) => {
    const s = model.sessions.get(id);
    return s && !s.parent_id && s.project_id === currentProject();
  });
  const root = rootOf(model.selected?.sessionId);
  return root && model.sessions.get(root)?.project_id === currentProject() && !ids.includes(root) ? [...ids, root] : ids;
}

/**
 * An archive event closes its sessions' tabs, from every source. Desktop focus moves to the
 * neighbour as `session.tab_close` does; a phone goes back to its Sessions tab.
 */
function closeArchivedTabs() {
  const event = model.archivedTabs;
  const snapshot = model.archivedTabsSnapshot;
  if (!event.size && !snapshot.size) return;
  const archived = new Set(event);
  for (const id of snapshot) {
    if (reopenedArchived.has(id)) continue;
    archived.add(id);
  }
  for (const id of event) reopenedArchived.delete(id);
  for (const id of [...reopenedArchived]) {
    const s = model.sessions.get(id);
    if (!s || !s.archived) reopenedArchived.delete(id);
  }
  model.archivedTabs = new Set();
  model.archivedTabsSnapshot = new Set();
  if (!archived.size) return;
  const before = visibleTabIds();
  // Remove every archived stored tab, including background projects; focus only
  // moves when the viewed tab was one of them.
  openedTabs.update((tabs) => tabs.filter((tab) => !archived.has(tab)));
  const selected = rootOf(model.selected?.sessionId);
  if (!selected || !archived.has(selected)) return;
  const at = before.indexOf(selected);
  const next = before.slice(at + 1).find((id) => !archived.has(id)) ?? before.slice(0, Math.max(0, at)).reverse().find((id) => !archived.has(id));
  if (phone) {
    phonePage.set("sessions");
    if (next) { model.select(next); centre.set("session"); }
    else { rememberNewSession(currentProject()); model.select(null); centre.set("new_session"); }
    return;
  }
  if (next) void selectSession(next);
  else {
    rememberNewSession(currentProject());
    model.select(null);
    centre.set("new_session");
    bump();
  }
}

export function rememberNewSession(project: string | null | undefined) {
  if (project) lastProjectSession.set(project, "");
}

/** Counts session opens (plan 45): the layout focuses the opened session's tab even when it was already the viewed one. */
export const sessionOpened = signal(0);
export async function selectSession(id: string) {
  if (phone) phonePage.set("conversation");
  const ses = model.sessions.get(id);
  // Subagents have no tab: opening one keeps its root's tab (TUI parity).
  const tab = rootOf(id) ?? id;
  openedTabs.update((tabs) => tabs.includes(tab) ? tabs : [...tabs, tab]);
  if (ses?.archived) reopenedArchived.add(tab);
  if (id !== tab && model.sessions.get(id)?.archived) reopenedArchived.add(id);
  const wasUnread = model.unreadSessions.delete(id);
  if (model.unreadSessions.delete(tab) || wasUnread) { model.markChanged(); void request("POST", `/api/session/${id}/seen`).catch(() => {}); }
  if (ses) {
    lastProjectSession.set(ses.project_id, id);
    currentProject.set(ses.project_id);
    loadComposerData(ses.project_id);
  }
  model.select(id);
  centre.set("session");
  scrolledUp.set(false);
  bump();
  sessionOpened.update((n) => n + 1);
  loadSessionWorktrees(id);
  void loadBrowserSession(id);
  if (isNarrow()) drawer.set(null);
  // The history in one request (session row, starting context, newest messages and their turns); no global snapshot needed.
  try {
    await sync.loadSelected();
  } catch (e) {
    if (e instanceof ApiError && e.status === 404 && model.selected?.sessionId === id) { toast("warning", "That session no longer exists."); model.select(null); centre.set("new_session"); bump(); }
  }
}
export function selectProject(id: string) {
  currentProject.set(id);
  loadComposerData(id);
  loadProjectWorktrees(id);
  const remembered = model.sessions.get(lastProjectSession.get(id) ?? "");
  const first = remembered && remembered.project_id === id && !remembered.archived
    ? remembered : lastProjectSession.has(id) ? undefined : model.sessionsRecent().find((s) => s.project_id === id && !s.parent_id && !s.archived);
  if (first) void selectSession(first.id);
  else { model.select(null); centre.set("new_session"); bump(); }
}

/** Modules that cache Core data register a reset here (importing them from the store would be circular). */
export const reloadHooks: (() => void)[] = [];

/** True while "Reload window" has the root unmounted; App renders the tree again when it clears. */
export const reloading = signal(false);

/**
 * Reload window: throw away client-side state, rebuild it from Core (fresh /api/info, snapshot, selected history,
 * a new event stream) and re-render the whole tree. Preferences, layout, the selection, open tabs, open files
 * and composer drafts survive; caches, timelines and pending UI state do not.
 */
export async function reloadWindow() {
  if (reloading()) return;
  reloading.set(true);
  sync.stop();
  const selected = model.selected?.sessionId ?? null;
  model.reset(selected);
  if (changedTimer !== null) { clearTimeout(changedTimer); changedTimer = null; }
  changedSelected = changedLists = false;
  viewSent = null;
  modelsAsked = false;
  agentCache.clear();
  agentRequests.clear();
  worktreeDirectories.clear();
  inputSeq.clear();
  inventorySeq++;
  resetArtifacts();
  for (const hook of reloadHooks) hook();
  for (const [s, v] of [
    [connection, { kind: "connecting" }], [pendingTurns, {}], [pendingFailed, {}], [timingLog, []], [info, null], [coreStale, false],
    [modelCatalog, []], [catalogSource, ""], [config, null], [learnChecklist, null], [startingInventory, null], [pendingInputs, {}],
    [promptHistory, { project: "", entries: [] }], [contextBudget, {}], [agentCatalog, { project: null, agents: [] }],
    [sessionWorktrees, {}], [projectWorktrees, {}], [kernels, []], [bashJobs, []], [browserTabs, []], [resourcesError, null],
    [compat, { kind: "unreported" }], [banners, []], [dismissedBanners, []], [toasts, []], [notifications, []], [unread, 0],
    [contextDetail, null], [subagentDone, null], [imagePreview, null], [annotating, null], [alertDetail, null],
    [usageSnapshot, null], [usageDialog, null], [fileTree, { project: null, dirs: {} }], [gitPage, null], [gitDiffs, {}],
    [timelineOpen, {}], [toolOutputAll, {}], [scrolledUp, false], [picker, null], [inlinePicker, null], [confirmDialog, null],
    [paletteOpen, false], [switcherOpen, false], [projectsOverview, null], [firstPrompts, {}], [draftContext, null],
  ] as [{ set(v: any): void }, unknown][]) s.set(v);
  rev.update((n) => n + 1);
  listRev.update((n) => n + 1);
  streamRev.update((n) => n + 1);
  // Let the emptied tree render, then mount it fresh so component-local state resets too.
  await new Promise<void>((r) => setTimeout(r, 0));
  reloading.set(false);
  sync.restart();
  loadComposerData();
}
