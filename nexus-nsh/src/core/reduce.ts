// Pure client model: a cache of what Core says (port of nexus-tui/src/reduce.rs).
//  * A snapshot replaces everything and sets the watermark; events at or below `lastId` are duplicates.
//  * Id gaps are never loss. Events from another generation, or before the first snapshot, need a resync.
//  * History is messages plus turn summaries (`GET …/turn`); the event log is never loaded. The
//    selected view keeps the live events since the last `turn.summary` as scratch (deltas are
//    folded into `streaming`, never kept), and a `turn.summary` replaces that turn's scratch.
//  * Views of recently viewed sessions stay in `cached` and keep taking their sessions' events,
//    so switching back shows them at once; selecting one still reloads its history, which
//    merges into what is held.
import { Approval, CoreEvent, Message, Project, Question, Session, Snapshot, TurnSummary, UsageLedger, formatCursor, parseCursor } from "./api";
import { LivePartial } from "./livepartial";

export type Applied = "applied" | "duplicate" | { resync: string };

export interface Streaming { text: string; reasoning: string }
export interface SelectedView {
  sessionId: string;
  messages: Message[];
  messagesMore: boolean;
  /** Turn summaries, oldest first (by `started`). */
  turns: TurnSummary[];
  /** Messages below this seq have no summary (pruned turns, or older than turn records). */
  floor: { seq: number } | null;
  /** The session's spend ledger as of the last `/turn` read; `null` until loaded. */
  usage: UsageLedger | null;
  /** The newest event id applied when `usage` was read: later live `usage` events add to it. */
  usageMark: number;
  /** Live events of this session since the last `turn.summary`, without deltas or wire bodies. */
  scratch: CoreEvent[];
  /** A retry is pending until the provider produces a response or the turn closes. */
  retryPending?: boolean;
  loaded: boolean;
  /** The frozen starting context (`GET …/snapshot`), shown above the first turn. */
  starting: any | null;
  /** Why the turn details are incomplete (announced in the timeline); messages are complete. */
  turnsGap: string | null;
  /** Older turn summaries exist than the ones held (`turns_more_before` of the last open or older page). */
  turnsMore?: boolean;
}

/** Live events never kept as scratch: deltas fold into `streaming`; raw wire traffic is the inspector's. */
const UNKEPT = new Set(["text_delta", "reasoning_delta", "tool_args_delta", "tool_call_started", "wire_event", "wire_response", "part_done"]);

/** The scratch copy of a live event: a `wire_request` keeps only its model, never the request body. */
export function scratchOf(e: CoreEvent): CoreEvent | null {
  if (UNKEPT.has(e.type)) return null;
  if (e.type === "wire_request") return { ...e, data: { body: { model: e.data?.body?.model } } };
  return e;
}

/** Insert or replace a summary by id, keeping the list ordered by start time. */
export function upsertTurn(turns: TurnSummary[], t: TurnSummary): TurnSummary[] {
  const rest = turns.filter((x) => x.id !== t.id);
  let i = rest.length;
  while (i > 0 && (rest[i - 1].started > t.started || (rest[i - 1].started === t.started && rest[i - 1].id > t.id))) i--;
  rest.splice(i, 0, t);
  return rest;
}

/** Snapshot rows are raw DB rows (archived 0/1, disabled_tools as JSON text); events carry API objects. */
export function normalizeSession(raw: any): Session {
  const s = { ...raw } as any;
  s.archived = !!raw.archived;
  if (typeof s.disabled_tools === "string") { try { s.disabled_tools = JSON.parse(s.disabled_tools); } catch { s.disabled_tools = []; } }
  return s as Session;
}

/** Messages older than the oldest held summary, with more turns on Core: the timeline says their details are not loaded. */
export function capGap(v: SelectedView): string | null {
  if (!v.turnsMore || !v.turns.length || !v.messages.length) return null;
  return v.messages[0].seq <= v.turns[0].start_seq ? `only the newest ${v.turns.length} turns have details loaded` : null;
}

