// Connection supervisor: handshake, snapshot, SSE with durable cursors, reconnect with backoff,
// resync, daemon-restart detection. Mirrors nexus-tui/src/sync.rs.
import { ApiError, Backoff, apiBase, eventStream, request, sleep } from "./transport";
import { Compat, CoreEvent, Info, OpenBundle, Session, Snapshot, TurnPage, checkCompat, parseApiVersion } from "./api";
import { Model } from "./reduce";

/** Messages a session opens with; `turn.load_older` reads this many more each time. */
export const MESSAGE_PAGE = 200;
/** Events that only change the live row (streamRev); they never rebuild the settled UI. */
const LIVE_ONLY = new Set(["text_delta", "reasoning_delta", "tool_args_delta", "tool_call_started", "part_done"]);

/** How a frame's event is delivered: only the live row, only the inspector, or the settled UI. */
export function eventKind(type: string): "live" | "wire" | "settled" {
  if (LIVE_ONLY.has(type)) return "live";
  if (type === "wire_event" || type === "wire_response") return "wire";
  return "settled";
}

export type ConnectionState =
  | { kind: "starting" }
  | { kind: "connecting" }
  | { kind: "live" }
  | { kind: "reconnecting"; attempt: number; retryAt: number; reason: string }
  | { kind: "offline"; reason: string; noDaemon: boolean }
  | { kind: "auth_failed"; reason: string }
  | { kind: "incompatible"; core: string; update: "client" | "core" };

export type Banner =
  | { kind: "newer_core"; core: string }
  | { kind: "api_unreported" }
  | { kind: "daemon_restarted" }
  | { kind: "resynced"; why: string };

export interface SyncHost {
  model: Model;
  setConnection(c: ConnectionState): void;
  setInfo(i: Info, c: Compat): void;
  /** Core's running code differs from the checkout (`/api/info` `stale`). */
  setStale?(stale: boolean): void;
  addBanner(b: Banner): void;
  /** The model changed: `selected` means the open session (or global state) is affected, `lists` the session lists. */
  changed(touched?: { selected?: boolean; lists?: boolean }): void;
  /** A text or reasoning delta: only the live timeline rows change. */
  streamed?(): void;
  /** Called once a fresh snapshot is applied, so views can reload selection. */
  snapshotApplied?(): void;
  configChanged?(): void;
  /** `provider.login` (sign-in progress, device code), `agents.changed` and the `mcp.*` events, for the Settings pages. */
  settingsEvent?(event: CoreEvent): void;
  contextChanged?(id: string): void;
  /** The full session row that came with a history load (`GET …/open`). */
  sessionLoaded?(id: string, row: Session): void;
  /** A session's history was loaded: one `/open` request and how long it took (debug timing). */
  historyLoaded?(id: string, info: { ms: number; open_ms: number; requests: number; messages: number; turns: number }): void;
  inputsChanged?(id: string): void;
  /** Global live-only notifications share the SSE cursor but never become session scratch. */
  globalEvent?(event: CoreEvent): void;
  inspectorEvent?(event: CoreEvent): void;
  handoffEvent?(event: CoreEvent): void;
  /** Every event, before it is applied (a pending turn start moves along from real events). */
  eventSeen?(event: CoreEvent): void;
  /** A session stopped running: its own or every descendant turn is done. */
  sessionFinished?(id: string): void;
  /** An approval or question is newly waiting. */
  sessionInput?(id: string): void;
  /** A kernel or background shell started, changed or finished. */
  resourcesChanged?(): void;
  /**
   * A new event stream's `server.connected` frame. `streamId` is that
   * connection's ephemeral identity for view reporting, or null from a Core
   * that does not issue one. It is a capability: never log or display it.
   */
  streamConnected?(streamId: string | null): void;
  /** The event stream that issued `streamId` ended; a newer stream's id is untouched. */
  streamClosed?(streamId: string): void;
  canStart: boolean;
}