/** Events that can change sessions, projects, approvals or questions, so the derived indexes must be rebuilt. */
function indexedEvent(type: string): boolean {
  return type.startsWith("session.") || type.startsWith("project.") || type.startsWith("permission.")
    || type.startsWith("question.") || type === "turn.recovered" || type === "message.added";
}

function emptyView(sessionId: string, messages: Message[] = [], messagesMore = false, loaded = false): SelectedView {
  return { sessionId, messages, messagesMore, turns: [], floor: null, usage: null, usageMark: 0, scratch: [], loaded, starting: null, turnsGap: null };
}

/** Views kept besides the selected one. */
export const VIEW_CACHE = 8;

/** Per-project rail counters: attention, unread, running, idle. */
export type ProjectCounts = [attention: number, unread: number, running: number, idle: number];

/** The derived indexes the session list and rail read, rebuilt at most once per model version. */
interface Derived {
  version: number;
  sessions: Session[];
  children: Map<string, Session[]>;
  childCalls: Map<string, Session>;
  roots: Map<string, string>;
  busy: Map<string, boolean>;
  attention: Map<string, boolean>;
  counts: Map<string, ProjectCounts>;
  activity: Map<string, { running: number; latest: number }>;
  recent: Session[];
  byUser: Session[];
  projects: Project[];
}

export class Model {
  generation: string | null = null;
  lastId = 0;
  projects = new Map<string, Project>();
  sessions = new Map<string, Session>();
  running = new Map<string, string>();
  failedSessions = new Set<string>();
  unreadSessions = new Set<string>();
  approvals = new Map<string, Approval>();
  questions = new Map<string, Question>();
  /** Which browsers each session has used and whether it holds the Chrome grant (`GET …/browser`, `browser.session`). */
  browserSessions = new Map<string, { browsers: string[]; chrome_granted: boolean }>();
  streaming = new Map<string, Streaming>();
  partials = new Map<string, LivePartial>();
  selected: SelectedView | null = null;
  /** Views of recently viewed sessions, most recent first, at most `VIEW_CACHE`. */
  cached: SelectedView[] = [];
  /** Sessions shown by drawn, unfocused groups (plan 45): their cached views are kept past `VIEW_CACHE`. */
  pinned: string[] = [];
  /** Set when the selected session was deleted by an event. */
  selectedDeleted: string | null = null;
  /** Sessions a `session.archived` event archived: the view closes their tabs (every source). */
  archivedTabs = new Set<string>();
  /** Archived sessions in the last snapshot: a reconnect closes tabs whose archive event was missed. */
  archivedTabsSnapshot = new Set<string>();

  /**
   * Bumped by every change the reducer makes to the session/project/approval sets, and by `bump()` for direct
   * edits (fixtures, previews). Derived indexes are valid only for the version that built them.
   */
  version = 0;
  private derived: Derived | null = null;
  /** Invalidate the derived indexes after a change the reducer did not see. */
  markChanged() { this.version++; }

  /** Forget everything Core told us (a client reload). `keepSelected` stays selected as an empty view until the snapshot fills it. */
  reset(keepSelected: string | null = null) {
    const fresh = new Model();
    Object.assign(this, fresh);
    if (keepSelected) this.select(keepSelected);
  }

  cursor(): string | null { return this.generation ? formatCursor(this.generation, this.lastId) : null; }

  /** Show `id`: its cached view if one is held, else an empty one. The view left behind is cached. */
  select(id: string | null) {
    this.selectedDeleted = null;
    if ((this.selected?.sessionId ?? null) === id) return;
    const old = this.selected;
    if (old) this.cached = [old, ...this.cached.filter((v) => v.sessionId !== old.sessionId)];
    const at = id ? this.cached.findIndex((v) => v.sessionId === id) : -1;
    this.selected = !id ? null : at >= 0 ? this.cached.splice(at, 1)[0] : emptyView(id);
    this.trimCache();
  }

  /** Keep at most `VIEW_CACHE` unpinned cached views (oldest go first). */
  private trimCache() {
    let kept = 0;
    this.cached = this.cached.filter((v) => this.pinned.includes(v.sessionId) || ++kept <= VIEW_CACHE);
  }

  /** Hold views for these sessions (besides the selected one) so their timelines can show live. Returns the ids newly pinned. */
  pin(ids: string[]): string[] {
    const fresh: string[] = [];
    for (const id of ids) {
      if (!this.sessions.has(id) || this.selected?.sessionId === id) continue;
      if (!this.cached.some((v) => v.sessionId === id)) this.cached.push(emptyView(id));
      if (!this.pinned.includes(id)) fresh.push(id);
    }
    this.pinned = [...ids];
    this.trimCache();
    return fresh;
  }

  /**
   * Run `fn` with `id`'s view as the selected one, so code that reads "the viewed session" reads another (the
   * timeline of an unfocused group). Synchronous only; the selected view is put back before it returns.
   */
  withView<T>(id: string, fn: () => T): T | null {
    if (this.selected?.sessionId === id) return fn();
    const at = this.cached.findIndex((v) => v.sessionId === id);
    if (at < 0) return null;
    const view = this.cached[at];
    const old = this.selected, oldDeleted = this.selectedDeleted;
    this.selected = view;
    try { return fn(); } finally { this.selected = old; this.selectedDeleted = oldDeleted; }
  }

  /** The selected or a cached view of `id`. */
  viewOf(id: string | null | undefined): SelectedView | null {
    if (!id) return null;
    if (this.selected?.sessionId === id) return this.selected;
    return this.cached.find((v) => v.sessionId === id) ?? null;
  }

  applySnapshot(s: Snapshot) {
    this.version++;
    const wanted = this.selected?.sessionId ?? null;
    const prev = this.selected;
    this.generation = s.watermark.generation;
    this.lastId = s.watermark.head;
    this.projects = new Map(s.projects.map((p) => [p.id, p]));
    this.running = new Map(s.running.map((t) => [t.session_id, t.id]));
    this.failedSessions = new Set(s.sessions.filter((session) => session.status === "failed").map((session) => session.id));
    this.sessions = new Map();
    for (const raw of s.sessions) {
      const ses = normalizeSession(raw);
      if (!ses.status) ses.status = this.running.has(ses.id) ? "busy" : "idle";
      this.sessions.set(ses.id, ses);
    }
    this.approvals = new Map(s.approvals.map((a) => [a.id, a]));
    this.questions = new Map(s.questions.map((q) => [q.id, q]));
    this.streaming = new Map();
    this.partials.clear();
    // The snapshot is authoritative: replace stale pending closures with the archived rows it carries.
    this.archivedTabs = new Set();
    this.archivedTabsSnapshot = new Set([...this.sessions.values()].filter((ses) => ses.archived).map((ses) => ses.id));
    // Cached views may have missed events; selecting one reloads its history. Their live
    // scratch has gaps, so it goes, as the selected view's does.
    this.cached = this.cached.filter((v) => this.sessions.has(v.sessionId));
    for (const v of this.cached) v.scratch = [];
    if (s.selected) {
      this.selected = emptyView(s.selected.session_id, s.selected.messages, s.selected.messages_more, true);
      // Older pages already read stay cached: the snapshot only carries the newest messages.
      const floor = this.selected.messages[0]?.seq;
      const old = prev?.sessionId === s.selected.session_id ? prev : null;
      const older = old && floor !== undefined ? old.messages.filter((x) => x.seq < floor) : [];
      if (old && older.length) { this.selected.messages = [...older, ...this.selected.messages]; this.selected.messagesMore = old.messagesMore; }
    } else if (wanted && this.sessions.has(wanted)) {
      this.selected = emptyView(wanted);
    } else {
      this.selected = null;
    }
  }