export class Sync {
  private abort: AbortController | null = null;
  private stopped = false;
  private wake: (() => void) | null = null;
  private backoff = new Backoff();
  private pid: number | null = null;
  private needSnapshot = true;
  private everLive = false;
  private startedOnce = false;
  private incompatibleKey = "";
  private staleTimer: ReturnType<typeof setInterval> | null = null;
  /** The stream id of the last `server.connected` (null from a Core that issues none). */
  private lastStreamId: string | null = null;
  /** The first stream has connected, so the next one can tell whether it is a new stream. */
  private streamSeen = false;
  /** The daemon restarted or a resync was needed: the next connection must reload the selected history. */
  private reloadOnConnect = false;
  /** Bumped by `start`/`stop`: a loop from an earlier address exits instead of racing the new one. */
  private epoch = 0;

  constructor(private host: SyncHost, private pollMs = 2000) {}

  start() {
    this.stopped = false;
    void this.loop(++this.epoch);
    // The handshake only reads `/api/info` on a connection; code can change while the stream stays up.
    if (!this.staleTimer) this.staleTimer = setInterval(() => void this.pollStale(), 10_000);
  }
  stop() {
    this.stopped = true;
    this.epoch++;
    this.abort?.abort();
    this.wake?.();
    if (this.staleTimer) { clearInterval(this.staleTimer); this.staleTimer = null; }
  }
  private async pollStale() {
    if (!this.everLive) return;
    try {
      const info = await request<Info>("GET", "/api/info");
      this.host.setStale?.(!!info.stale);
    } catch { /* the connection banners already say Core is unreachable */ }
  }
  /** Point at a different Core (or reconnect once it is configured): drop the old loop and start over. */
  restart() {
    this.stop();
    this.backoff.reset();
    this.needSnapshot = true;
    this.everLive = false;
    this.startedOnce = false;
    this.pid = null;
    this.incompatibleKey = "";
    this.start();
  }
  /** Retry now (app.reconnect). */
  retryNow() { this.backoff.reset(); this.abort?.abort(); this.wake?.(); }
  forceSnapshot() { this.needSnapshot = true; this.abort?.abort(); }

  private pause(ms: number): Promise<void> {
    return new Promise((r) => { const t = setTimeout(() => { this.wake = null; r(); }, ms); this.wake = () => { clearTimeout(t); this.wake = null; r(); }; });
  }

  private async loop(epoch: number) {
    const h = this.host;
    h.setConnection({ kind: "connecting" });
    while (!this.stopped && epoch === this.epoch) {
      try {
        await this.session(epoch);
        // A stream that ends without an error (Core restarting, or a proxy
        // closing an idle stream) is reopened at once and quietly: the view
        // stays live instead of flashing "reconnecting" between two streams.
        if (this.stopped || epoch !== this.epoch) return;
        await this.pause(500);
        continue;
      } catch (err) {
        if (this.stopped || epoch !== this.epoch) return;
        const e = err instanceof ApiError ? err : new ApiError(0, String((err as Error)?.message ?? err));
        if (e.isCursor || (e.code === "overflow")) {
          this.needSnapshot = true;
          h.addBanner({ kind: "resynced", why: e.code ?? "cursor rejected" });
          continue; // immediate: refetch snapshot, resume after its watermark
        }
        if (e.isAuth) {
          h.setConnection({ kind: "auth_failed", reason: e.message });
          await this.pause(this.pollMs * 2);
          continue;
        }
        if ((e as any).incompatible) { await this.pause(this.pollMs * 2); continue; }
        const noDaemon = e.code === "no_daemon";
        if (noDaemon && !this.startedOnce && h.canStart && !this.everLive) {
          this.startedOnce = true;
          h.setConnection({ kind: "starting" });
          try { await fetch(`${apiBase()}/__nexus/start`, { method: "POST" }); } catch {}
          continue;
        }
        const delay = this.backoff.next();
        const attempt = this.backoff.failures;
        if (noDaemon || (!this.everLive && attempt >= 2)) {
          h.setConnection({ kind: "offline", reason: noDaemon ? "no daemon is running" : e.message, noDaemon });
        } else {
          h.setConnection({ kind: "reconnecting", attempt, retryAt: Date.now() + delay * 1000, reason: e.message });
        }
        await this.pause(delay * 1000);
        if (this.stopped || epoch !== this.epoch) return;
      }
    }
  }