  /** Older messages (`turn.load_older`) go before the loaded ones; duplicates are dropped by id. */
  prependMessages(sessionId: string, older: Message[], more: boolean) {
    const v = this.viewOf(sessionId);
    if (!v) return;
    const have = new Set(v.messages.map((x) => x.id));
    v.messages = [...older.filter((x) => !have.has(x.id)), ...v.messages].sort((a, b) => a.seq - b.seq);
    v.messagesMore = more;
  }

  /**
   * An older page (`turn.load_older`): its messages go before the loaded ones and the turn summaries
   * covering them join the held ones in the same step, so the timeline never shows older messages
   * without their details. A turn already held is kept as it is; Core's ledger counts every turn.
   */
  prependHistory(sessionId: string, page: { messages: Message[]; more: boolean; turns: TurnSummary[]; turnsMoreBefore: boolean; floor: { seq: number } | null }) {
    const v = this.viewOf(sessionId);
    if (!v) return;
    this.seedPartials(sessionId, page.turns, page.messages);
    this.prependMessages(sessionId, page.messages, page.more);
    const have = new Set(v.turns.map((t) => t.id));
    let turns = v.turns;
    for (const t of page.turns) if (!have.has(t.id)) turns = upsertTurn(turns, t);
    v.turns = turns;
    v.turnsMore = page.turnsMoreBefore;
    if (page.floor) v.floor = page.floor;
    if (v.turnsGap === null || v.turnsGap.startsWith("only the newest")) v.turnsGap = capGap(v);
  }

  /**
   * Fold a fully loaded history into the selected or a cached view (never mixes sessions).
   * Messages and summaries applied live after the fetch are kept, and so is the scratch (a live
   * `turn.summary` already cleared it for its turn).
   */
  applyHistory(h: { sessionId: string; messages: Message[]; messagesMore?: boolean; turns: TurnSummary[]; floor: { seq: number } | null; usage: UsageLedger | null; starting: any | null; turnsGap: string | null; turnsMore?: boolean; usageMark?: number }) {
    const v = this.viewOf(h.sessionId);
    if (!v) return;
    // Messages held but not fetched are kept, ordered by seq: ones applied live after the
    // fetch, and older pages a cached view already read.
    const msgs = [...h.messages];
    for (const m of v.messages) {
      if (msgs.some((x) => x.id === m.id)) continue;
      let i = msgs.length;
      while (i > 0 && msgs[i - 1].seq > m.seq) i--;
      msgs.splice(i, 0, m);
    }
    v.messages = msgs;
    // Older pages cached before this fetch keep their own "more".
    const cachedOlder = h.messages.length > 0 && msgs[0].seq < h.messages[0].seq;
    v.messagesMore = cachedOlder ? v.messagesMore : h.messagesMore ?? false;
    // A summary that arrived live is at least as new as the fetched copy, unless the held one
    // is still running and the fetch read it closed (a cached view missed the summary).
    let turns = [...h.turns];
    for (const t of v.turns) {
      const fetched = turns.find((x) => x.id === t.id);
      if (fetched && t.status === "running") continue;
      turns = upsertTurn(turns, t);
    }
    v.turns = turns;
    this.seedPartials(h.sessionId, turns, msgs);
    v.floor = h.floor;
    v.usage = h.usage;
    v.usageMark = h.usageMark ?? this.lastId;
    const newest = turns.at(-1);
    // A stop the user asked for is not a failure.
    if (newest?.error && newest.error.kind !== "interrupted") this.failedSessions.add(h.sessionId);
    else if (newest) this.failedSessions.delete(h.sessionId);
    v.starting = h.starting;
    v.turnsMore = h.turnsMore ?? false;
    v.turnsGap = h.turnsGap ?? capGap(v);
    v.loaded = true;
    // A history page can settle or clear a failure, which the rail and rows count.
    this.version++;
  }