  /** One connected session: runs until the stream ends or errors (always throws or never returns normally). */
  private async session(epoch: number): Promise<void> {
    const h = this.host, m = h.model;
    if (epoch !== this.epoch) throw new ApiError(0, "superseded");
    if (!this.everLive) h.setConnection({ kind: "connecting" });
    const info = await request<Info>("GET", "/api/info");
    const compat = checkCompat(parseApiVersion(info.api_version));
    h.setInfo(info, compat);
    h.setStale?.(!!info.stale);
    if (compat.kind === "incompatible") {
      const key = `${info.pid}:${compat.core.major}.${compat.core.minor}`;
      this.incompatibleKey = key;
      h.setConnection({ kind: "incompatible", core: `${compat.core.major}.${compat.core.minor}`, update: compat.update });
      const err = new ApiError(0, "incompatible API");
      (err as any).incompatible = true;
      throw err;
    }
    const restarted = this.pid !== null && info.pid !== this.pid;
    this.pid = info.pid ?? null;
    if (restarted) { this.needSnapshot = true; h.addBanner({ kind: "daemon_restarted" }); }
    if (this.needSnapshot || !m.generation) {
      const sel = m.selected?.sessionId;
      let snap: Snapshot;
      try {
        snap = await request<Snapshot>("GET", "/api/snapshot", { query: { session: sel, message_limit: 200 } });
      } catch (e) {
        if (e instanceof ApiError && e.status === 404 && sel) { m.select(null); snap = await request<Snapshot>("GET", "/api/snapshot", { query: { message_limit: 200 } }); }
        else throw e;
      }
      if (epoch !== this.epoch) throw new ApiError(0, "superseded");
      m.applySnapshot(snap);
      this.needSnapshot = false;
      h.snapshotApplied?.();
      h.changed();
      // The snapshot's messages are bounded and carry no diagnostics: reload the full
      // history (it merges with whatever the stream applies meanwhile). The next
      // `server.connected` must not read it a second time as well.
      this.reloadOnConnect = false;
      if (m.selected) void this.loadSelected().catch(() => {});
      this.reloadWatched();
    }
    if (epoch !== this.epoch) throw new ApiError(0, "superseded");
    this.abort = new AbortController();
    const signal = this.abort.signal;
    let buf: CoreEvent[] = [];
    let scheduled = false;
    /** This connection's view-reporting capability; never logged or shown. */
    let streamId: string | null = null;
    const flush = () => {
      scheduled = false;
      let resync: string | null = null;
      let closed: string | null = null;

      let affects = false;
      let sawLive = false;
      // Only an event in the open session's tree (or global state) may repaint the timeline, composer and header.
      // A background session's event still updates the lists through `lists`.
      const selectedId = m.selected?.sessionId;
      const selectedRoot = selectedId ? m.rootOf(selectedId) : undefined;
      // Unfocused groups draw their sessions too (plan 45): their live events must repaint them.
      const watchedRoots = new Set(m.pinned.map((id) => m.rootOf(id) ?? id));
      let selectedTouched = false;
      let listsTouched = false;
      for (const ev of buf) {
        // Text, reasoning and tool-call fragments only feed the live row. They must not rebuild the
        // settled list, the rail, the list or the header: one `streamRev` per frame is enough.
        const kind = eventKind(ev.type);
        if (kind === "live") sawLive = true;
        else if (kind === "settled") {
          affects = true;
          listsTouched = true;
          const sid = ev.session_id;
          if (!sid || ev.type.startsWith("permission.") || ev.type.startsWith("question.")) selectedTouched = true;
          else if (sid && (m.rootOf(sid) ?? sid) === selectedRoot) selectedTouched = true;
          else if (sid && watchedRoots.has(m.rootOf(sid) ?? sid)) selectedTouched = true;
        }
        const sid = ev.session_id;
        const canFinish = ev.type === "session.status" || ev.type === "turn.recovered" ||
          ev.type === "session.created" || ev.type === "session.updated" ||
          ev.type === "session.deleted" || ev.type === "project.deleted";
        const rootId = sid && canFinish && h.sessionFinished ? m.rootOf(sid) : undefined;
        const wasBusy = !!rootId && m.isBusy(rootId);
        if (ev.type.startsWith("input.") && ev.session_id) h.inputsChanged?.(ev.session_id);
        if (ev.type === "config.changed") h.configChanged?.();
        if (ev.type === "provider.login" || ev.type === "agents.changed" || ev.type === "mcp.login" || ev.type === "mcp.connected" || ev.type === "mcp.disconnected" || ev.type === "mcp.changed") h.settingsEvent?.(ev);
        h.eventSeen?.(ev);
        const r = m.applyEvent(ev);
        if (typeof r === "object") { resync = r.resync; break; }
        if (r === "applied") h.inspectorEvent?.(ev);
        if (r === "applied" && sid) {
          if (rootId && wasBusy && !m.isBusy(rootId)) h.sessionFinished?.(rootId);
          if (ev.type === "permission.asked" || ev.type === "question.asked") h.sessionInput?.(sid);
        }
        if (r === "applied" && (ev.type === "session.handoff" || ev.type === "session.handoff_failed")) h.handoffEvent?.(ev);
        if (r === "applied" && ["code.cell", "kernel.deleted", "bash.started", "bash.finished", "browser.tabs", "browser.control"].includes(ev.type)) h.resourcesChanged?.();
        if (r === "applied" && !ev.session_id && (ev.type.startsWith("manager.") || ev.type.startsWith("recorder.") || ev.type.startsWith("automation.") || ["files.changed", "files.watch", "git.changed", "skills.changed", "mcp.changed", "mcp.failed", "voice.progress", "browser.install", "browser.window", "agents.changed", "extensions.changed", "config.changed", "manager.state", "manager.caption", "manager.speech", "manager.card", "manager.navigate"].includes(ev.type))) h.globalEvent?.(ev);
        if (r === "applied" && ["turn.summary", "message.added", "session.updated"].includes(ev.type) && ev.session_id && ev.session_id === m.selected?.sessionId) { h.contextChanged?.(ev.session_id); if (ev.type === "turn.summary") closed = ev.session_id; }
      }
      if (closed) void this.refreshLedger(closed).catch(() => {});
      buf = [];
      if (affects || resync) h.changed({ selected: selectedTouched || !!resync, lists: listsTouched || !!resync });
      else if (sawLive && h.streamed) h.streamed();
      if (resync) { this.needSnapshot = true; h.addBanner({ kind: "resynced", why: resync }); this.abort?.abort(); }
    };
    try {
      for await (const f of eventStream(m.cursor(), signal)) {
        if (f.event === "server.connected") {
          this.backoff.reset(); this.everLive = true; this.startedOnce = false; // one start attempt per outage
          h.setConnection({ kind: "live" });
          let id: string | null = null;
          try {
            const data = JSON.parse(f.data);
            if (typeof data?.stream_id === "string" && data.stream_id && data.stream_id.length <= 256) id = data.stream_id;
          } catch {}
          streamId = id;
          h.streamConnected?.(id);
          // Fetch after subscription registration; queued live deltas merge by request seq.
          // A stream that ends cleanly reconnects immediately: reload only for a new stream
          // (a real reconnect, a restart or a resync), not for those back-to-back reopens.
          const newStream = this.streamSeen && (id !== this.lastStreamId || this.reloadOnConnect);
          this.streamSeen = true;
          this.lastStreamId = id;
          this.reloadOnConnect = false;
          if (m.selected && newStream) void this.loadSelected().catch(() => {});
          if (newStream) this.reloadWatched();
          continue;
        }
        if (f.event === "bus.overflow") { this.needSnapshot = true; throw new ApiError(0, "event stream overflow", "overflow"); }
        let ev: CoreEvent;
        try { ev = JSON.parse(f.data); } catch { this.needSnapshot = true; throw new ApiError(0, "undecodable event", "overflow"); }
        buf.push(ev);
        if (!scheduled) { scheduled = true; queueMicrotask(flush); }
      }
    } catch (e) {
      if (signal.aborted && this.needSnapshot) { flush(); return this.session(epoch); }
      if (signal.aborted && !this.stopped) { flush(); throw new ApiError(0, "reconnecting"); }
      flush();
      throw e;
    } finally {
      if (streamId) h.streamClosed?.(streamId);
    }
    flush();
  }