  /** A newer ledger (re-read after a turn closed); live usage after `mark` adds to it. */
  applyLedger(sessionId: string, usage: UsageLedger, floor: { seq: number } | null, mark: number) {
    const v = this.viewOf(sessionId);
    if (!v) return;
    v.usage = usage;
    v.floor = floor;
    v.usageMark = mark;
  }

  seedPartials(sid: string, turns: TurnSummary[], messages: Message[] = []) {
    for (const t of [...turns].reverse().filter((t) => t.status === "running")) {
      for (const r of [...t.requests].reverse()) {
        if (r.message_id || !r.partial) continue;
        if ([...messages, ...(this.viewOf(sid)?.messages ?? [])].some((m) => m.role === "assistant" && r.started != null && m.created >= r.started)) continue;
        const p = this.partials.get(sid) ?? new LivePartial();
        p.seed(r.partial); this.partials.set(sid, p); this.streaming.set(sid, p.text()); return;
      }
    }
  }

  applyEvent(e: CoreEvent): Applied {
    if (!this.generation) return { resync: "no snapshot yet" };
    const c = parseCursor(e.cursor);
    if (c && c.generation !== this.generation) return { resync: `event log changed (${this.generation} -> ${c.generation})` };
    if (e.id != null && e.id <= this.lastId) return "duplicate";
    if (e.id != null) this.lastId = e.id;
    if (indexedEvent(e.type)) this.version++;
    const retryView = this.viewOf(e.session_id);
    if (retryView) {
      if (e.type === "retry_scheduled" || e.type === "retry_started" || e.type === "retry_exhausted") retryView.retryPending = true;
      else if (["text_delta", "reasoning_delta", "tool_call_started", "tool_args_delta", "part_done", "usage", "done", "step_start", "message.added", "turn.summary"].includes(e.type)) retryView.retryPending = false;
    }
    if (e.session_id && e.data?.request_id && ["text_delta", "reasoning_delta", "tool_call_started", "tool_args_delta", "part_done"].includes(e.type)) {
      const p = this.partials.get(e.session_id) ?? new LivePartial();
      p.event(e.data); this.partials.set(e.session_id, p); this.streaming.set(e.session_id, p.text());
      return "applied";
    }
    this.reduce(e);
    const v = this.viewOf(e.session_id);
    if (v) {
      if (e.type === "turn.summary" && e.data?.id) {
        v.turns = upsertTurn(v.turns, e.data as TurnSummary);
        v.scratch = [];
      } else {
        // A live provider error goes once the turn continues or another message arrives.
        if (e.type === "step_start" || e.type === "message.added") v.scratch = v.scratch.filter((x) => !["session.error", "retry_scheduled", "retry_started", "retry_exhausted"].includes(x.type));
        const kept = scratchOf(e);
        if (kept) v.scratch.push(kept);
      }
    }
    return "applied";
  }