  /**
   * Load the selected session's history in one request (`GET …/open`): the newest messages, the
   * frozen starting context and exactly the turn summaries covering them, with the spend ledger. The event log is
   * not read: live events cover the running turn, summaries cover the rest.
   */
  async loadSelected(): Promise<void> {
    const id = this.host.model.selected?.sessionId;
    if (!id) return;
    this.host.contextChanged?.(id);
    this.host.inputsChanged?.(id);
    await this.loadView(id, () => this.host.model.selected?.sessionId === id);
  }

  /** Sessions an unfocused group shows (plan 45): their views are pinned and their history read, as the TUI's `Watch`. */
  private watched: string[] = [];
  watch(ids: string[]) {
    const fresh = ids.filter((id) => !this.watched.includes(id));
    this.watched = [...ids];
    for (const id of fresh) void this.loadWatched(id).catch(() => {});
  }
  /** Watched views may have missed events (a reconnect or a snapshot): read them again. */
  private reloadWatched() { for (const id of this.watched) void this.loadWatched(id).catch(() => {}); }
  private loadWatched(id: string) {
    const m = this.host.model;
    return this.loadView(id, () => this.watched.includes(id) && m.viewOf(id) !== null);
  }

  /** Read a session's history into its (selected or cached) view while `wanted` holds. */
  private async loadView(id: string, wanted: () => boolean): Promise<void> {
    const m = this.host.model;
    const t0 = Date.now();
    let b: OpenBundle;
    try {
      b = await request<OpenBundle>("GET", `/api/session/${id}/open`, { query: { limit: MESSAGE_PAGE } });
      if (!b || !Array.isArray(b.messages) || !Array.isArray(b.turns)) throw new Error("Core returned no history");
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) throw e; // the session is gone: the caller says so
      if (!wanted()) return;
      // A bundle that cannot be read must never leave the timeline silently blank: say why.
      m.applyHistory({ sessionId: id, messages: [], turns: [], floor: null, usage: null, starting: null, turnsGap: `messages failed to load (${String((e as Error)?.message ?? e)})` });
      this.host.changed();
      return;
    }
    const openMs = Date.now() - t0;
    if (!wanted()) return;
    m.applyHistory({
      sessionId: id, messages: b.messages, messagesMore: !!b.messages_more, starting: b.starting, turnsGap: null,
      turns: b.turns, turnsMore: !!b.turns_more_before, floor: b.floor ?? null, usage: b.usage ?? null,
    });
    if (b.session) this.host.sessionLoaded?.(id, b.session);
    this.host.historyLoaded?.(id, { ms: Date.now() - t0, open_ms: openMs, requests: 1, messages: b.messages.length, turns: b.turns.length });
    this.host.changed();
  }

  /** Re-read the ledger (and floor) after a turn closed; the summary itself came on the stream. */
  async refreshLedger(id: string): Promise<void> {
    const m = this.host.model;
    const page = await request<TurnPage>("GET", `/api/session/${id}/turn`, { query: { limit: 1 } });
    if (m.selected?.sessionId !== id || !page?.usage) return;
    m.applyLedger(id, page.usage, page.floor ?? null, m.lastId);
    this.host.changed();
  }
}