  private reduce(e: CoreEvent) {
    const sid = e.session_id;
    const d = e.data ?? {};
    switch (e.type) {
      case "project.created":
      case "project.updated": {
        const old = this.projects.get(d.id);
        if (!old || (d.revision ?? 0) >= old.revision) this.projects.set(d.id, d as Project);
        break;
      }
      case "project.reordered":
        // Renumber in place; a project this client has not seen yet keeps its own position.
        (d.order as string[] | undefined)?.forEach((id, position) => {
          const p = this.projects.get(id);
          if (p) this.projects.set(id, { ...p, position });
        });
        break;
      case "project.deleted":
        this.projects.delete(d.id);
        for (const s of [...this.sessions.values()]) if (s.project_id === d.id) this.dropSession(s.id);
        break;
      case "session.created":
      case "session.updated": {
        if (d.kind === "btw") break;
        const old = this.sessions.get(d.id);
        if (old && (d.revision ?? 0) < old.revision) break;
        const ses = normalizeSession(d);
        if (!ses.status) ses.status = old?.status ?? "idle";
        // A metadata update may have been serialized before the latest message: never lose its timestamp.
        const at = old?.last_user_message_at;
        if (at != null) ses.last_user_message_at = Math.max(at, ses.last_user_message_at ?? at);
        this.sessions.set(ses.id, ses);
        break;
      }
      case "session.seen": // another client (or this one) showed the session: unread is cleared everywhere
        for (const id of [d.session, d.root, sid]) if (typeof id === "string") this.unreadSessions.delete(id);
        break;
      case "session.deleted": this.dropSession(d.id ?? sid); break;
      case "session.archived":
      case "session.unarchived":
        for (const id of d.sessions ?? []) {
          const s = this.sessions.get(id);
          if (!s) continue;
          s.archived = e.type === "session.archived";
          // The transition bumps revisions; keep them current so the next If-Match write is not stale.
          const rev = d.revisions?.[id];
          if (typeof rev === "number" && rev > s.revision) s.revision = rev;
        }
        if (e.type === "session.archived") {
          // One archive event names the whole tree. Descendants are added defensively so every
          // source (this client, another client, the Manager, auto-archive) closes the same tabs.
          for (const id of d.sessions ?? []) {
            this.archivedTabs.add(id);
            for (const child of this.tree(id)) this.archivedTabs.add(child);
          }
        } else {
          for (const id of d.sessions ?? []) {
            this.archivedTabs.delete(id);
            this.archivedTabsSnapshot.delete(id);
          }
        }
        break;
      case "session.status": {
        if (!sid) break;
        const s = this.sessions.get(sid);
        if (s) s.status = d.status;
        if (d.status === "busy") this.failedSessions.delete(sid);
        if (d.turn_finished) { this.running.delete(sid); this.streaming.delete(sid); this.partials.delete(sid); }
        else if (d.status === "busy") { if (d.turn_id) this.running.set(sid, d.turn_id); }
        else { this.running.delete(sid); this.streaming.delete(sid); this.partials.delete(sid); }
        break;
      }
      case "session.handoff_started": case "session.handoff": case "session.handoff_failed": {
        const s = sid ? this.sessions.get(sid) : undefined;
        if (s) s.handing_off = e.type === "session.handoff_started";
        break;
      }
      case "session.error": if (sid && d.kind !== "interrupted") this.failedSessions.add(sid); break;
      case "turn.recovered":
        if (sid) { this.running.delete(sid); this.streaming.delete(sid); this.partials.delete(sid); }
        break;
      case "message.added": {
        const m = d as Message;
        const id = m.session_id || sid || "";
        if (id && this.selected?.sessionId !== id) this.unreadSessions.add(id);
        if (m.role === "assistant") { this.streaming.delete(id); this.partials.delete(id); }
        if (m.role === "user" && !m.notices?.length) {
          const s = this.sessions.get(id);
          if (s && typeof m.created === "number") s.last_user_message_at = Math.max(m.created, s.last_user_message_at ?? m.created);
        }
        const v = this.viewOf(id);
        if (v && !v.messages.some((x) => x.id === m.id)) {
          const msgs = v.messages;
          let i = msgs.length;
          while (i > 0 && msgs[i - 1].seq > m.seq) i--;
          msgs.splice(i, 0, m);
        }
        break;
      }
      case "step_start": if (sid) { this.streaming.delete(sid); this.partials.delete(sid); } break;
      case "text_delta":
      case "reasoning_delta":
        if (sid && typeof d.text === "string") {
          const s = this.streaming.get(sid) ?? { text: "", reasoning: "" };
          if (e.type === "text_delta") s.text += d.text; else s.reasoning += d.text;
          this.streaming.set(sid, s);
        }
        break;
      case "permission.asked": this.approvals.set(d.id, d as Approval); break;
      case "permission.replied": this.approvals.delete(d.id); break;
      case "question.asked": this.questions.set(d.id, d as Question); break;
      case "question.replied": this.questions.delete(d.id); break;
      case "browser.session": {
        const id = d.session_id || sid;
        if (id) this.browserSessions.set(id, { browsers: Array.isArray(d.browsers) ? d.browsers : [], chrome_granted: !!d.chrome_granted });
        break;
      }
      default: break; // wire/tool/diagnostic events only land in the session's views
    }
  }

  private dropSession(id: string) {
    this.version++;
    this.sessions.delete(id); this.running.delete(id); this.streaming.delete(id); this.partials.delete(id);
    this.failedSessions.delete(id);
    this.unreadSessions.delete(id);
    for (const [k, a] of this.approvals) if (a.session_id === id) this.approvals.delete(k);
    for (const [k, q] of this.questions) if (q.session_id === id) this.questions.delete(k);
    this.browserSessions.delete(id);
    this.cached = this.cached.filter((v) => v.sessionId !== id);
    if (this.selected?.sessionId === id) { this.selected = null; this.selectedDeleted = id; }
  }

  /**
   * The derived indexes for the current version: children per parent, descendant-busy/attention flags,
   * one root-of map, per-project counts and activity, and the sorted session/project lists. Building them
   * is one pass over the sessions; every row and rail read afterwards is a map lookup. Rebuilt only when
   * `version` changes, never per text node or per row.
   */
  private ensureDerived(): Derived {
    const cached = this.derived;
    if (cached && cached.version === this.version) return cached;
    const sessions = [...this.sessions.values()];
    const children = new Map<string, Session[]>();
    const childCalls = new Map<string, Session>();
    for (const s of sessions) {
      if (!s.parent_id) continue;
      const list = children.get(s.parent_id);
      if (list) list.push(s); else children.set(s.parent_id, [s]);
      if (s.parent_call_id) childCalls.set(`${s.parent_id}\u0000${s.parent_call_id}`, s);
    }
    const roots = new Map<string, string>();
    for (const s of sessions) {
      const seen = new Set<string>();
      let current: Session | undefined = s;
      while (current?.parent_id && !seen.has(current.id)) {
        seen.add(current.id);
        current = this.sessions.get(current.parent_id);
      }
      if (current) roots.set(s.id, current.id);
    }
    const busy = new Map<string, boolean>();
    const attention = new Map<string, boolean>();
    const visiting = new Set<string>();
    const busyOf = (id: string): boolean => {
      const hit = busy.get(id);
      if (hit !== undefined) return hit;
      if (visiting.has(id)) return !!(this.running.has(id) || this.sessions.get(id)?.status === "busy");
      visiting.add(id);
      const s = this.sessions.get(id);
      let found = !!s && (this.running.has(id) || s.status === "busy");
      if (!found) for (const child of children.get(id) ?? []) if (busyOf(child.id)) { found = true; break; }
      visiting.delete(id);
      busy.set(id, found);
      return found;
    };
    for (const s of sessions) busyOf(s.id);
    const waitingSessions = new Set<string>();
    for (const a of this.approvals.values()) if (a.session_id) waitingSessions.add(a.session_id);
    for (const q of this.questions.values()) if (q.session_id) waitingSessions.add(q.session_id);
    const attentionOf = (id: string): boolean => {
      const hit = attention.get(id);
      if (hit !== undefined) return hit;
      if (visiting.has(id)) return waitingSessions.has(id);
      visiting.add(id);
      let found = waitingSessions.has(id);
      if (!found) for (const child of children.get(id) ?? []) if (attentionOf(child.id)) { found = true; break; }
      visiting.delete(id);
      attention.set(id, found);
      return found;
    };
    for (const s of sessions) attentionOf(s.id);
    const waitingRoots = new Set<string>();
    for (const id of waitingSessions) {
      const root = roots.get(id);
      if (root) waitingRoots.add(root);
    }
    const counts = new Map<string, ProjectCounts>();
    const activity = new Map<string, { running: number; latest: number }>();
    for (const s of sessions) {
      const a = activity.get(s.project_id) ?? { running: 0, latest: 0 };
      if (this.running.has(s.id) || s.status === "busy") a.running++;
      a.latest = Math.max(a.latest, s.updated);
      activity.set(s.project_id, a);
      if (s.parent_id || s.archived) continue;
      const c = counts.get(s.project_id) ?? [0, 0, 0, 0];
      if (waitingRoots.has(s.id)) c[0]++;
      else if (this.failedSessions.has(s.id)) c[3]++;
      else if (this.running.has(s.id) || s.status === "busy") c[2]++;
      else if (this.unreadSessions.has(s.id)) c[1]++;
      else c[3]++;
      counts.set(s.project_id, c);
    }
    const derived: Derived = {
      version: this.version,
      sessions,
      children,
      childCalls,
      roots,
      busy,
      attention,
      counts,
      activity,
      recent: [...sessions].sort((a, b) => b.updated - a.updated || (a.id < b.id ? -1 : 1)),
      byUser: [...sessions].sort((a, b) => {
        const ar = a.last_user_message_at ?? a.created;
        const br = b.last_user_message_at ?? b.created;
        return br - ar || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
      }),
      projects: [...this.projects.values()].sort((a, b) => b.updated - a.updated || (a.id < b.id ? -1 : 1)),
    };
    this.derived = derived;
    return derived;
  }

  /** Sessions newest-updated first; the list is shared until the model changes (callers must not sort it in place). */
  sessionsRecent(): Session[] {
    return this.ensureDerived().recent;
  }
  /** The desktop sidebar's order: the latest user message first, then creation; ties by id. Shared, do not mutate. */
  sessionsByUserMessage(): Session[] {
    return this.ensureDerived().byUser;
  }
  projectsRecent(): Project[] {
    return this.ensureDerived().projects;
  }
  /** How many sessions name `id` as their parent. */
  childCount(id: string): number {
    return this.ensureDerived().children.get(id)?.length ?? 0;
  }
  /** The child a `session`/`fork` tool call launched, by its parent session and call id. */
  childForCall(parentId: string, callId: string): Session | undefined {
    return this.ensureDerived().childCalls.get(`${parentId}\u0000${callId}`);
  }
  /** The top-level session a parent chain ends at (the session itself for a root). */
  rootOf(id: string): string | undefined {
    return this.ensureDerived().roots.get(id);
  }
  isBusy(id: string): boolean {
    return this.ensureDerived().busy.get(id) ?? false;
  }
  /** Whether a waiting approval or question belongs to this session or a descendant. */
  attention(id: string): boolean {
    return this.ensureDerived().attention.get(id) ?? false;
  }
  /** Rail counters for one project; computed for every project in one pass per version. */
  projectCounts(id: string): ProjectCounts {
    return this.ensureDerived().counts.get(id) ?? [0, 0, 0, 0];
  }
  /** A project's running count and latest activity; `active` keeps the free function's one-hour rule. */
  projectActivity(id: string, now: number) {
    const a = this.ensureDerived().activity.get(id);
    const running = a?.running ?? 0, latest = a?.latest ?? 0;
    return { running, latest, active: running > 0 || (latest > 0 && now - latest * 1000 < 3_600_000) };
  }
  /** Ids of a session and all its descendants, parents before children, in map order. */
  tree(id: string): string[] {
    const { children } = this.ensureDerived();
    const out = [id];
    const seen = new Set(out);
    for (let i = 0; i < out.length; i++) {
      for (const child of children.get(out[i]) ?? []) {
        if (seen.has(child.id)) continue;
        seen.add(child.id);
        out.push(child.id);
      }
    }
    return out;
  }
}
