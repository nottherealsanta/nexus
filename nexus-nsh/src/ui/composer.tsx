import { Image, Scroll, Text, View, computed, effect, keyboardFrame, keymap, safeArea, signal, untracked, windowSize } from "nsh";
import { Button, Input, Tooltip } from "nsh/base";
import { sendChoice } from "./mobile/state";
import { Btn, Icon, IconButton, FOCUS, UI_FONT, Shimmer, Status, StatusRail, T, TS, pathTail, shortPath } from "./kit";
import { dockHeight } from "../core/manager";
import { PRINTABLE_KEYS, printableOf } from "../manager";
import { COMPACTING_LOCK, availability, dictateQuick, bindOpenKeys, blurComposer, byId, commands, draftKey, focusComposer, focusWaiting, fuzzyMatch, onComposerDictationKeep, openInlinePicker, questionLineFocus, pasteClipboard, keyLabel, otherWaits, questionLocked, restorePendingParts, resumeArchived, run, runSlashCommand, sendPrompt, stopAndKeepComposerDictation, term, toKeystroke, waitItems } from "../commands";
import type { Cmd } from "../commands";
import type { InlinePickerKind, PickerItem } from "../store";
import { compactApproval } from "../mobile";
import {
  pendingTurns, agentCatalog, contextBudget, contextDetail, draftContext, draftContextKey, draftModelRef, draftPlanContext, pendingInputs, loadInputs, loadPromptHistory, promptHistory, centre, config, confirmDialog, connection, currentProject, draft, rememberedModel, info, isNarrow, live, m, model, touch, modelCatalog, tick, inlinePicker, patchConfig,
  phone, projectWorktrees, sessionDraft, sessionWorktrees, currentWorktree, userHome, viewResources, viewed, waitIndex, toast, annotating,
  bashJobs, loadResources, resourceCounts, resourcesOpen, resourcesKind, composerFocused, questionLine, flowStage, flowProject,
} from "../store";
import { ApiError, newKey, request } from "../core/transport";
import { liveRequests, requestsOf } from "../core/turns";
import { Approval, Question, QuestionItem } from "../core/api";
import { agentColor, agentSlot } from "../agent-color";
import { detailOf, fmtDuration } from "./timeline";
import type { ToolDetailLine } from "./timeline";
import { DiffView, diffItems } from "./diff";
import { TEXT_INSET, TimelineColumn } from "./reading-column";
import { activityOffsetPercent, activityPhase } from "./activity-motion";
import { RetryNotices } from "./retry-notices";
import { refreshTerminals, terminalAvailable, terminalFocused, terminalItems, terminalOpen } from "../terminal-panel";
import { openTerminalTab } from "../layout-state";

import { imageDrafts, readImage } from "../images";
import { editPastes, isBigPaste, makePaste, normalisePaste, pasteDrafts, pasteLabel, prunePastes } from "../pastes";
import { cancelDictation, dictationElapsedSeconds, stopDictation } from "../dictation";
import { formatBytes, keepDictationPreview } from "../dictation-logic";
import { createSpaceHold } from "../space-hold";
import { dictationPhase, dictationPlain, dictationPreview, dictationTarget, voiceDownloadProgress } from "../voice-state";
import { PhoneApprovalChoices } from "./mobile/approval";
import { fileCandidates, fileMenu } from "../file-completion";
import { originLabel } from "../origin";

// Composer (DESIGN_PLAN D11, I5): a card on the panel surface, pill selectors, the context meter,
// the completion layer floating over the timeline from its top edge and the project strip below. On a phone the card
// is two compact rows (input, then selectors and mic/send), with the Working status in the conversation header.
declare const navigator: any;
const focused = signal(false);
const pendingSelection = signal<{ session: string; id: string } | null>(null);
const selected = signal(0);
/** The completion token the user closed with Esc; it reopens when the token changes. */
const dismissed = signal<string | null>(null);
const atListing = signal<{ scope: string; cache: { prefix: string; paths: string[] }[]; pool: string[] | null }>({ scope: "", cache: [], pool: null });
const atAsking = new Set<string>();
/** One submission at a time per draft (session, or a project's new-session screen): repeated taps share the first request. */
const sendingDrafts = new Set<string>();
const MENU_LIMIT = 8;
// One text metric for every line the composer draws: the field itself, the live dictation preview
// and the typed/spoken runs inside it. The preview is a stack of line elements, so a run with its
// own (or the font's natural) line height would make a hard-newline line sit closer than a
// soft-wrapped one; the blank line between the notice and the transcript must stay one line tall.
const COMPOSER_TEXT = "text-[16px] leading-6";
const COMPOSER_LINE_HEIGHT = 24;

type CompletionRow = {
  key: string; value: string; help: string; hint?: string; muted?: string; accept: string;
  file?: { name: string; dir: string; folder: boolean };
  /** Inline catalog rows: secondary text for the selected row and the action accepting it runs. */
  detail?: string[]; favorite?: boolean; run?: () => void | Promise<void>;
};
type CompletionKind = "slash" | "file" | InlinePickerKind;
type Completion = {
  kind: CompletionKind; query: string; dir: string; prefix: string; rows: CompletionRow[];
  title?: string; note?: string;
  /** Argument completion: the command text that accepting removes from the draft. */
  remove?: { start: number; end: number };
};
const ARGUMENT_KINDS: Record<string, InlinePickerKind> = { model: "model", agent: "agent", effort: "effort" };
const isPickerKind = (kind: CompletionKind): kind is InlinePickerKind => kind === "model" || kind === "agent" || kind === "effort";
/** `/model <filter>`, `/agent <filter>`, `/effort <filter>`: the inline list follows the argument. */
export function argumentCompletion(text: string): { kind: InlinePickerKind; query: string } | null {
  if (text.includes("\n")) return null;
  const match = text.match(/^\/(model|agent|effort)[ \t]+([\s\S]*)$/);
  return match ? { kind: ARGUMENT_KINDS[match[1]], query: match[2].replace(/^[ \t]+/, "") } : null;
}

/** `/` completes a first-word command; `@` completes the token at the caret. */
function completionFor(text: string, prefix: string): Completion | null {
  if (prefix === text && /^\/\S*$/.test(text)) {
    const query = text.slice(1).toLowerCase();
    const rows = commands
      .filter((c: Cmd) => !!c.slash && c.slash.toLowerCase().startsWith(query))
      .map((c: Cmd): CompletionRow => {
        const a = availability(c);
        return { key: c.id, value: `/${c.slash}`, help: c.title, hint: keyLabel(c) ?? undefined, muted: a.ok ? undefined : a.reason, accept: `/${c.slash} ` };
      });
    return { kind: "slash", query, dir: "", prefix, rows };
  }
  const at = !text.startsWith("!") && prefix.match(/(?:^|\s)@([^\s]*)$/);
  if (at) {
    const query = at[1];
    const slash = query.lastIndexOf("/");
    const dir = slash < 0 ? "" : query.slice(0, slash + 1);
    const scope = JSON.stringify([currentProject(), viewed()?.id ?? null]);
    const listing = atListing();
    const hits = listing.scope === scope ? fileCandidates(listing.cache, prefix) : null;
    const paths = hits ? fileMenu(query, hits, listing.pool) : [];
    const rows = paths
      .map((path): CompletionRow => {
        const isDir = path.endsWith("/");
        const trimmed = isDir ? path.slice(0, -1) : path;
        const split = trimmed.lastIndexOf("/");
        const name = trimmed.slice(split + 1) + (isDir ? "/" : "");
        const parent = split < 0 ? "" : trimmed.slice(0, split + 1);
        return { key: path, value: `@${path}`, help: isDir ? "directory" : "file", file: { name, dir: parent, folder: isDir }, accept: `@${path}${isDir ? "" : " "}` };
      });
    return { kind: "file", query, dir, prefix, rows };
  }
  return null;
}

export function Composer() {
  return <If when={viewed()?.kind !== "manager"} else={<View class="px-5 py-4"><Text class={T.meta}>Manager session · read-only debug view</Text></View>}>{() => <EditableComposer />}</If>;
}
function EditableComposer() {
  let ref: any;
  let previewRef: any;
  const followPreview = () => { setTimeout(() => { try { previewRef?.scrollToEnd({ animated: false }); } catch {} }, 0); };
  effect(() => { dictationPreview(); followPreview(); });
  focusComposer.fn = () => { try { ref?.focus(); } catch {} };
  blurComposer.fn = () => { try { ref?.blur(); } catch {} };
  questionLineFocus.fn = (end) => { try { ref?.focus(); if (end) setTimeout(() => { const n = (qAnswer()?.text ?? "").length; try { ref?.setSelection(n, n); } catch {} }, 0); } catch {} };
  questionLineFocus.leave = () => { try { ref?.blur(); } catch {} };
  const h = signal(22);
  // The dock's own width, measured rather than taken from the window: the provider label leaves
  // when the controls would overprint, which the window width alone cannot say.
  const dockWidth = signal(0);
  const key = () => draftKey();
  const text = () => draft()[key()] ?? "";
  const inlineDictation = () => !qMode() && dictationTarget() === key() && (dictationPhase() === "recording" || dictationPhase() === "stopping") && !!dictationPreview().trim();
  const previewLines = () => {
    const prefix = text() && !/\s$/.test(text()) ? `${text()} ` : text();
    let offset = 0;
    return (prefix + dictationPreview()).split("\n").map((line) => {
      const split = Math.max(0, prefix.length - offset);
      offset += line.length + 1;
      return { typed: line.slice(0, split), spoken: line.slice(split) };
    });
  };
  const images = () => imageDrafts()[key()] ?? [];
  // A question takes the composer's slot on desktop (plan 47): this input is its "add context" line, and the
  // draft is left alone. The phone keeps its compact card.
  const dq = () => dockedQuestion();
  const qItem = () => { const q = dq(); if (!q) return null; const page = askPageOf(q.id); return page < q.questions.length ? q.questions[page] : null; };
  const qMode = () => !!dq();
  const qAnswer = () => { const q = dq(), qq = qItem(); return q && qq ? answers()[`${q.id}:${qq.id}`] ?? blankAnswer() : null; };
  const shown = () => qMode() ? qAnswer()?.text ?? "" : text();
  const pasting = signal(false);
  // Options come first: the line takes the caret only for a text-only question; Esc, Up and typing move between them.
  // Only a new question or page moves the caret: `dq()` re-reads on every model change, and an event arriving
  // while the user types context must not take the caret out of the line.
  let placed = "";
  effect(() => {
    const q = dq(), qq = qItem();
    if (!q || !qq || submitted().has(q.id)) { questionLine.set(false); placed = ""; return; }
    const at = `${q.id}:${qq.id}`;
    if (at === placed) return;
    placed = at;
    const textOnly = !qq.options.length;
    // Not cleared on a re-run: a model tick must not cancel it, and timers run in order, so the latest page wins.
    setTimeout(() => { if (placed !== at) return; try { if (textOnly) ref?.focus(); else ref?.blur(); } catch { /* unmounted meanwhile */ } }, 0);
  });
  const appendImages = (target: string, added: import("../images").DraftImage[]) => {
    const all = [...(imageDrafts()[target] ?? []), ...added];
    const bytes = all.reduce((n, i) => n + (i.data_url.length - i.data_url.indexOf(",") - 1) * 3 / 4, 0);
    if (all.length > 8 || bytes > 8 * 1024 * 1024) throw new Error("At most eight images and 8 MiB per message");
    // TUI parity: each attachment is `Image A`, `Image B`, … so its `[Image A]` marker means one image.
    const taken = new Set(all.map((i) => i.name));
    for (const image of added) {
      const letter = "ABCDEFGHIJKLMNOPQRSTUVWXYZ".split("").find((l) => !taken.has(`Image ${l}`));
      if (letter) { image.name = `Image ${letter}`; taken.add(image.name); }
    }
    imageDrafts.update((d) => ({ ...d, [target]: all }));
  };
  const pasteImages = async (files: File[]) => {
    if (!files.length || reason() || pasting()) return;
    const target = key();
    if ((imageDrafts()[target]?.length ?? 0) + files.length > 8) { toast("error", "At most eight images per message"); return; }
    pasting.set(true);
    try {
      const added = await Promise.all(files.map(readImage));
      appendImages(target, added);
      // A session switch during the file read keeps the attachment on its own draft: markers go at
      // the caret only for the draft still on screen, else at the end of the captured one.
      if (key() === target) {
        for (const image of added) insertAtCaret(`[${image.name}]`);
      } else {
        const markers = added.map((image) => `[${image.name}]`).join("");
        draft.update((d) => ({ ...d, [target]: (d[target] ?? "") + markers }));
      }
    } catch (e) { toast("error", String(e)); }
    finally { pasting.set(false); }
  };
  /**
   * Remove an attachment, then rename the rest in order (`Image A`, `Image B`, …) and rewrite their
   * markers: Core labels images by attachment order, so a gap would make the draft's letters lie.
   */
  const removeImage = (image: import("../images").DraftImage, caretEnd?: number) => {
    const target = key();
    const kept = (imageDrafts()[target] ?? []).filter((i) => i.id !== image.id);
    const renamed = kept.map((i, n) => ({ ...i, name: `Image ${String.fromCharCode(65 + n)}` }));
    imageDrafts.update((d) => ({ ...d, [target]: renamed }));
    const moved = new Map<string, string>();
    kept.forEach((i, n) => {
      const from = i.name.replace(/^Image /, ""), to = renamed[n].name.replace(/^Image /, "");
      if (from !== to) moved.set(from, to);
    });
    const marker = `[${image.name}]`;
    const before = draft()[target] ?? "";
    const at = caretEnd !== undefined && caretEnd <= before.length && before.slice(0, caretEnd).endsWith(marker)
      ? caretEnd
      : -1;
    // Drop the removed attachment's own marker before the surviving ones move up.
    const t = at >= 0
      ? before.slice(0, at - marker.length) + before.slice(at)
      : before.split(marker).join("");
    const rewritten = moved.size
      ? t.replace(/\[Image ([A-Z])\]/g, (m, letter: string) => moved.has(letter) ? `[Image ${moved.get(letter)!}]` : m)
      : t;
    const nextCursor = at >= 0 ? at - marker.length : undefined;
    const keptDictation = takeOverDictation(target, before, rewritten, nextCursor);
    const next = keptDictation?.text ?? rewritten;
    if (next !== before) {
      draft.update((d) => ({ ...d, [target]: next }));
      prunePastes(target, next);
      if (keptDictation) placeCaret(keptDictation.cursor);
      else if (nextCursor !== undefined) placeCaret(nextCursor);
    }
  };
  const ses = () => viewed();
  const busy = () => { m(); const s = ses(); return !!s && (model.isBusy(s.id) || !!pendingTurns()[s.id]); };
  // While this session waits on the user, the waiting card owns the row: `Working · 2m 01s` above it
  // would run into `waiting on you`.
  const working = () => { m(); return busy() && waitItems().length === 0; };
  /** A question (not an approval) is the card in view: the composer is locked. Shared with prompt sends. */
  const questionPending = () => { m(); return questionLocked(); };
  const reason = (): string | null => {
    const c = connection();
    if (c.kind !== "live") return c.kind === "reconnecting" ? "Reconnecting to Core: read-only" : c.kind === "offline" ? "Core is offline: read-only" : c.kind === "auth_failed" ? "Authentication failed: read-only" : c.kind === "incompatible" ? "Incompatible API: blocked" : "Connecting to Core…";
    // A question owns the answer: keep the draft, but no typing, send, steer or queue.
    if (ses()?.handing_off) return COMPACTING_LOCK;
    if (questionPending()) return "Answer the question above";
    if (!currentProject() && centre() === "new_session") return "Add or choose a project first";
    return null;
  };
  const hasText = computed(() => text().trim().length > 0);
  const sendAfterDictation = signal(false);
  const dictatingHere = () => dictationTarget() === key() && (dictationPhase() === "recording" || dictationPhase() === "stopping");
  const canSend = () => !sendAfterDictation() && !reason() && !pasting() && (dictatingHere()
    || (dictationPhase() === "idle" && (hasText() || images().length > 0)));
  const canDictate = () => live() && !ses()?.archived && !questionPending();
  // Holding Ctrl+Space dictates until it is released; the words stay editable.
  const spaceHold = createSpaceHold({
    eligible: () => canDictate() && !qMode() && !phone && dictationPhase() === "idle",
    start: dictateQuick,
    stop: () => { if (dictationPhase() === "recording") void stopDictation(); else if (dictationPhase() !== "stopping") cancelDictation(); },
  });
  const isPlainModifierKey = (k: string) => /^(Control|Shift|Alt|Meta)$/.test(k);
  const isCtrlSpaceEvent = (e: { key: string; modifiers: { shift: boolean; control: boolean; alt: boolean; platform: boolean } }) =>
    e.key === " " && e.modifiers.control && !e.modifiers.shift && !e.modifiers.alt && !e.modifiers.platform;
  let suppressSubmitOnce = false;
  const shouldStopOnKeyDown = (e: { key: string; repeat: boolean; modifiers: { shift: boolean; control: boolean; alt: boolean; platform: boolean } }) => {
    if (!dictatingHere() || qMode()) return false;
    if (isPlainModifierKey(e.key)) return false;
    if (isCtrlSpaceEvent(e) || spaceHold.engaged()) return false;
    if (!phone && /^(enter|return)$/i.test(e.key) && !e.modifiers.shift && !e.modifiers.control && !e.modifiers.alt && !e.modifiers.platform) return false;
    return true;
  };
  const takeOverDictation = (target: string, before: string, edited: string, cursor?: number) => {
    if (dictationTarget() !== target || before === edited) return;
    const phase = dictationPhase();
    if (phase === "idle") return;
    const preview = dictationPreview().trim();
    const plain = dictationPlain();
    spaceHold.blur();
    if (preview) {
      cancelDictation();
      return keepDictationPreview(before, edited, preview, plain, dictationElapsedSeconds(), cursor);
    }
    if (phase === "recording") {
      void stopDictation();
      return;
    }
    if (phase !== "stopping") cancelDictation();
  };
  const placeCaret = (position: number) => {
    caret.set({ start: position, end: position });
    try { ref?.setSelection(position, position); } catch { /* the platform keeps the caret */ }
  };
  onComposerDictationKeep.fn = (target, cursor) => {
    spaceHold.blur();
    if (key() === target) placeCaret(cursor);
  };
  const send = async (mode: "send" | "steer" | "queue" | "interrupt" = busy() ? "steer" : "send", resumed = false): Promise<void> => {
    if (dictationPhase() !== "idle") {
      if (!canSend()) return;
      const target = key();
      sendAfterDictation.set(true);
      let finished: boolean;
      try { finished = await stopDictation(); }
      finally { sendAfterDictation.set(false); }
      if (finished && key() === target && canSend()) await send(mode, resumed);
      return;
    }
    const t = text().trim();
    // The question lock wins over a slash still in the draft; offline navigation stays available otherwise.
    if (t && !images().length && !questionPending() && runSlashCommand(t)) {
      draft.update((d) => ({ ...d, [key()]: "" }));
      prunePastes(key(), "");
      return;
    }
    if (!canSend()) { const r = reason(); if (r) toast("info", r); return; }
    // On a phone with an approval in view, the composer's text is "what to do instead": sending denies with it.
    const ask = phoneApproval();
    if (ask && t && !images().length) { denyFromComposer(ask); return; }
    if (ses()?.archived && !resumed) {
      resumeArchived(ses()!.id, () => send(mode, true));
      return;
    }
    const target = key();
    if (sendingDrafts.has(target)) return;
    const sent = images();
    sendingDrafts.add(target);
    try {
      const ok = await sendPrompt(t, sent, mode);
      if (ok && ses()) void loadInputs(ses()!.id).catch(() => {});
      if (ok) { const p = currentProject(); if (p) void loadPromptHistory(p).catch(() => {}); }
      if (ok) {
        draft.update((d) => ({ ...d, [target]: (d[target] ?? "").trim() === t ? "" : d[target] ?? "" }));
        imageDrafts.update((d) => ({ ...d, [target]: (d[target] ?? []).filter((i) => !sent.includes(i)) }));
        prunePastes(target, draft()[target] ?? "");
      }
    } finally {
      sendingDrafts.delete(target);
    }
  };
  const interrupted = () => term("session.interrupted");
  const agent = () => { m(); return ses()?.agent ?? sessionDraft().agent ?? "build"; };
  /** A session stored without a model still ran on one: the newest request's model, as a catalog ref when it is a bare id. */
  const requestModelRef = (id: string) => {
    const v = model.selected;
    if (!v || v.sessionId !== id) return "";
    const used = v.turns.flatMap((t) => requestsOf(t)).concat(liveRequests(v.scratch ?? [])).map((r) => r.model).filter(Boolean).at(-1) as string | undefined;
    if (!used) return "";
    return used.includes("/") ? used : modelCatalog().find((e) => e.ref.split("/").at(-1) === used)?.ref ?? "";
  };
  const modelRef = () => {
    m();
    const s = ses();
    return s ? (s.model ? String(s.model) : requestModelRef(s.id)) : draftModelRef();
  };
  const modelParts = () => {
    const ref = modelRef();
    if (!ref) return { name: "Select a model", provider: "" };
    const entry = modelCatalog().find((item) => item.ref === ref);
    if (!entry) return { name: ref.split("/").at(-1) ?? ref, provider: ref.includes("/") ? ref.split("/")[0] : "" };
    return { name: entry.name || ref.split("/").at(-1) || ref, provider: entry.provider || ref.split("/")[0] };
  };
  const effort = () => {
    const s: any = ses();
    const project = currentProject(), answer = draftContext();
    const planned = project && answer?.key === draftContextKey(project) ? answer.data.session?.effort : null;
    return s ? (s.effort || s.extra?.effort || "default") : ((sessionDraft().effort ?? planned) || "default");
  };
  /** The latest request's input occupancy, as a count and a share of the model's window. */
  const usage = (): { input: number; pct: number | null } | null => {
    m();
    const id = ses()?.id;
    const project = currentProject();
    const budget = id ? contextBudget()[id] : project ? draftPlanContext(project) : null;
    if (!budget || !Number.isFinite(budget.used)) return null;
    return { input: budget.used, pct: budget.window && budget.window > 0 ? 100 * budget.used / budget.window : null };

  };
  const usageLabel = () => {
    const u = usage();
    if (!u) return "";
    const id = ses()?.id;
    const prefix = !id || contextBudget()[id]?.exact === false ? "~" : "";
    if (u.pct === null) return prefix + compact(u.input);
    return `${prefix}${compact(u.input)} · ${u.pct >= 10 ? Math.round(u.pct) : u.pct.toFixed(1)}%`;
  };
  /** What the hover explains: occupancy, then the session's token totals and models.dev cost (the TUI's lines). */
  const usageLines = (): string[] => {
    const u = usage();
    if (!u) return [];
    const id = ses()?.id;
    const budget = id ? contextBudget()[id] : null;
    const window = budget?.window && budget.window > 0 ? budget.window : null;
    const entry = modelCatalog().find((item) => item.ref === modelRef());
    const tiers = [...new Set(((entry as any)?.tiers ?? []) as number[])].filter((t) => t > 0 && t !== window).sort((a, b) => a - b);
    const pct = (n: number) => `${(100 * u.input / n).toFixed(1)}%`;
    const lines = [window ? `Context: ${u.input.toLocaleString()} of ${window.toLocaleString()} tokens` : `Context: ${u.input.toLocaleString()} tokens (window unknown)`];
    const detail = [...tiers.map((t) => `${pct(t)} at ${compact(t)}`), ...(window ? [`${pct(window)} of window`] : [])];
    if (detail.length) lines.push(detail.join(" · "));
    lines.push(!budget ? "Estimated from the latest request's input tokens." : budget.exact ? "Provider usage." : "Estimated context.");
    const t = budget?.totals;
    if (t && t.requests > 0) {
      lines.push(`Session: ${compact(t.input)} in (${compact(t.cached)} cached) · ${compact(t.output)} out · ${compact(t.input + t.output)} total tokens`);
      lines.push(t.cost
        ? `Cost: ${money(t.cost.total)} (input ${money(t.cost.input)} · cached ${money(t.cost.cached)} · output ${money(t.cost.output)})`
        : "Cost: unknown (no models.dev price for a model used)");
    }
    return lines;
  };
  const meterPct = () => Math.min(100, usage()?.pct ?? 0);

  // Completion: the rows for the draft, the keys while it is open, the file listing for `@`, and
  // the inline catalog list (model/agent/effort) opened from a chip, command or `/model <filter>`.
  // Memoised so a keystroke that leaves completion closed (the usual one) wakes nothing that depends on it.
  const caret = signal({ start: 0, end: 0 });
  const caretAt = () => { const t = text(); const c = caret(); return c.start === c.end ? Math.min(c.end, t.length) : -1; };
  const completion = computed(() => {
    if (qMode()) return null;
    const at = caretAt();
    return at < 0 ? null : completionFor(text(), text().slice(0, at));
  });
  const favorites = () => ((config()?.values?.ui?.favorite_models ?? []) as string[]);
  const pickerRows = (kind: InlinePickerKind, items: PickerItem[], query: string): CompletionRow[] => {
    const fav = favorites();
    let list = items.filter((it) => fuzzyMatch(query, it.label) || fuzzyMatch(query, it.id) || fuzzyMatch(query, it.hint ?? ""));
    if (kind === "model") list = [...list.filter((it) => fav.includes(it.id)), ...list.filter((it) => !fav.includes(it.id))];
    return list.map((it) => ({
      key: it.id, value: it.label, help: it.hint ?? "", accept: "",
      detail: it.detail, favorite: kind === "model" ? fav.includes(it.id) : undefined, run: it.run,
    }));
  };
  const inlineCompletion = computed((): Completion | null => {
    const p = inlinePicker();
    if (!p || qMode()) return null;
    if (p.mode === "argument") {
      const arg = argumentCompletion(text());
      if (!arg || arg.kind !== p.kind) return null;
      return { kind: p.kind, query: arg.query, dir: "", prefix: "", rows: pickerRows(p.kind, p.items, arg.query), title: p.title, note: p.note, remove: { start: 0, end: text().length } };
    }
    return { kind: p.kind, query: p.query, dir: "", prefix: "", rows: pickerRows(p.kind, p.items, p.query), title: p.title, note: p.note };
  });
  const active = computed(() => inlineCompletion() ?? completion());
  const open = computed(() => {
    const i = inlineCompletion();
    if (i) return true;
    const c = completion();
    return !!c && c.rows.length > 0 && dismissed() !== (c.kind === "file" ? `@${c.query}` : c.prefix);
  });
  // A session (or draft) switch closes the inline list: its draft snapshot belongs to the old composer.
  let inlineDraftKey = draftKey();
  effect(() => {
    const k = draftKey();
    if (inlineDraftKey !== k && untracked(() => inlinePicker())) inlinePicker.set(null);
    inlineDraftKey = k;
  });
  // `/model <filter>` follows the draft: opening and closing the argument list is derived from the text.
  effect(() => {
    const arg = argumentCompletion(text());
    const cur = untracked(() => inlinePicker());
    if (cur?.mode === "own") return;
    if (arg) {
      if (cur?.mode !== "argument" || cur.kind !== arg.kind) openInlinePicker(arg.kind, "argument");
    } else if (cur?.mode === "argument") {
      inlinePicker.set(null);
    }
  });
  let lastCompletionToken = "";
  effect(() => {
    const c = completion();
    const token = c ? (c.kind === "file" ? `@${c.query}` : c.prefix) : "";
    if (token !== lastCompletionToken) { lastCompletionToken = token; dismissed.set(null); selected.set(0); }
  });
  // A new inline query (or list) starts at the first row.
  let lastInlineToken = "";
  effect(() => {
    const p = inlinePicker();
    const c = inlineCompletion();
    const token = p ? `${p.mode}:${p.kind}:${c?.query ?? ""}` : "";
    if (token !== lastInlineToken) { lastInlineToken = token; selected.set(0); }
  });
  const toggleFavorite = (row?: CompletionRow) => {
    if (!row) return;
    const fav = favorites();
    void patchConfig("ui.favorite_models", fav.includes(row.key) ? fav.filter((f) => f !== row.key) : [...fav, row.key]);
  };
  const accept = (row: CompletionRow) => {
    const c = active();
    if (!c) return;
    if (isPickerKind(c.kind)) {
      if (c.remove) {
        const t = text();
        const next = t.slice(0, c.remove.start) + t.slice(c.remove.end);
        draft.update((d) => ({ ...d, [key()]: next }));
        prunePastes(key(), next);
        caret.set({ start: c.remove.start, end: c.remove.start });
        try { ref?.setSelection(c.remove.start, c.remove.start); } catch { /* the platform keeps the caret */ }
      }
      inlinePicker.set(null);
      selected.set(0);
      void row.run?.();
      return;
    }
    const t = text();
    const start = c.prefix.length - (c.query.length + 1);
    const next = c.kind === "file" ? t.slice(0, start) + row.accept + t.slice(c.prefix.length) : row.accept;
    const position = c.kind === "file" ? start + row.accept.length : row.accept.length;
    draft.update((d) => ({ ...d, [key()]: next }));
    caret.set({ start: position, end: position });
    try { ref?.setSelection(position, position); } catch { /* the platform keeps the caret */ }
    selected.set(0);
  };
  effect(() => {
    if (!open()) return;
    const keys: Record<string, () => void> = {
      down: () => { const n = active()?.rows.length ?? 0; selected.set(Math.min(Math.max(0, n - 1), selected() + 1)); },
      up: () => selected.set(Math.max(0, selected() - 1)),
      tab: () => { const c = active(); const row = c?.rows[Math.min(selected(), (c?.rows.length ?? 1) - 1)]; if (row) accept(row); },
    };
    const c = active();
    if (c && isPickerKind(c.kind)) {
      keys.enter = () => { const row = c.rows[Math.min(selected(), (c.rows.length ?? 1) - 1)]; if (row) accept(row); };
      if (c.kind === "model") keys["ctrl+f"] = () => toggleFavorite(c.rows[Math.min(selected(), (c.rows.length ?? 1) - 1)]);
    }
    return bindOpenKeys(keys);
  });
  // Prompt history: Up on the composer's first line recalls older prompts, Down on its last line
  // returns toward the draft. Elsewhere the arrows belong to the input and move the caret between
  // lines, so a recalled multi-line prompt is walked line by line before the one before it.
  const recall = signal<{ at: number; scratch: string } | null>(null);
  const recalled = computed(() => { const r = recall(); const e = promptHistory().entries; return r && e[r.at] === text() ? r : null; });
  // The caret as the input reports it (UTF-16 units, clamped to the draft a replacement shortened);
  // a selection takes no arrow.
  const onFirstLine = computed(() => { const at = caretAt(); return at >= 0 && !text().slice(0, at).includes("\n"); });
  const onLastLine = computed(() => { const at = caretAt(); return at >= 0 && !text().slice(at).includes("\n"); });
  const draftEmpty = computed(() => !(draft()[draftKey()] ?? "").length);
  // The input reports a paste instead of inserting it: small text goes in at the caret, and a
  // big paste becomes one atomic marker, as it does in the TUI.
  const insertAtCaret = (insert: string) => {
    const value = text();
    const target = key();
    const c = caret();
    const start = Math.min(c.start, value.length);
    const end = Math.max(start, Math.min(c.end, value.length));
    const edited = value.slice(0, start) + insert + value.slice(end);
    const kept = takeOverDictation(target, value, edited, start + insert.length);
    draft.update((d) => ({ ...d, [target]: kept?.text ?? edited }));
    placeCaret(kept?.cursor ?? start + insert.length);
  };
  const pasteText = (raw: string) => {
    if (!raw || reason()) return;
    const clean = normalisePaste(raw);
    const target = key();
    prunePastes(target, text());
    if (!isBigPaste(clean)) { insertAtCaret(clean); return; }
    // The same content again reveals the first marker it stands for, in place.
    const known = (pasteDrafts()[target] ?? []).find((p) => p.text === clean && text().includes(p.marker));
    if (known) {
      const value = text();
      const c = caret();
      const before = Math.min(c.start, value.length);
      const at = value.slice(0, before).endsWith(known.marker) ? before - known.marker.length : value.indexOf(known.marker);
      const edited = value.slice(0, at) + clean + value.slice(at + known.marker.length);
      const kept = takeOverDictation(target, value, edited, at + clean.length);
      const next = kept?.text ?? edited;
      draft.update((d) => ({ ...d, [target]: next }));
      prunePastes(target, next);
      placeCaret(kept?.cursor ?? at + clean.length);
      return;
    }
    const entry = makePaste(clean, pasteDrafts()[target] ?? [], text());
    pasteDrafts.update((d) => ({ ...d, [target]: [...(d[target] ?? []), entry] }));
    insertAtCaret(entry.marker);
  };
  // Ctrl+V (and the palette's "Paste"): image if the clipboard has one, else text, else a toast.
  pasteClipboard.fn = async () => {
    if (reason()) return;
    const empty = () => toast("info", "The clipboard is empty");
    try {
      const items = (await navigator.clipboard.read?.()) ?? [];
      for (const item of items) {
        const type = item.types.find((t: string) => t.startsWith("image/"));
        if (type) { const blob = await item.getType(type); void pasteImages([new File([blob], "clipboard.png", { type })]); return; }
      }
      for (const item of items) {
        if (item.types.includes("text/plain")) { const t = await (await item.getType("text/plain")).text(); if (t) { pasteText(t); return; } }
      }
      if (items.length) { empty(); return; }
    } catch { /* read() may be refused or missing; readText is the fallback */ }
    try {
      const t = await navigator.clipboard.readText();
      if (t) pasteText(t); else empty();
    } catch { toast("error", "Could not read the clipboard; use the platform paste shortcut"); }
  };
  // `viewed()` changes on every model bump; reload only when the project or the viewed session changes.
  let historyKey = "";
  effect(() => {
    const project = currentProject();
    const key = `${project ?? ""}|${viewed()?.id ?? ""}`;
    if (key === historyKey) return;
    historyKey = key;
    if (project) void loadPromptHistory(project).catch(() => { historyKey = ""; });
  });
  effect(() => {
    if (qMode() || !focused() || open() || pendingSelection() || (draftEmpty() && (pendingInputs()[viewed()?.id ?? ""]?.inputs.length ?? 0) > 0)) return;
    const entries = promptHistory().entries;
    if (!entries.length) return;
    // A recalled prompt lands with its caret at the end: Up then walks its lines before the next one.
    const set = (v: string) => {
      draft.update((d) => ({ ...d, [key()]: v }));
      caret.set({ start: v.length, end: v.length });
      try { ref?.setSelection(v.length, v.length); } catch { /* the platform keeps the caret */ }
    };
    const keys: Record<string, () => void> = {};
    if (onFirstLine()) keys.up = () => {
      const r = recalled();
      const at = r ? Math.min(entries.length - 1, r.at + 1) : 0;
      recall.set({ at, scratch: r ? r.scratch : text() });
      set(entries[at]);
    };
    if (recalled() && onLastLine()) keys.down = () => {
      const r = recalled();
      if (!r) return;
      if (r.at === 0) { recall.set(null); set(r.scratch); return; }
      recall.set({ at: r.at - 1, scratch: r.scratch });
      set(entries[r.at - 1]);
    };
    return bindOpenKeys(keys);
  });
  effect(() => {
    if (!dictatingHere() || qMode() || !focused()) return;
    const stop = () => { stopAndKeepComposerDictation(key()); };
    const offs: (() => void)[] = [];
    const bind = (k: string, fn: () => void, passThrough: boolean) => {
      try { offs.push(keymap.bind(k, fn, { when: "always", passThrough })); } catch {}
    };
    if (!phone) bind("enter", () => { void send(); }, false);
    bind("escape", stop, false);
    if (busy()) {
      bind("tab", stop, false);
      bind(toKeystroke(byId.get("composer.interrupt_send")?.keys?.nsh ?? "alt+enter"), stop, false);
    } else {
      bind("tab", stop, true);
    }
    for (const k of ["end", "home", "pageup", "pagedown", "left", "right", "up", "down"]) {
      bind(k, stop, true);
    }
    return () => offs.forEach((f) => f());
  });
  effect(() => {
    if (!focused() || !busy() || !canSend() || open() || dictatingHere()) return;
    // Alt+Enter (Option+Enter on macOS): cancel the running turn and run this message first (plan 25).
    return bindOpenKeys({
      tab: () => { void send("queue"); },
      [toKeystroke(byId.get("composer.interrupt_send")?.keys?.nsh ?? "alt+enter")]: () => { void send("interrupt"); },
    });
  });
  // Backspace immediately after a pasted `[Image X]` marker deletes the whole marker and its attachment in one press (TUI parity).
  const imageAtCaret = computed(() => {
    if (qMode() || !focused() || questionPending() || reason()) return null;
    const list = images();
    if (!list.length) return null;
    const c = caret();
    if (c.start !== c.end) return null;
    const value = text();
    if (c.end > value.length) return null;
    const before = value.slice(0, c.end);
    const match = list.find((image) => before.endsWith(`[${image.name}]`));
    return match ? { image: match, end: c.end } : null;
  });
  effect(() => {
    const hit = imageAtCaret();
    if (!hit) return;
    return bindOpenKeys({
      backspace: () => removeImage(hit.image, hit.end),
    });
  });
  // Shift+Tab cycles the composer's eligible agents, wrapping. A picker, modal, inline edit,
  // completion list or focused terminal owns the keys instead; an existing session still asks
  // Core first, so a mid-turn switch keeps the picker's cache warning.
  effect(() => {
    if (!focused() || open() || terminalFocused() || term("overlay.open") || term("dialog.open") || term("text_edit.active")) return;
    return bindOpenKeys({ "shift+tab": () => { void run("agent.cycle"); } });
  });
  effect(() => {
    const c = completion();
    const project = currentProject();
    if (!c || c.kind !== "file" || !project) return;
    const session = viewed()?.id;
    const scope = JSON.stringify([project, session ?? null]);
    if (untracked(() => atListing().scope) !== scope) atListing.set({ scope, cache: [], pool: null });
    const ask = (query: string, limit: number, prefix: string | null) => {
      const k = JSON.stringify([scope, prefix, limit]);
      if (atAsking.has(k)) return;
      atAsking.add(k);
      void request<{ paths: string[] }>("GET", `/api/project/${project}/files/search`, { query: { q: query, limit, directories: "1", session } })
        .then((data) => {
          const state = untracked(() => atListing());
          if (state.scope !== scope) return;
          if (prefix === null) atListing.set({ ...state, pool: data.paths ?? [] });
          else if (untracked(() => completion()?.prefix) === prefix) {
            atListing.set({ ...state, cache: [...state.cache.filter((entry) => entry.prefix !== prefix), { prefix, paths: data.paths ?? [] }].slice(-64) });
          }
        }).catch(() => {}).finally(() => { atAsking.delete(k); });
    };
    const state = untracked(() => atListing());
    if (!state.pool) ask("", 100, null);
    if (!state.cache.some((entry) => entry.prefix === c.prefix)) ask(c.query, 30, c.prefix);
  });

  const agentName = () => capitalize(agent());
  /** Dictation and send/stop, at the end of the control row; the phone draws a smaller circle inside the 44 pt target. */
  const actions = () => (
    <View class={`shrink-0 flex-row items-center ${phone ? "gap-2" : "gap-1 ml-2"}`}>
      <If when={dictatingHere()}>
        <RoundButton icon="stop" label={dictationPhase() === "recording" ? "Stop and insert transcript" : "Finishing transcription"}
          testID="dictation-stop" disabled={dictationPhase() !== "recording"} onPress={() => void run("voice.dictate")} accent />
      </If>
      <If when={dictationPhase() === "idle"}>
        <RoundButton icon="mic" label="Dictate into composer" testID="dictation-start" disabled={!canDictate()}
          onPress={() => void run("voice.dictate")} reason={!canDictate() ? (questionPending() ? "Answer the question above" : ses()?.archived ? "Unarchive this session first" : "Core is not connected") : undefined} />
      </If>
      <If when={busy() && !canSend() && dictationPhase() === "idle"}
        else={<RoundButton icon="arrow-up" label="Send message" testID="send" disabled={!canSend()} filled={canSend()} onPress={() => void send()} onLongPress={() => { if (phone && busy() && canSend()) sendChoice.set({ choose: (mode) => void send(mode) }); }} reason={!canSend() ? (reason() ?? (sendAfterDictation() ? "Finishing transcription" : "Type a message first")) : undefined} />}>
        <RoundButton icon="stop" label="Interrupt" testID="stop" filled square onPress={() => void run("session.interrupt")} />
      </If>
    </View>
  );
  /** Agent and model (and Continue), on the control row with the phone's mic/send controls. */
  const selectors = () => (
    <View class={`flex-1 min-w-0 flex-row items-center ${phone ? "gap-1 overflow-hidden" : "gap-0"}`}>
      <Selector command="agent.change" label={phone ? agentName().slice(0, 3) : agentName()} full={phone ? `Agent: ${agentName()}` : undefined} labelClass={phone ? undefined : agentColor(agent())} testID="composer-agent" alignStart fixed={phone} />
      <If when={!phone}><Text class={`${T.meta} text-muted-foreground/60`}>·</Text></If>
      <Selector command="model.change" label={modelParts().name} full={phone ? `Model: ${modelParts().name}` : undefined} grow={phone} labelClass={modelRef() ? undefined : "text-primary"} sub={dockWidth() < 560 || !modelParts().provider ? undefined : modelParts().provider} testID="composer-model" />
      <If when={!phone}><Text class={`${T.meta} text-muted-foreground/60`}>·</Text></If>
      <Selector command="model.effort" label={phone ? effortShort(effort()) : effort()} full={phone ? `Reasoning effort: ${effort()}` : undefined} testID="composer-effort" fixed />
      <If when={!busy() && interrupted()}>
        <Btn label="Continue" icon="play" kind="ghost" onPress={() => run("session.continue")} disabled={!availability(byId.get("session.continue")!).ok} reason={availability(byId.get("session.continue")!).reason} testID="continue" />
      </If>
    </View>
  );
  return (
    <View class="w-full" testID="composer-area">
    <View class="w-full bg-background" style={{ paddingBottom: phone ? 0 : safeArea().bottom }} testID="composer-dock"
      onLayout={(b: any) => dockHeight.set(b.bounds?.size?.height ?? b.size?.height ?? 0)}>
    <TimelineColumn class="items-center">
        <View
          class={`w-full ${qMode() ? "pt-0" : phone ? "pt-1" : "pt-2"} pb-1`}
          accessibilityLabel="Composer" testID="composer-panel"
          onLayout={(b: any) => dockWidth.set(b.bounds?.size?.width ?? b.size?.width ?? 0)}
        >
          <PendingStack />
          <If when={images().length > 0 && !qMode()}>
            <View class="flex-row flex-wrap gap-2 pb-3" testID="image-previews">
              <Each of={images()} key={(image) => image.id}>
                {(image) => <View class="gap-1 w-20 shrink-0">
                  <View class="relative w-20 h-20">
                    <Button onPress={() => annotating.set({ key: key(), id: image().id })}
                      accessibilityLabel={`Mark up ${image().name}`} testID={`composer-image-${image().id}`}
                      class={`w-20 h-20 items-center justify-center border border-border-strong overflow-hidden ${FOCUS}`}>
                      <Image class="w-20 h-20" src={image().data_url} style={{ width: 80, height: 80, objectFit: "cover" }} accessibilityLabel={image().name} />
                    </Button>
                    <Button onPress={() => removeImage(image())}
                      accessibilityLabel="Remove image" testID={`remove-image-${image().id}`}
                      class={`absolute top-1 right-1 items-center justify-center rounded-full bg-popover hover:bg-accent ${isNarrow() ? "size-8" : "size-6"} ${FOCUS}`}>
                      <Icon name="x" size={12} />
                    </Button>
                  </View>
                  <Text style={{ numberOfLines: 1 }} class={T.meta}>{image().name}</Text>
                </View>}
              </Each>
            </View>
          </If>
          <If when={pasting()}><Text class={T.meta}>Preparing image…</Text></If>
          <DictationStatus />
          <If when={open()}>
            {() => {
              const c = () => active()!;
              const total = () => c().rows.length;
              const at = () => Math.min(selected(), total() - 1);
              // Eight rows show; beyond that the window follows the selection (the TUI scrolls the same way).
              const first = () => Math.max(0, Math.min(at() - MENU_LIMIT + 1, total() - MENU_LIMIT));
              const rows = () => c().rows.slice(first(), first() + MENU_LIMIT);
              const files = () => c().kind === "file";
              const picker = () => isPickerKind(c().kind);
              const chosen = () => c().rows[at()];
              // A layer over the timeline: its bottom sits 8px above the card, so opening it moves nothing.
              return (
                <View class="relative w-full h-0 z-50" testID="completion-anchor">
                  <View class="absolute left-0 bottom-2 bg-popover rounded-(--radius-card) p-1.5 border border-border overflow-hidden z-50" style={{ width: "100%", boxShadow: "0 12px 40px rgb(0 0 0 / 0.45)" }}
                    testID="completion" accessibilityLabel="Completion">
                    <If when={files() || picker()}>
                      <View class="flex-row items-center gap-2 px-2.5 pt-1.5 pb-2" testID="completion-header">
                        <Text class={`${T.meta} font-medium`} testID="completion-title">{picker() ? c().title : "Files"}</Text>
                        <Text style={{ numberOfLines: 1 }} class={`${T.mono} min-w-0 shrink`} testID="completion-query">{picker() ? (c().query ? `filter: ${c().query}` : "") : (c().dir || "./")}</Text>
                        <View class="flex-1" />
                        <Text class={T.meta}>{`${c().rows.length} ${c().rows.length === 1 ? "match" : "matches"}`}</Text>
                      </View>
                    </If>
                    <If when={picker() && total() === 0}>
                      <View class="px-2.5 py-2"><Text class={T.sec} testID="completion-note">{c().note ?? (c().query ? `Nothing matches “${c().query}”.` : "Nothing to choose from.")}</Text></View>
                    </If>
                    <Each of={rows()} key={(r) => r.key}>
                      {(r, i) => {
                        const sel = () => first() + i() === at();
                        return (
                          <Button onPress={() => accept(r())} selected={sel()} testID={`completion-${r().key}`}
                            class={`relative flex-row items-center gap-3 rounded-(--radius) ${sel() ? "bg-row-selected" : ""} ${isNarrow() ? "min-h-11" : "h-[34px]"} px-2.5 hover:bg-accent ${FOCUS}`}>
                            <If when={picker()} else={<If when={!!r().file} else={<>
                              <Text style={{ numberOfLines: 1, ...UI_FONT }} class={`shrink-0 ${T.base} font-medium ${r().muted ? "text-muted-foreground" : "text-foreground"}`}>{r().value}</Text>
                              <Text style={{ numberOfLines: 1, ...UI_FONT }} class={`flex-1 min-w-0 ${T.secondary} text-muted-foreground`}>{r().muted ? `${r().help} · ${r().muted}` : r().help}</Text>
                              <If when={!!r().hint}><Text style={UI_FONT} class={T.meta}>{r().hint ?? ""}</Text></If>
                            </>}>
                              <Icon name={r().file!.folder ? "files" : "read"} size={14} class={sel() ? "tint-foreground-secondary" : "tint-muted-foreground"} />
                              <Text style={{ numberOfLines: 1, ...UI_FONT }} class={`shrink-0 ${T.base} ${sel() ? "font-medium" : ""}`}>{r().file!.name}</Text>
                              <Text style={{ numberOfLines: 1 }} class={`${T.mono} text-muted-foreground min-w-0 shrink`}>{r().file!.dir || "./"}</Text>
                              <View class="flex-1" />
                              <Text style={UI_FONT} class={T.meta}>{r().help}</Text>
                            </If>}>
                              <If when={c().kind === "model"}>
                                <View class="w-4 shrink-0"><If when={!!r().favorite}><Text class={`${TS.base} text-popover-foreground`} testID={`completion-star-${r().key}`}>★</Text></If></View>
                              </If>
                              <Text style={{ numberOfLines: 1, ...UI_FONT }} class={`flex-1 min-w-0 ${T.base} ${c().kind === "agent" ? agentColor(r().key) : "text-popover-foreground"}`}>{r().value}</Text>
                              <If when={!!r().help}><Text style={{ numberOfLines: 1, ...UI_FONT }} class={`${T.secondary} text-muted-foreground`}>{r().help}</Text></If>
                              <If when={!!r().hint}><Text style={UI_FONT} class={T.meta}>{r().hint ?? ""}</Text></If>
                            </If>
                          </Button>
                        );
                      }}
                    </Each>
                    <If when={picker() && !!chosen()?.detail?.length}>
                      <View class="gap-0.5 px-2.5 pt-1.5" testID="completion-detail">
                        <Each of={chosen()?.detail ?? []} key={(line) => line}>
                          {(line) => <Text style={{ numberOfLines: 1, ...UI_FONT }} class={`${TS.base} text-muted-foreground tabular-nums`}>{line()}</Text>}
                        </Each>
                      </View>
                    </If>
                    <View class="flex-row items-center gap-3.5 h-[30px] pt-1 px-2.5 mt-1 border-t border-border">
                      <Text class={T.meta}><Text class="text-foreground-secondary font-medium">↑↓</Text> move</Text>
                      <Text class={T.meta}><Text class="text-foreground-secondary font-medium">{files() || picker() ? "tab/enter" : "tab"}</Text> accept</Text>
                      <If when={picker() && c().kind === "model"}>
                        <Text class={T.meta} testID="completion-favorite-hint"><Text class="text-foreground-secondary font-medium">ctrl+f</Text> favorite</Text>
                      </If>
                      <Text class={T.meta}><Text class="text-foreground-secondary font-medium">esc</Text> close</Text>
                      <View class="flex-1" />
                      <Text class={T.meta}>{`${total() ? at() + 1 : 0} of ${c().rows.length}`}</Text>
                    </View>
                  </View>
                </View>
              );
            }}
          </If>
          <View class={`w-full ${qMode() ? "bg-raised rounded-b-(--radius-card) border-x border-b border-border px-3.5 pt-2 pb-2" : phone ? `bg-phone-card rounded-(--radius-card) border ${focused() ? "border-border-strong" : "border-border"} px-3.5 pt-2.5 pb-1.5` : `bg-phone-card rounded-(--radius-card) border ${focused() || open() ? "border-border-strong" : "border-border"} px-5 pt-4 pb-2.5`}`} style={phone ? undefined : { boxShadow: "0 1px 2px rgb(0 0 0 / 0.08)" }} testID="composer-surface">
          <If when={qMode()}><StatusRail color={dq()?.questions.some((x) => x.multiple) ? "bg-multi" : "bg-primary"} join="top" testID="question-dock-rail" /></If>
          <RetryNotices />
          <View class="h-0" testID="composer-top-padding" />
          <View class={`w-full flex-row ${phone ? "items-center gap-3" : "items-end gap-3"}`} testID="composer-input-row">
          <View class="flex-1 min-w-0 relative">
          <If when={inlineDictation()}>
            <View class="w-full min-w-0 overflow-hidden" style={{ pointerEvents: "none" }} accessible={false} testID="dictation-preview">
              <Scroll ref={(n: any) => { previewRef = n; }} class="w-full" style={{ maxHeight: 220 }} testID="dictation-preview-scroll">
                <View testID="dictation-preview-text" onLayout={followPreview} class="w-full min-w-0">
                  {previewLines().map(({ typed, spoken }, i) => <Text testID={`dictation-preview-line-${i}`} style={{ lineHeight: COMPOSER_LINE_HEIGHT }} class={`w-full min-w-0 ${COMPOSER_TEXT} text-foreground`}>{typed || (!spoken ? "\u00a0" : "")}<Text class={`${COMPOSER_TEXT} text-muted-foreground`}>{spoken}</Text></Text>)}
                </View>
              </Scroll>
            </View>
          </If>
          <Input
            onPaste={(e) => {
              const files = (e.files ?? []).filter((f) => f.type.startsWith("image/"));
              if (files.length) { void pasteImages(files); return; }
              pasteText(e.text ?? "");
            }}
            pasteBehavior="report"
            ref={(n: any) => (ref = n)} multiline autoComplete="off" value={shown()} testID="composer-input" accessibilityLabel={qMode() ? "Add context to the answer" : "Message"}
            scrollbar={{ mode: "always", vertical: { class: "absolute inset-y-0 right-0 w-1", thumbClass: "rounded-full bg-scrollbar hover:bg-muted-foreground" } }}
            placeholder={dictationPhase() === "recording" ? "Listening…" : dictationPhase() === "stopping" ? "Finalizing…" : ses()?.handing_off ? COMPACTING_LOCK : qMode() ? (qItem()?.options.length ? "Add context…" : "Type your answer…") : reason() ?? (centre() === "new_session" || !ses() ? "Message to start a new session" : phone ? (phoneApproval() ? "Or tell it what to do instead…" : busy() ? "Steer or queue…" : "Message") : busy() ? "Type a message… Enter steer · Tab queue · Alt+Enter interrupt" : "Type a message…")}
            readonly={!live() || !!ses()?.handing_off || (qMode() ? !qItem() || submitted().has(dq()!.id) : questionPending())}
            submitBehavior={phone ? "newline" : "submit"} onSubmit={() => {
              if (suppressSubmitOnce) { suppressSubmitOnce = false; return; }
              // Enter on an inline catalog list accepts the highlighted row (the phone inserts a newline otherwise).
              if (inlinePicker()) {
                const c = active();
                const row = c?.rows[Math.min(selected(), Math.max(0, (c.rows.length ?? 1) - 1))];
                if (row) accept(row);
                return;
              }
              if (dictationPhase() !== "idle") {
                void send();
                return;
              }
              // The question's line: Enter is the card's Enter (next, or send). The phone's locked composer ignores it.
              if (qMode()) { const q = dq(); if (q) confirmQuestion(q); return; }
              if (questionPending()) return;
              // A standalone `/command` runs the highlighted one, as if typed and sent (the TUI does the same).
              const c = open() ? active() : null;
              const t = text();
              if (c?.kind === "file") {
                const row = c.rows[Math.min(selected(), c.rows.length - 1)];
                if (row) accept(row);
                return;
              }
              if (c && c.kind === "slash" && !/\s/.test(t)) {
                const row = c.rows[Math.min(selected(), c.rows.length - 1)];
                if (row && runSlashCommand(row.value)) {
                  draft.update((d) => ({ ...d, [key()]: "" }));
                  prunePastes(key(), "");
                  selected.set(0);
                  return;
                }
              }
              void send();
            }}
            onKeyDown={(e) => {
              spaceHold.down({ key: e.key, repeat: e.repeat, modifiers: { shift: e.modifiers.shift, ctrl: e.modifiers.control, alt: e.modifiers.alt, meta: e.modifiers.platform } });
              if (!shouldStopOnKeyDown(e)) return;
              const k = String(e.key).toLowerCase();
              if (k === "enter" || k === "return") suppressSubmitOnce = true;
              if (dictationPhase() === "stopping") return;
              const c = caret();
              const len = text().length;
              const willEdit = !e.modifiers.control && !e.modifiers.alt && !e.modifiers.platform && (
                e.key.length === 1 ||
                (k === "backspace" && (c.start !== c.end || c.start > 0)) ||
                (k === "delete" && (c.start !== c.end || c.end < len))
              );
              if (!willEdit) stopAndKeepComposerDictation(key());
            }}
            onKeyUp={(e) => {
              spaceHold.up(e);
              const k = String(e.key).toLowerCase();
              if (k === "enter" || k === "return") suppressSubmitOnce = false;
            }}
            onChange={({ value: t }) => {
              // An own inline list filters from what was typed (onKeyPress updates its query), but the
              // draft keeps the text it had when the list opened: put it straight back after every edit.
              if (inlinePicker()?.mode === "own") {
                const base = inlinePicker()!.base;
                if (t !== base) {
                  draft.update((d) => ({ ...d, [key()]: base }));
                  caret.set({ start: base.length, end: base.length });
                  try { ref?.setSelection(base.length, base.length); } catch { /* the platform keeps the caret */ }
                }
                return;
              }
              if (qMode()) { const q = dq(), qq = qItem(); if (q && qq) answers.update((all) => ({ ...all, [`${q.id}:${qq.id}`]: { selected: all[`${q.id}:${qq.id}`]?.selected ?? [], text: t } })); return; }
              if (questionPending()) return;
              const target = key();
              const before = text();
              const kept = takeOverDictation(target, before, t);
              const next = kept?.text ?? t;
              editPastes(target, before, next);
              selected.set(0); draft.update((d) => ({ ...d, [target]: next }));
              if (kept) placeCaret(kept.cursor);
            }}
            onFocus={() => { focused.set(true); composerFocused.set(true); flowStage.set(null); flowProject.set(null); if (qMode()) { questionFieldFocused.set(true); questionLine.set(!!qItem()?.options.length); } }} onBlur={() => { spaceHold.blur(); focused.set(false); composerFocused.set(false); questionFieldFocused.set(false); questionLine.set(false); }}
            onSelectionChange={({ start, end }) => caret.set({ start, end })}
            onKeyPress={(e: { key: string; modifiers?: { control?: boolean; alt?: boolean; platform?: boolean; meta?: boolean } }) => {
              const lower = String(e.key).toLowerCase();
              // An own inline list filters from the keys themselves: the draft is put back in onChange,
              // so it has no text for Backspace to edit and the query has to be edited here.
              const p = inlinePicker();
              if (p?.mode === "own") {
                // Esc is the global escape chain's: it closes the inline overlay without touching the draft.
                if (lower === "escape") return;
                const mod = e.modifiers ?? {};
                if (lower === "backspace") { inlinePicker.set({ ...p, query: p.query.slice(0, -1) }); return; }
                if (String(e.key).length === 1 && !mod.control && !mod.alt && !mod.platform && !mod.meta) {
                  inlinePicker.set({ ...p, query: p.query + e.key });
                }
                return;
              }
              if (lower !== "escape") return;
              if (dictationPhase() !== "idle") {
                if (!stopAndKeepComposerDictation(key())) cancelDictation();
                return;
              }
              const c = completion();
              if (open() && c) dismissed.set(c.kind === "file" ? `@${c.query}` : c.prefix);
            }}
            onContentSizeChange={(s) => h.set(Math.min(220, Math.max(22, Math.ceil(s.size?.height ?? (s as any).height ?? 22))))}
            style={inlineDictation() ? { opacity: 0, lineHeight: COMPOSER_LINE_HEIGHT } : { height: h(), lineHeight: COMPOSER_LINE_HEIGHT }}
            class={`w-full min-w-0 pl-0 pr-3 py-0 ${COMPOSER_TEXT} text-foreground placeholder:text-muted-foreground ${inlineDictation() ? "absolute inset-0" : ""}`}
          />
          </View>
          </View>
          <View class={qMode() ? "h-1" : phone ? "h-0.5" : "h-2.5"} />
          <View class={`flex-row items-center gap-1 min-w-0 ${phone ? "min-h-10" : "h-7"}`} testID={phone ? "phone-composer-meta" : undefined}>
            {selectors()}
            <If when={!!usageLabel() && !phone}><View tooltip={<Tooltip delay={200}><View class="rounded-(--radius) bg-popover px-2 py-1" testID="composer-usage-tip">{usageLines().map((line, i) => <Text class={`${TS.base} ${i === 0 ? "text-popover-foreground" : "text-muted-foreground"}`}>{line}</Text>)}</View></Tooltip>} class="shrink-0 flex-row items-center gap-1 px-1.5" testID="composer-meter"><Text style={{ numberOfLines: 1 }} class={`${TS.base} tabular-nums text-muted-foreground`} testID="composer-usage">{usageLabel()}</Text></View></If>
            <If when={!qMode() || phone}>{actions()}</If>
          </View>
          </View>
        </View>
        <If when={!phone}>
          <LocationStrip working={working()} />
          <ActivityBar inset busy={busy()} fraction={usage()?.pct == null ? 0 : meterPct() / 100} slot={agentSlot(agent())} />
        </If>
    </TimelineColumn>
    </View>
    </View>
  );
}

/** Live transcript previews stay visibly pending; only a final result is inserted into the draft. */
function DictationStatus() {
  const phase = () => dictationPhase();
  const progress = () => voiceDownloadProgress();
  const downloading = () => phase() === "downloading" || progress()?.state === "downloading";
  const reducedMotion = () => !!config()?.values?.ui?.reduced_motion;
  const percent = () => {
    const p = progress();
    if (reducedMotion()) return 32;
    if (!p?.bytes_total) return 14;
    return Math.max(4, Math.min(100, ((p.bytes_done ?? 0) / p.bytes_total) * 100));
  };
  const visible = () => downloading() || phase() === "checking" || phase() === "requesting" || phase() === "consent";
  return (
    <If when={visible()}>
      <View class="gap-2 pb-2" testID="dictation-status" accessibilityLabel="Dictation status">
        <If when={downloading()}>
          <View class="gap-1.5 rounded-(--radius) bg-muted px-3 py-2" testID="dictation-download-progress">
            <View class="flex-row items-center gap-2">
              <Status kind="running" />
              <Text class={`flex-1 ${T.secondary}`}>Downloading speech recognition model…</Text>
              <If when={!!progress()?.bytes_total}>
                <Text class={T.meta}>{`${formatBytes(progress()?.bytes_done ?? 0)} / ${formatBytes(progress()!.bytes_total!)}`}</Text>
              </If>
            </View>
            <View class="h-1 overflow-hidden rounded-full bg-border">
              <View class="h-full rounded-full bg-primary" style={{ width: `${percent()}%` }} />
            </View>
          </View>
        </If>
        <If when={phase() === "checking"}><Text class={T.meta}>Checking speech recognition availability…</Text></If>
        <If when={phase() === "requesting"}><Text class={T.meta}>Requesting microphone access…</Text></If>
        <If when={phase() === "consent"}><Text class={T.meta}>Speech model download consent is required.</Text></If>
      </View>
    </If>
  );
}

/** A dollar amount: cents normally, more digits for the sub-cent costs of small sessions. */
function money(usd: number): string { return usd >= 0.01 || usd === 0 ? `$${usd.toFixed(2)}` : `$${usd.toFixed(4)}`; }
/** Compact counts for the context meter and working row. */
function compact(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
  if (n >= 10_000) return `${Math.round(n / 1000)}K`;
  if (n >= 1000) return `${(n / 1000).toFixed(1).replace(/\.0$/, "")}K`;
  return String(n);
}
const EFFORT_SHORT: Record<string, string> = { minimal: "min", low: "low", medium: "med", high: "hi", xhigh: "xhi", max: "max", none: "off", default: "def" };
/** The phone's 2-3 character effort label. */
export function effortShort(effort: string): string { return EFFORT_SHORT[effort] ?? effort.slice(0, 3); }
function capitalize(s: string): string { return s ? `${s[0].toUpperCase()}${s.slice(1)}` : "Build"; }

/** The composer's mic, send and stop controls. */
function RoundButton(p: { icon: "mic" | "arrow-up" | "stop"; label: string; onPress?: () => void; onLongPress?: () => void; disabled?: boolean; filled?: boolean; accent?: boolean; square?: boolean; testID?: string; reason?: string }) {
  const size = isNarrow() ? (phone ? "size-10" : "size-11") : "size-7";
  const phoneSend = phone && p.icon === "arrow-up";
  const micPhone = phone && p.icon === "mic";
  // The phone is neutral (plans/05 5.5): a plain mic, and a send that fills with the text colour only when there is
  // something to send.
  const skin = p.accent ? "bg-primary hover:bg-primary" : micPhone ? "" : p.filled ? "bg-foreground hover:bg-foreground" : p.icon === "arrow-up" || (p.icon === "mic" && !phone) ? (phone ? "bg-phone-control" : "bg-raised hover:bg-accent") : "hover:bg-accent";
  const tint = p.accent ? "tint-on-accent" : micPhone ? "tint-foreground-secondary" : p.filled ? "tint-background" : p.icon === "arrow-up" && phone ? "tint-muted-foreground" : "tint-foreground-secondary";
  const face = p.square ? <View class={`${phone ? "size-3 rounded-[3px]" : "size-2.5 rounded-sm"} bg-background`} /> : <Icon name={p.icon} size={phone ? (micPhone ? 21 : 18) : 16} class={tint} />;
  void phoneSend;
  // The phone keeps a larger hit target around the smaller visual control.
  const visual = phone ? <View class={`items-center justify-center rounded-(--radius) size-8 ${skin}`}>{face}</View> : face;
  const outerSkin = phone ? "" : skin;
  if (p.onLongPress) {
    return (
      <View role="button" focusable onPress={() => { if (!p.disabled) p.onPress?.(); }} onLongPress={() => { if (!p.disabled) p.onLongPress?.(); }}
        accessibilityLabel={p.label} testID={p.testID} class={`items-center justify-center rounded-(--radius) ${size} ${outerSkin} active:bg-row-selected ${FOCUS}`}>{visual}</View>
    );
  }
  return (
    <Button onPress={p.onPress} disabled={p.disabled} accessibilityLabel={p.label} testID={p.testID}
      tooltip={<Text class={`${TS.base} text-popover-foreground bg-popover rounded-(--radius) px-2 py-1`}>{p.reason ? `${p.label}: ${p.reason}` : p.label}</Text>}
      class={`items-center justify-center rounded-(--radius) ${size} ${outerSkin} ${p.icon === "mic" && p.disabled ? "opacity-50" : ""} ${FOCUS}`}>{visual}</Button>
  );
}

/** A selector on the control row, with an optional muted sub-label. */
function Selector(p: { command: string; label: string; labelClass?: string; sub?: string; testID: string; alignStart?: boolean; fixed?: boolean; cap?: number; full?: string; grow?: boolean }) {
  const c = byId.get(p.command);
  const state = () => c ? availability(c) : { ok: false, reason: "Command is unavailable." };
  const disabled = () => !state().ok;
  const reason = () => state().reason;
  return (
    <Button
      onPress={() => void run(p.command)} disabled={disabled()} testID={p.testID}
      accessibilityLabel={`${p.full ?? p.label}${disabled() ? `, unavailable: ${reason()}` : ""}`}
      tooltip={<Text class="text-xs text-popover-foreground bg-popover rounded-(--radius) px-2 py-1">{disabled() ? `${p.label}: ${reason()}` : p.label}</Text>}
      style={p.cap ? { maxWidth: p.cap } : undefined}
      class={`flex-row items-center gap-1.5 ${p.fixed ? "shrink-0" : p.grow ? "min-w-0 flex-1" : "min-w-0 shrink"} ${phone ? "min-h-11" : "h-7"} ${phone ? "" : p.alignStart ? "pl-0 pr-1" : "px-1"} rounded-(--radius) ${phone ? "" : "hover:bg-accent"} disabled:opacity-50 ${FOCUS}`}
    >
      {/* The phone draws a neutral pill (plans/05 5.5) inside the 44 pt target: name and a chevron. */}
      <If when={phone} else={<>
        <Text style={{ numberOfLines: 1 }} class={`min-w-0 shrink ${TS.base} font-medium ${p.labelClass ?? "text-foreground-secondary"}`}>{p.label}</Text>
        <If when={!!p.sub}><Text style={{ numberOfLines: 1 }} class={`min-w-0 shrink-[2] ${TS.base} text-muted-foreground`}>{p.sub!}</Text></If>
      </>}>
        <View class={`flex-row items-center h-8 min-w-0 overflow-hidden rounded-(--radius) bg-phone-control px-2.5 ${p.grow ? "flex-1" : "shrink-0"}`}>
          <Text style={{ numberOfLines: 1, textOverflow: p.grow ? "ellipsis-middle" : "clip" }} class={`min-w-0 ${p.grow ? "shrink flex-1" : "shrink-0"} ${T.secondary} font-medium ${p.labelClass ?? (p.grow ? "text-foreground" : "text-foreground-secondary")}`}>{p.label}</Text>
        </View>
      </If>
    </Button>
  );
}

const AGENT_TEXT: Record<string, string> = {
  amber: "text-agent-amber", blue: "text-agent-blue", violet: "text-agent-violet", green: "text-agent-green",
  teal: "text-agent-teal", rose: "text-agent-rose", sky: "text-agent-sky", gold: "text-agent-gold",
};
const AGENT_TONE: Record<string, string> = {
  amber: "bg-agent-amber text-agent-amber", blue: "bg-agent-blue text-agent-blue", violet: "bg-agent-violet text-agent-violet",
  green: "bg-agent-green text-agent-green", teal: "bg-agent-teal text-agent-teal", rose: "bg-agent-rose text-agent-rose",
  sky: "bg-agent-sky text-agent-sky", gold: "bg-agent-gold text-agent-gold",
};
/**
 * The TUI's activity line (`draw_activity_line`) along the dock's foot, in the agent's colour with a slight
 * glow, here on the text edges rather than across the whole centre. While busy a soft pulse a fifth of the
 * width glides back and forth on a cosine, three seconds a sweep. At rest the line fills to the current
 * context occupancy, matching the TUI.
 */
function ActivityBar(p: { busy: boolean; fraction: number; slot: string; inset?: boolean }) {
  const phase = signal(0.5);
  const reduced = () => !!config()?.values?.ui?.reduced_motion;
  effect(() => {
    if (!p.busy || reduced()) { phase.set(0.5); return; }
    // Use an absolute clock so reactive effect restarts never jump the pulse back to its start.
    const id = setInterval(() => phase.set(activityPhase(Date.now())), 33);
    return () => clearInterval(id);
  });
  const left = () => activityOffsetPercent(phase());
  // This rule is the card's single bottom edge; the pulse is overlaid on that line.
  return <View class={`w-full -mt-1 ${p.inset ? "px-[21px] mb-1.5" : "px-0"}`} testID="composer-bottom-edge">
      <View class="relative w-full h-0.5 bg-card" testID="activity-bar" accessibilityLabel={p.busy ? "Working" : `Context ${Math.round(p.fraction * 100)}% used`}>
        <If when={p.busy}>
          <View class={`absolute top-0 h-0.5 ${AGENT_TEXT[p.slot] ?? ""}`} testID="activity-pulse" style={{ left: `${left()}%`, width: "20%", backgroundImage: "linear-gradient(90deg, transparent, currentColor, transparent)" }} />
        </If>
        <If when={!p.busy && p.fraction > 0}>
          <View class={`absolute top-0 h-0.5 left-0 ${AGENT_TONE[p.slot] ?? AGENT_TONE.blue}`} testID="activity-fill" style={{ width: `${Math.min(100, p.fraction * 100)}%`, boxShadow: [{ x: 0, y: 0, blur: 4 }] }} />
        </If>
      </View>
    </View>;
}

function WorkingRow() {
  const turn = () => { m(); const msgs = model.selected?.messages ?? []; return [...msgs].reverse().find((x) => x.role === "user"); };
  const elapsed = () => {
    tick();
    const u = turn();
    return u ? Math.max(0, Date.now() / 1000 - u.created) : 0;
  };
  effect(() => {
    const id = setInterval(() => tick.set(Date.now()), 1000);
    return () => clearInterval(id);
  });
  return (
    <View class="shrink-0 flex-row items-center gap-2 h-7" testID="working-row">
      <Shimmer text="Working" reduced={!!config()?.values?.ui?.reduced_motion} mono />
      <Text class={T.mono}>{`· ${fmtDuration(elapsed())}`}</Text>
    </View>
  );
}

/** A queued item's one-line label: who queued it when not the user, then its first text line or a paste's marker. */
function pendingLabel(item: any): string {
  const part = item?.parts?.find((p: any) => p.type === "text");
  const text = !part ? "[image]" : part.collapsed === true ? pasteLabel(part.text ?? "") : (part.text ?? "").split("\n")[0];
  const via = originLabel(item?.origin);
  return via ? `${via} · ${text}` : text;
}

function PendingStack() {
  const session = () => viewed();
  const stack = () => { m(); return pendingInputs()[viewed()?.id ?? ""] ?? { inputs: [], held: false }; };
  /** Queued inputs in their own order: the icons' up/down bounds never leave this group. */
  const queueIds = () => (stack()?.inputs ?? []).filter((i: any) => i.mode === "queue").map((i: any) => i.id);
  const perform = async (id: string, action: "edit" | "remove" | "up" | "down") => {
    const s = session(); if (!s) return;
    try {
      if (action === "remove") {
        const item = (stack()?.inputs ?? []).find((i: any) => i.id === id);
        const text = pendingLabel(item);
        const sid = s.id;
        confirmDialog.set({
          title: "Remove pending input",
          body: `Remove the ${item?.mode === "steer" ? "steer" : "queued message"} "${text}"?\n\nThis cannot be undone.`,
          confirm: "Remove", destructive: true,
          run: async () => { await request("DELETE", `/api/session/${sid}/input/${id}`); await loadInputs(sid); },
        });
        return;
      }
      if (action === "edit") {
        if (questionLocked()) { toast("info", "Answer the question above"); return; }
        const k = draftKey();
        if ((draft()[k] ?? "").trim() || (imageDrafts()[k] ?? []).length) { toast("warning", "Clear the draft before restoring a pending input"); return; }
        const result = await request<any>("DELETE", `/api/session/${s.id}/input/${id}`);
        restorePendingParts(k, result.parts ?? result.input?.parts ?? []);
        focusComposer.fn?.();
      } else {
        const ids = queueIds(), at = ids.indexOf(id);
        if (at < 0) return;
        if (action === "up" && at > 0) await request("POST", `/api/session/${s.id}/input/${id}/move`, { body: { before: ids[at - 1] } });
        else if (action === "down" && at < ids.length - 1) await request("POST", `/api/session/${s.id}/input/${ids[at + 1]}/move`, { body: { before: id } });
        else return;
      }
      await loadInputs(s.id);
    } catch (e) { toast("error", e instanceof Error ? e.message : String(e)); }
  };
  effect(() => {
    const s = session();
    const items = stack().inputs;
    const selected = pendingSelection();
    if (selected && (selected.session !== s?.id || !items.some((item) => item.id === selected.id))) pendingSelection.set(null);
  });
  effect(() => {
    const s = session();
    const items = stack().inputs;
    const selection = pendingSelection();
    if (!s || !items.length || !focused() || questionLocked() || !live() || term("overlay.open") || term("dialog.open")) return;
    const at = selection?.session === s.id ? items.findIndex((item) => item.id === selection.id) : -1;
    const choose = (index: number) => pendingSelection.set(index < 0 || index >= items.length ? null : { session: s.id, id: items[index].id });
    if (at < 0) {
      const k = draftKey();
      if ((draft()[k] ?? "").length || (imageDrafts()[k] ?? []).length) return;
      return bindOpenKeys({ up: () => choose(items.length - 1) });
    }
    const item = items[at];
    const move = async (direction: -1 | 1) => {
      const other = items[at + direction]; if (!other) return;
      try {
        const id = direction < 0 ? item.id : other.id;
        const before = direction < 0 ? other.id : item.id;
        await request("POST", `/api/session/${s.id}/input/${id}/move`, { body: { before } });
        await loadInputs(s.id);
      } catch (e) { toast("error", e instanceof Error ? e.message : String(e)); }
    };
    const steer = async () => {
      if (item.mode !== "queue") return;
      try { await request("PATCH", `/api/session/${s.id}/input/${item.id}`, { body: { mode: "steer" } }); await loadInputs(s.id); }
      catch (e) { toast("error", e instanceof Error ? e.message : String(e)); }
    };
    const next = async () => {
      if (!stack().held) return;
      try { await request("POST", `/api/session/${s.id}/input/next`, { body: {} }); await loadInputs(s.id); }
      catch (e) { toast("error", e instanceof Error ? e.message : String(e)); }
    };
    return bindOpenKeys({
      up: () => choose(Math.max(0, at - 1)), down: () => choose(at + 1), escape: () => choose(-1),
      enter: () => { choose(-1); void perform(item.id, "edit"); },
      backspace: () => { choose(-1); void perform(item.id, "remove"); },
      "shift+up": () => void move(-1), "shift+down": () => void move(1),
      s: () => void steer(), n: () => void next(),
    });
  });
  // Quiet ghost actions: icons that appear on hover (and on focus) on a pointer, always shown below the
  // text on touch and on a narrow window. Only queued rows carry actions.
  const always = () => touch || isNarrow();
  const reveal = () => always() ? "" : "opacity-0 group-hover/pend:opacity-100 group-focus-within/pend:opacity-100 focus-visible:opacity-100";
  // Where there is no hover a tap on the row opens its actions, one row at a time.
  const opened = signal<string | null>(null);
  const PendingActions = (q: { i: () => { id: string } }) => {
    const ids = () => queueIds();
    const at = () => ids().indexOf(q.i().id);
    return <>
      <IconButton icon="pencil" label="Edit" testID={`pending-edit-${q.i().id}`} onPress={() => void perform(q.i().id, "edit")} />
      <IconButton icon="arrow-up" label="Move up" testID={`pending-up-${q.i().id}`} disabled={at() <= 0} onPress={() => void perform(q.i().id, "up")} />
      <IconButton icon="arrow-down" label="Move down" testID={`pending-down-${q.i().id}`} disabled={at() < 0 || at() >= ids().length - 1} onPress={() => void perform(q.i().id, "down")} />
      <IconButton icon="x" label="Remove" testID={`pending-remove-${q.i().id}`} onPress={() => void perform(q.i().id, "remove")} />
    </>;
  };
  return <View><If when={stack().inputs.length > 0}><View class="mb-3 rounded-(--radius-card) border border-border bg-card px-2 py-1" testID="pending-inputs">
    <If when={stack().held}><View class="flex-row items-center justify-end min-h-6 -mr-3"><Btn label="Send next" kind="ghost" testID="pending-send-next" disabled={questionLocked() || !live()} onPress={() => { const s = session(); if (s && live() && !questionLocked()) void request("POST", `/api/session/${s.id}/input/next`, { body: {} }).then(() => loadInputs(s.id)).catch((e) => toast("error", String(e))); }} /></View></If>
    <Each of={stack().inputs} key={(i) => i.id}>{(i) => <View class="group/pend relative" testID={`pending-${i().id}`}>
      <If when={i().mode === "queue"} else={<View class="flex-row items-center gap-2 min-h-8 rounded-(--radius) px-0">
        <Text class={`w-5 shrink-0 ${TS.base} text-foreground`}>S</Text>
        <Text style={{ numberOfLines: 1 }} class={`flex-1 min-w-0 ${pendingSelection()?.id === i().id ? T.body : T.sec} group-hover/pend:text-foreground`}>{`${pendingLabel(i())}${stack().held ? " held" : ""}${pendingSelection()?.id === i().id ? `  ${stack().held ? "n send next · " : ""}enter edit · backspace remove · shift+↑/↓ move` : ""}`}</Text>
      </View>}>
        <Button disabled={!always()} onPress={() => opened.set(opened() === i().id ? null : i().id)} selected={opened() === i().id}
          accessibilityLabel={`Queued: ${pendingLabel(i())}`}
          class={`flex-row items-center gap-2 min-h-8 rounded-(--radius) ${always() ? "" : "pr-36"} ${FOCUS}`}>
          <Text class={`w-5 shrink-0 ${TS.base} text-foreground`}>Q</Text>
          <Text style={{ numberOfLines: 1 }} class={`flex-1 min-w-0 ${pendingSelection()?.id === i().id ? T.body : T.sec} group-hover/pend:text-foreground`}>{`${pendingLabel(i())}${stack().held ? " held" : ""}${pendingSelection()?.id === i().id ? `  ${stack().held ? "n send next · " : ""}enter edit · backspace remove · s steer · shift+↑/↓ move` : ""}`}</Text>
        </Button>
        <If when={always()} else={<View class={`absolute right-0 top-0 bottom-0 flex-row items-center gap-0.5 pl-2 group-hover/pend:bg-sidebar ${pendingSelection()?.id === i().id ? "" : reveal()}`}><PendingActions i={i} /></View>}>
          <If when={opened() === i().id}><View class="flex-row items-center justify-end gap-0.5"><PendingActions i={i} /></View></If>
        </If>
      </If>
    </View>}</Each>
  </View></If></View>;
}

let resourcesTimer: ReturnType<typeof setInterval> | undefined;

/** The location strip shows the path, branch, live kernel/shell counts and linked-worktree icon. */
function LocationStrip(p: { working: boolean }) {
  // The row's measured width decides how much path fits; a fixed character count overflows a
  // narrow column and truncates needlessly in a wide one.
  const stripWidth = signal(0);
  const worktreeHover = signal(false);
  const project = () => { m(); const id = currentProject(); return id ? model.projects.get(id) ?? null : null; };
  effect(() => { bashJobs(); if (terminalAvailable && currentProject()) { void refreshTerminals(); } });
  // The agent's running bash jobs; user terminals are counted by their own button.
  const runningShells = () => viewResources().jobs.filter(j => j.status === "running").length;
  const session = () => { m(); return viewed(); };
  const directory = () => session()?.directory ?? project()?.path ?? "";
  const selectedTree = () => { m(); return currentWorktree(); };
  const branch = () => selectedTree()?.branch as string | undefined;
  const linked = () => selectedTree()?.main === false;
  const path = () => {
    const dir = directory();
    const stateHome = info()?.home ?? "";
    const home = userHome() || (/\/\.nexus(10)?$/.test(stateHome) ? stateHome.replace(/\/\.nexus(10)?$/, "") : "");
    return pathTail(shortPath(dir, home), pathLimit());
  };
  const pathLimit = () => {
    const w = stripWidth();
    if (!w) return isNarrow() ? 24 : 54;
    const c = resourceCounts();
    const chip = (c.kernels ? 70 : 0) + (runningShells() ? 70 : 0) + (c.tabs ? 70 : 0) + (terminalItems().length ? 140 : 0);
    const unit = 9.6;
    const reserved = 16 + (branch() ? (Array.from(branch()!).length + 3) * unit : 0) + (linked() ? 16 : 0);
    return Math.max(0, Math.floor(((w - chip) / 2 - reserved) / unit));
  };
  // A kernel appears while a code cell runs, and a shell finishes between turns:
  // refresh while the tree is busy or this list is open.
  effect(() => {
    const watch = session()?.status === "busy" || resourcesOpen();
    if (watch && resourcesTimer === undefined) {
      resourcesTimer = setInterval(() => { if (connection().kind === "live") void loadResources(); }, 2000);
    } else if (!watch && resourcesTimer !== undefined) {
      clearInterval(resourcesTimer);
      resourcesTimer = undefined;
    }
  });
  const directoryAvailability = () => {
    const c = byId.get("session.change_directory");
    return c ? availability(c) : { ok: false, reason: "Directory changes are not available in NSH." };
  };
  const worktreeAvailability = () => {
    const c = byId.get("session.worktrees");
    return c ? availability(c) : { ok: false, reason: "Worktree controls are not available in NSH." };
  };
  const tooltip = (text: string) => <Text class="text-xs text-popover-foreground bg-popover rounded-(--radius) px-2 py-1">{text}</Text>;
  const openResources = (kind: "kernels" | "shells" | "browser") => {
    resourcesKind.set(kind);
    resourcesOpen.set(true);
    void loadResources();
  };
  return (
    <If when={phone ? p.working : true}>
      <View class={`w-full flex-row items-center gap-2 min-w-0 ${phone ? "min-h-6 pt-1" : "h-[34px] pt-0"} pb-1.5 ${phone ? "" : "px-[21px]"}`} testID="location-strip"
        onLayout={(b: any) => stripWidth.set(b.bounds?.size?.width ?? b.size?.width ?? 0)}>
        {/* A phone keeps only the working status here: directory, branch, kernel and shell are desktop surfaces. */}
        <View class={phone ? "size-0 overflow-hidden" : "flex-1 w-0 min-w-0 overflow-hidden flex-row items-center gap-2"} accessible={!phone}>
          <If when={!!session()}>
            <Button
              disabled={!directoryAvailability().ok} onPress={() => void run("session.change_directory")} testID="location-directory"
              accessibilityLabel={`Directory ${directory()}${directoryAvailability().ok ? "" : `, unavailable: ${directoryAvailability().reason ?? ""}`}`}
              tooltip={tooltip(directoryAvailability().reason ?? "Change session directory")}
              class={`min-w-0 shrink rounded-(--radius) ${FOCUS}`}
            ><Text style={{ numberOfLines: 1 }} class="font-mono text-[12px] leading-4 text-muted-foreground min-w-0">{path()}</Text></Button>
          </If>
          <If when={!session()}><Text testID="location-directory" style={{ numberOfLines: 1 }} class="min-w-0 shrink font-mono text-[12px] leading-4 text-muted-foreground">{directory() ? path() : "No project selected"}</Text></If>
          <If when={!!branch()}>
            <If when={!!session()} else={<Text testID="location-branch" style={{ numberOfLines: 1 }} class="font-mono text-[12px] leading-4 text-muted-foreground min-w-0 shrink">{`⌥ ${branch()!}`}</Text>}>
              <Button
                disabled={!worktreeAvailability().ok} onPress={() => void run("session.worktrees")} testID="location-branch"
                accessibilityLabel={`Branch ${branch()}${worktreeAvailability().ok ? "" : `, unavailable: ${worktreeAvailability().reason ?? ""}`}`}
                tooltip={tooltip(worktreeAvailability().reason ?? "Worktree controls")}
                class={`min-w-0 shrink rounded-(--radius) ${FOCUS}`}
              ><Text style={{ numberOfLines: 1 }} class="font-mono text-[12px] leading-4 text-muted-foreground">{`⌥ ${branch()!}`}</Text></Button>
            </If>
          </If>
          <If when={linked()}>
            <View onMouseEnter={() => worktreeHover.set(true)} onMouseLeave={() => worktreeHover.set(false)}>
              <Button onPress={() => void run("session.worktree_info")} testID="location-worktree" accessibilityLabel="Worktree session, open details"
                tooltip={tooltip("Worktree session")} class={`rounded-(--radius) px-1 min-h-6 items-center justify-center hover:bg-secondary ${FOCUS}`}>
                <Icon name="worktree" size={14} class={worktreeHover() ? "tint-primary" : "tint-muted-foreground"} />
              </Button>
            </View>
          </If>
        </View>
        <View class="shrink-0 flex-row items-center gap-2" testID="location-indicators">
        <If when={resourceCounts().kernels > 0 && !phone}>
          <Button onPress={() => openResources("kernels")} accessibilityLabel="kernel" testID="location-resources"
            class={`rounded-(--radius) bg-muted px-2 min-h-6 justify-center hover:bg-secondary ${FOCUS}`}>
            <Text style={{ numberOfLines: 1 }} class="font-mono text-xs leading-4 text-foreground-secondary">kernel</Text>
          </Button>
        </If>
        <If when={runningShells() > 0 && !phone}><Button onPress={() => openResources("shells")} accessibilityLabel={`${runningShells()} shell`} testID="location-background-shell" class={`rounded-(--radius) bg-muted px-2 min-h-6 justify-center hover:bg-secondary ${FOCUS}`}><Text class="font-mono text-xs leading-4 text-foreground-secondary tabular-nums">{`${runningShells()} shell`}</Text></Button></If>
        <If when={resourceCounts().tabs > 0 && !phone}><Button onPress={() => openResources("browser")} accessibilityLabel={`${resourceCounts().tabs} ${resourceCounts().tabs === 1 ? "tab" : "tabs"}`} testID="location-browser-tabs" class={`rounded-(--radius) bg-muted px-2 min-h-6 justify-center hover:bg-secondary ${FOCUS}`}><Text class="font-mono text-xs leading-4 text-foreground-secondary tabular-nums">{`${resourceCounts().tabs} ${resourceCounts().tabs === 1 ? "tab" : "tabs"}`}</Text></Button></If>
        <If when={terminalAvailable && terminalItems().length > 0 && !phone}><Button onPress={() => void openTerminalTab()} selected={terminalOpen()} accessibilityLabel={`${terminalItems().length} terminal shell`} testID="location-shell" class={`rounded-(--radius) bg-muted px-2 min-h-6 justify-center hover:bg-secondary ${FOCUS}`}><Text class="font-mono text-xs leading-4 text-foreground-secondary tabular-nums">{`${terminalItems().length} terminal shell`}</Text></Button></If>
        </View>
        <View class={`flex-1 min-w-0 flex-row items-center overflow-hidden ${phone ? "justify-start pl-1" : "w-0 justify-end"}`}><If when={p.working}><WorkingRow /></If></View>
      </View>
    </If>
  );
}

// --- waiting card -----------------------------------------------------------------------------
const answers = signal<Record<string, { selected: string[]; text: string }>>({});
const busyWait = signal(false);
const waitError = signal<string | null>(null);
/** Questions whose POST returned: a late stream event must not allow a duplicate submit. */
const submitted = signal<Set<string>>(new Set());
const submitting = new Set<string>();
/** The page of one `ask` request: 0..questions.length-1, then the review page. */
const askPages = signal<Record<string, number>>({});
const askPageOf = (id: string) => askPages()[id] ?? 0;
const setAskPage = (id: string, page: number) => askPages.update((all) => ({ ...all, [id]: page }));
const blankAnswer = () => ({ selected: [] as string[], text: "" });

/** `session` also grants the same call for the rest of the session (allow only); `note` goes to the model with a refusal (deny only). */
export async function reply(a: Approval, allow: boolean, extra: { session?: boolean; note?: string } = {}) {
  busyWait.set(true); waitError.set(null);
  const body: Record<string, unknown> = { reply: allow ? "allow" : "deny" };
  if (allow && extra.session) body.scope = "session";
  if (!allow && extra.note) body.note = extra.note;
  try { await request("POST", `/api/session/${a.session_id}/permission/${a.id}`, { body, key: newKey() }); }
  catch (e) { waitError.set(e instanceof ApiError ? e.message : String(e)); }
  busyWait.set(false);
}
/** The phone's Deny: the composer's text, when there is some, goes with it as the note (plans/05 5.5). */
export function denyFromComposer(a: Approval) {
  const k = draftKey();
  const note = (draft()[k] ?? "").trim();
  if (note) draft.update((d) => ({ ...d, [k]: "" }));
  void reply(a, false, note ? { note } : {});
}
/** The approval the phone's composer answers: its text is "what to do instead", and sending it denies (plans/05 5.5). */
export function phoneApproval(): Approval | undefined {
  if (!phone) return undefined;
  m();
  const l = waitItems();
  if (!l.length) return undefined;
  const w = l[waitIndex() % l.length];
  return w.kind === "approval" ? model.approvals.get(w.id) : undefined;
}
/** The note is the composer's text, as an answer to a question is. */
function denyWithNote(a: Approval) {
  const k = draftKey();
  const note = (draft()[k] ?? "").trim();
  if (!note) { waitError.set("Type the note in the composer, then choose Deny with a note"); return; }
  draft.update((d) => ({ ...d, [k]: "" }));
  void reply(a, false, { note });
}
/** The question in view on desktop, where it takes the composer's slot and its input is the "add context" line (plan 47). The phone keeps its card. */
function dockedQuestion(): Question | null {
  m();
  if (phone) return null;
  const list = waitItems();
  const w = list.length ? list[waitIndex() % list.length] : null;
  return w?.kind === "question" ? model.questions.get(w.id) ?? null : null;
}

/** One choice: a multi-select toggles; a single choice is the answer. A click, digit or (desktop)
 *  Space on a single choice goes on (a lone question sends, another page moves on); Space on a
 *  multi-select only ticks. */
function chooseAnswer(q: Question, qq: QuestionItem, option: string, advance = true) {
  const id = `${q.id}:${qq.id}`;
  waitError.set(null);
  if (qq.multiple) {
    answers.update((all) => {
      const a = all[id] ?? { selected: [], text: "" };
      return { ...all, [id]: { ...a, selected: a.selected.includes(option) ? a.selected.filter((x) => x !== option) : [...a.selected, option] } };
    });
    return;
  }
  const answer = { selected: [option], text: answers()[id]?.text ?? "" };
  answers.update((all) => ({ ...all, [id]: answer }));
  if (!advance) return;
  if (q.questions.length === 1) void submitQuestion(q, { itemId: qq.id, answer });
  else confirmQuestion(q);
}

/** Move the highlight: a single choice's answer follows it (a radio group), while a multi-select
 *  only moves and ticks with Space or Enter. */
function highlightAnswer(q: Question, qq: QuestionItem, i: number) {
  const option = qq.options[Math.min(Math.max(0, i), qq.options.length - 1)];
  if (!option) return;
  waitError.set(null);
  choice.set(Math.min(Math.max(0, i), qq.options.length - 1));
  if (qq.multiple) return;
  const id = `${q.id}:${qq.id}`;
  answers.update((all) => ({ ...all, [id]: { selected: [option.id], text: all[id]?.text ?? "" } }));
}

/** How the review shows one answer: selected labels in order, then the quoted free text. */
function answerLabel(qq: QuestionItem, a: { selected: string[]; text: string }): string {
  const parts = (qq.options ?? []).filter((o) => a.selected.includes(o.id)).map((o) => o.label);
  const text = (a.text ?? "").trim();
  if (text) parts.push(parts.length ? `"${text}"` : text);
  return parts.join(", ");
}

/** Why a page's answer is not ready to send, if it is not (the TUI's checks and wording). */
function answerProblem(qq: QuestionItem, a: { selected: string[]; text: string }): string | null {
  const selected = (qq.options ?? []).filter((o) => a.selected.includes(o.id)).length;
  const text = (a.text ?? "").trim().length > 0;
  if (!qq.options.length) return text ? null : "Type your answer in the question card";
  if (qq.multiple) return selected || text ? null : "Pick at least one option (space or enter), or type an answer";
  if (selected > 1) return "This question takes one option";
  return selected || text ? null : "Pick an option or type an answer";
}

/**
 * Enter on a question page, as in the TUI: a single choice with nothing picked and no text takes the
 * highlighted option; then a lone question sends, another page locks its answer and moves on, and
 * the review sends every page.
 */
function confirmQuestion(q: Question) {
  if (submitted().has(q.id)) return;
  const total = q.questions.length;
  const page = Math.min(askPageOf(q.id), total);
  if (total > 1 && page >= total) { submitAllQuestions(q); return; }
  const qq = q.questions[page];
  const id = `${q.id}:${qq.id}`;
  const a = answers()[id] ?? blankAnswer();
  if (!qq.multiple && !a.selected.length && !a.text.trim() && qq.options.length) {
    const o = qq.options[Math.min(choice(), qq.options.length - 1)];
    answers.update((all) => ({ ...all, [id]: { ...a, selected: [o.id] } }));
  }
  // Enter never strands a multi-select on an error: with nothing ticked it
  // ticks the highlighted option, and the next Enter goes on.
  if (qq.multiple && !a.selected.length && !a.text.trim() && qq.options.length) {
    chooseAnswer(q, qq, qq.options[Math.min(choice(), qq.options.length - 1)].id, false);
    waitError.set(null);
    return;
  }
  if (total === 1) { submitAllQuestions(q); return; }
  const problem = answerProblem(qq, answers()[id] ?? blankAnswer());
  if (problem) { waitError.set(problem); return; }
  waitError.set(null);
  setAskPage(q.id, page + 1);
}
/** The question's free-text field has focus: Enter is its own submit. */
const questionFieldFocused = signal(false);

/** Send every page, first showing the first one that is not ready. */
function submitAllQuestions(q: Question) {
  for (const [i, qq] of q.questions.entries()) {
    const problem = answerProblem(qq, answers()[`${q.id}:${qq.id}`] ?? blankAnswer());
    if (problem) {
      if (q.questions.length > 1) setAskPage(q.id, i);
      waitError.set(problem);
      return;
    }
  }
  void submitQuestion(q);
}

async function submitQuestion(q: Question, override?: { itemId: string; answer: { selected: string[]; text: string } }) {
  if (submitting.has(q.id) || submitted().has(q.id)) return;
  const items = q.questions.map((qq) => {
    const a = override && override.itemId === qq.id ? override.answer : answers()[`${q.id}:${qq.id}`] ?? { selected: [], text: "" };
    return { question_id: qq.id, selected: a.selected, text: a.text || null };
  });
  if (q.questions.length === 1 && !items[0].selected.length && !(items[0].text ?? "").trim()) {
    waitError.set("Choose an answer or type one");
    return;
  }
  submitting.add(q.id);
  busyWait.set(true); waitError.set(null);
  try {
    await request("POST", `/api/session/${q.session_id}/question/${q.id}`, { body: { answers: items }, key: newKey() });
    submitted.update((all) => new Set(all).add(q.id));
  } catch (e) {
    // A failed POST keeps the chosen answer and free text for a retry.
    waitError.set(e instanceof ApiError ? e.message : String(e));
  } finally {
    submitting.delete(q.id);
    busyWait.set(false);
  }
}

export function WaitingCard() {
  focusWaiting.fn = () => {};
  const items = () => { m(); return waitItems(); };
  const cur = () => { const l = items(); return l.length ? l[waitIndex() % l.length] : null; };
  // A replied or cancelled question drops its draft and submit guard; other sessions' questions keep theirs.
  effect(() => {
    m();
    const live = new Set(model.questions.keys());
    const all = answers();
    const kept = Object.fromEntries(Object.entries(all).filter(([key]) => live.has(key.slice(0, key.indexOf(":")))));
    if (Object.keys(kept).length !== Object.keys(all).length) answers.set(kept);
    const done = new Set([...submitted()].filter((id) => live.has(id)));
    if (done.size !== submitted().size) submitted.set(done);
    const pages = askPages();
    const keptPages = Object.fromEntries(Object.entries(pages).filter(([id]) => live.has(id)));
    if (Object.keys(keptPages).length !== Object.keys(pages).length) askPages.set(keptPages);
  });
  return (
    <TimelineColumn class="items-center mt-2" testID="waiting-slot">
      <If when={cur()}>{(w) => <WaitBody w={w} count={items().length} />}</If>
    </TimelineColumn>
  );
}

/** When the client first saw each request: `waiting on you · 0:42` counts from here. */
const firstSeen = new Map<string, number>();
const since = (id: string) => { let t = firstSeen.get(id); if (t === undefined) { t = Date.now(); firstSeen.set(id, t); } return t; };
export const clock = (sec: number) => `${Math.floor(sec / 60)}:${String(Math.max(0, Math.floor(sec % 60))).padStart(2, "0")}`;

const WAIT_DIFF_ROWS = 12;
const WAIT_TABLE_ROWS = 6;
/** Rows a parameter value wraps to at most; a longer value ends in `…` (TUI: `WAIT_VALUE_ROWS` in `render.rs`). */
export const WAIT_VALUE_ROWS = 3;
const DIFF_ARGS = { edit: ["patch", "old_string", "new_string", "old", "new", "lines"], patch: ["patch", "old_string", "new_string", "old", "new", "lines"], write: ["content"] } as Record<string, string[]>;

/** Why the approval asks: Core's `reason`, or the `reason` argument when a caller put it there. */
export function approvalReason(a: Approval): string {
  const fromArgs = typeof a.args?.reason === "string" ? a.args.reason : "";
  return (a.reason || fromArgs || "").trim();
}

/** The card's heading: Core's `title` when it supplied one, else the tool's question. */
export function approvalHeading(a: Approval, phone: boolean): string {
  const title = (a.title || "").trim();
  if (title) return title;
  return phone && a.tool === "bash" ? "Run this command?" : `Allow ${a.tool}?`;
}

/** The parameter table (at most six rows; each value stays whole for the card to wrap to `WAIT_VALUE_ROWS`; the diff's own arguments and the reason are left out) and, for edit, write and patch, the diff lines capped at 12 rows. */
export function approvalParts(a: Approval): { table: [string, string][]; diff: ToolDetailLine[]; more: number } {
  const diffAll = DIFF_ARGS[a.tool] ? diffItems(detailOf(a.tool, JSON.stringify(a.args ?? {}), undefined, false)) : [];
  const skip = diffAll.length ? DIFF_ARGS[a.tool] : [];
  const args = a.args && typeof a.args === "object" ? Object.entries(a.args).filter(([k]) => k !== "reason" && !skip.includes(k)).sort(([x], [y]) => (x < y ? -1 : x > y ? 1 : 0)) : []; // sorted like the TUI (serde_json maps)
  const table = args.map(([k, v]): [string, string] => {
    const text = typeof v === "string" ? v : JSON.stringify(v);
    const lines = text.split("\n");
    return [k, lines.length > 1 ? `${lines[0]} …` : lines[0]];
  }).slice(0, WAIT_TABLE_ROWS);
  const cap = diffAll.length > WAIT_DIFF_ROWS ? WAIT_DIFF_ROWS - 1 : diffAll.length;
  const diff = diffAll.slice(0, cap).map((it): ToolDetailLine =>
    it.kind === "hunk" ? { text: it.text, tone: "info" } : it.kind === "add" ? { text: `+${it.text}`, tone: "add" } : it.kind === "del" ? { text: `-${it.text}`, tone: "del" } : { text: ` ${it.text}`, tone: "plain" });
  return { table, diff, more: diffAll.length - cap };
}

function WaitBody(p: { w: () => { kind: "approval" | "question"; id: string; session_id: string }; count: number }) {
  const approval = () => { m(); return model.approvals.get(p.w().id); };
  const question = () => { m(); return model.questions.get(p.w().id); };
  const child = () => { const s = model.sessions.get(p.w().session_id); return s && s.id !== viewed()?.id ? s.title || "child" : ""; };
  const elapsed = () => { tick(); return Math.floor((Date.now() - since(p.w().id)) / 1000); };
  let focusedApproval = "";
  effect(() => {
    const a = approval();
    if (phone || !a || a.id === focusedApproval || term("overlay.open") || term("dialog.open")) return;
    focusedApproval = a.id;
    setTimeout(() => { if (approval()?.id === a.id && !term("overlay.open") && !term("dialog.open")) focusWaiting.fn(); }, 0);
  });
  effect(() => {
    const id = setInterval(() => tick.set(Date.now()), 1000);
    return () => clearInterval(id);
  });
  // The modified keys of the card, bound while it shows. Enter belongs to the focused choice, never a global binding.
  // Only a different wait resets the highlight: `p.w()` re-reads on every model change, and the card remounts while
  // the session's history loads; neither may move the user's highlight back to the first option.
  effect(() => {
    const id = p.w().id;
    if (id === shownWait) return;
    shownWait = id;
    choice.set(0);
    waitError.set(null);
  });
  effect(() => {
    const k = (id: string) => { const key = byId.get(id)?.keys?.nsh; return key ? toKeystroke(key) : null; };
    const map: Record<string, () => void> = {};
    const bind = (id: string, fn: () => void) => { const key = k(id); if (key && /(cmd|ctrl|alt|mod)\+/.test(key)) map[key] = fn; };
    if (p.count > 1) { bind("waiting.next", () => run("waiting.next")); bind("waiting.prev", () => run("waiting.prev")); }
    const a = !term("overlay.open") && !term("dialog.open") ? approval() : undefined, q = question();
    if (a && live()) { bind("waiting.deny", () => void reply(a, false)); if (a.grantable !== false) bind("waiting.allow_session", () => void reply(a, true, { session: true })); bind("waiting.deny_note", () => denyWithNote(a)); }
    const approvalKeys: Record<string, () => void> = {};
    if (a && live()) {
      const move = (d: number) => {
        const list = approvalChoices(a);
        let i = choice();
        for (let n = 0; n < list.length; n++) { i = (i + d + list.length) % list.length; if (offered(list[i])) { choice.set(i); return; } }
      };
      approvalKeys["down"] = () => move(1);
      approvalKeys["up"] = () => move(-1);
      approvalKeys["enter"] = () => approvalChoices(a)[choice()]?.run?.();
    }
    if (q && live()) bind("waiting.submit_answers", () => submitAllQuestions(q));
    // Arrows move the highlighted option of the page in view; Enter confirms it (the free-text field keeps its own Enter).
    const askPage = q ? askPageOf(q.id) : 0;
    const shown = q && askPage < q.questions.length ? q.questions[askPage] : undefined;
    // The context line keeps the arrows while it has the caret; options get them otherwise.
    const lineFocused = !phone && !!q && !!shown?.options.length && questionLine();
    const fieldFocused = phone ? questionFieldFocused() : lineFocused;
    if (q && live() && !submitted().has(q.id)) {
      if (shown?.options.length && !fieldFocused) {
        const last = shown.options.length - 1;
        const move = (d: number) => highlightAnswer(q, shown, Math.min(Math.max(choice() + d, 0), last));
        // Down from the last option goes into the context line; Up from its first line comes back (desktop: the line is the composer's input).
        map["down"] = () => { if (!phone && choice() >= last) questionLineFocus.fn(true); else move(1); };
        map["up"] = () => move(-1);
        // A lone question has no pages, so Left/Right are just more arrows for its options.
        // With several questions they stay unbound; NSH pages with Back/Next (the TUI uses Left/Right).
        if (q.questions.length === 1) {
          map["left"] = () => move(-1);
          map["right"] = () => move(1);
        }
      }
      map["enter"] = () => { if (!questionFieldFocused()) confirmQuestion(q); };
    }
    // The line has the caret (it has options): Up on its first line, and Esc, hand the keys back to the options.
    if (lineFocused) {
      const answer = answers()[`${q!.id}:${shown!.id}`]?.text ?? "";
      map["up"] = () => { if (!answer.includes("\n")) questionLineFocus.leave(); };
    }
    const offs: (() => void)[] = [];
    const letter = (key: string, fn: () => void) => { try { offs.push(keymap.bind(key, fn, { when: "notEditing" })); } catch { /* the platform keeps this keystroke */ } };
    for (const [key, fn] of Object.entries(approvalKeys)) letter(key, fn);
    if (a && live()) for (const row of approvalChoices(a)) { const key = byId.get(row.cmd)?.keys?.tui; if (key && row.run) letter(key, row.run); }
    // Number keys act on the page in view; the review page has no choices.
    const page = q ? askPageOf(q.id) : 0;
    const one = q?.questions[page];
    // Typing moves the caret into the context line (desktop), the character included.
    if (!phone && q && one && one.options.length && live() && !submitted().has(q.id) && !lineFocused) {
      for (const key of PRINTABLE_KEYS) {
        if (/^[0-9]$/.test(key)) continue; // digits act on the numbered option
        try { offs.push(keymap.bind(key, (e: { keystroke: string }) => {
          const typed = printableOf(e.keystroke);
          if (typed === null) return;
          const id = `${q.id}:${one.id}`;
          answers.update((all) => ({ ...all, [id]: { selected: all[id]?.selected ?? [], text: (all[id]?.text ?? "") + typed } }));
          questionLineFocus.fn(true);
        }, { when: "notEditing" })); } catch { /* the platform keeps this keystroke */ }
      }
    }
    // A number picks a single choice and goes on; on a multi-select it ticks without leaving.
    // 0 is the tenth option, as in the TUI.
    if (q && one && live()) one.options.slice(0, 9).forEach((o, i) => letter(String(i + 1), () => { choice.set(i); chooseAnswer(q, one, o.id); }));
    if (q && one && live() && one.options.length === 10) {
      letter("0", () => { choice.set(9); chooseAnswer(q, one, one.options[9].id); });
    }
    // Space on a single choice goes on as Enter does (a lone question sends, the last page opens
    // the review); a multi-select ticks the highlighted option and stays. The phone keeps its
    // touch card, where Space only selects.
    if (q && one && one.options.length && live()) letter("space", () => { const o = one.options[Math.min(choice(), one.options.length - 1)]; chooseAnswer(q, one, o.id, !one.multiple && !phone); });
    const off = bindOpenKeys(map);
    return () => { off(); offs.forEach((f) => f()); };
  });
  const multi = () => question()?.questions.some((x) => x.multiple) ?? false;
  /** On desktop a question and the composer's context line are one dock: no gap, one rail. */
  const docked = () => !phone && !!question();
  return (
    <View class={`relative w-full ${docked() ? "" : "mb-2"} ${phone ? "bg-phone-card rounded-(--radius-card) border border-border overflow-hidden" : docked() ? "bg-raised rounded-t-(--radius-card) border-x border-t border-border" : "bg-raised rounded-(--radius-card) border border-border"}`} testID="waiting-card" accessibilityLabel="Waiting for your input" role="alert">
      <If when={!phone}><StatusRail color={multi() ? "bg-multi" : "bg-primary"} join={docked() ? "bottom" : undefined} testID="waiting-rail" /></If>
      <If when={question()}><View testID="waiting-reading-hint" class="shrink-0 pl-4 pr-4 pt-2 pb-2" style={{ minHeight: 40 }}><Text class={T.meta}>Scroll or Page Up/Down to read questions and choices</Text></View></If>
      <Scroll focusable ref={(n: any) => { focusWaiting.fn = () => { try { n?.focus(); } catch { /* not focusable here */ } }; }} testID="waiting-scroll" style={{ maxHeight: Math.round(windowSize().height * 0.6) }}>
        <View class={phone ? "p-4 gap-2.5" : "pl-4 pr-4 py-3 gap-2.5"}>
          <View>
          <View class="flex-row items-center gap-2 min-h-6">
            <Text class={`${phone ? "text-[11px] leading-6" : "text-[16px] leading-6"} ${multi() ? "text-multi" : phone ? "text-warning" : "text-primary"}`}>◆</Text>
            <Text style={{ numberOfLines: 1 }} class={`flex-1 min-w-0 ${T.title} font-semibold text-foreground`} testID="waiting-title">
              {approval() ? approvalHeading(approval()!, phone) : "Nexus asks"}
            </Text>
            <If when={phone && !!approval()}><Text class={T.meta} testID="waiting-tool">{approval()?.tool ?? ""}</Text></If>
            <If when={p.count > 1}>
              <Button onPress={() => run("waiting.next")} accessibilityLabel="Next waiting item" testID="waiting-next" class={`flex-row items-center gap-1.5 rounded-(--radius) px-1.5 hover:bg-accent ${FOCUS}`}>
                <Text class={T.meta}>{`${(waitIndex() % p.count) + 1} of ${p.count} ·`}</Text>
                <Text class={`${T.meta} rounded-(--radius) bg-muted px-1`}>{keyLabel(byId.get("waiting.next")!) ?? "next"}</Text>
                <Text class={T.meta}>next</Text>
              </Button>
            </If>
          </View>
          <If when={!phone || !!child()}>
          <Text class={`${T.sec} text-muted-foreground`} testID="waiting-sub">
            {phone ? `in child: ${child()}` : `waiting on you · ${clock(elapsed())}${child() ? ` · in child: ${child()}` : ""}`}
          </Text>
          </If>
        </View>
        <If when={approval()}>{() => <ApprovalBody a={approval()!} />}</If>
        <If when={question()}>{() => <QuestionBody q={question()!} />}</If>
        <If when={waitError()}><View class="flex-row gap-1.5 items-center"><Status kind="error" /><Text class={`${T.base} text-error`}>{waitError()!}</Text></View></If>
        </View>
      </Scroll>
    </View>
  );
}

type Choice = { id: string; title: string; cmd: string; run?: () => void; why?: string };
/** The card's offered choices. A non-grantable card (the hand-back card) has no session allow; a
 * take-control card labels allow as Hand back and deny as Keep control. */
const approvalChoices = (a: Approval): Choice[] => {
  const control = !!a.control;
  const grantable = a.grantable !== false;
  return [
    { id: "allow-once", title: control ? "Hand back" : "Allow once", cmd: "waiting.allow_once", run: () => void reply(a, true) },
    ...(grantable ? [{ id: "allow-session", title: "Allow for session", cmd: "waiting.allow_session", run: () => void reply(a, true, { session: true }) }] : []),
    { id: "deny", title: control ? "Keep control" : "Deny", cmd: "waiting.deny", run: () => void reply(a, false) },
    { id: "deny-note", title: control ? "Keep control with a note" : "Deny with a note", cmd: "waiting.deny_note", run: () => denyWithNote(a) },
  ];
};
/** The selected choice of the approval card (`▸`); arrows move it over the offered choices. */
const choice = signal(0);
/** The wait whose options `choice` indexes (module-level, so a remounted card keeps its highlight). */
let shownWait = "";
const offered = (c: Choice) => !c.why && !!c.run && live();

function ApprovalBody(p: { a: Approval }) {
  const a = p.a;
  const parts = () => approvalParts(a);
  const rows = () => approvalChoices(a);
  // The label column fits the longest key (`background`), never wrapping it, up to a cap.
  const labelRoom = () => Math.min(144, Math.max(64, Math.ceil(Math.max(0, ...parts().table.map((r) => r[0].length)) * 7.4)));
  return (
    <View class="gap-2.5">
      {/* Why the tool asks (the Chrome reason), above its arguments; the phone's compact block carries it. */}
      <If when={!phone && !!approvalReason(a)}>
        <Text testID="waiting-reason" style={{ userSelect: "text" }} class={`${T.base} text-foreground`}>{approvalReason(a)}</Text>
      </If>
      {/* A phone shows a compact card: the command or path, not the parameter table or the diff. */}
      <If when={phone}>
        <PhoneApprovalChoices id={a.id} command={compactApproval(a)} busy={busyWait()} live={live()}
          grantable={a.grantable !== false} control={!!a.control}
          onAllowOnce={() => void reply(a, true)} onAllowSession={() => void reply(a, true, { session: true })}
          onDeny={() => denyFromComposer(a)} />
      </If>
      <If when={!phone && parts().table.length > 0}>
        <View class="rounded-(--radius) bg-background px-3 py-2 gap-0.5" testID="waiting-table">
          <Each of={parts().table} key={(r) => r[0]}>
            {(r) => (
              <View class="flex-row gap-3 min-h-5">
                <Text class={`shrink-0 ${T.meta}`} style={{ minWidth: labelRoom() }}>{r()[0]}</Text>
                <Text style={{ numberOfLines: WAIT_VALUE_ROWS, userSelect: "text" }} class={`flex-1 min-w-0 ${T.mono} text-foreground`}>{r()[1]}</Text>
              </View>
            )}
          </Each>
        </View>
      </If>
      <If when={!phone && parts().diff.length > 0}>
        <View class="rounded-(--radius) bg-background overflow-hidden" testID="waiting-diff">
          <DiffView lines={() => parts().diff} unified />
          <If when={parts().more > 0}><Text testID="waiting-diff-more" class={`${T.meta} px-3 py-1`}>{`${parts().more} more rows`}</Text></If>
        </View>
      </If>
      <If when={!phone}><If when={!busyWait()} else={<View class="flex-row items-center gap-2"><Status kind="running" /><Text class={T.sec}>sending…</Text></View>}>
        <View role="list" accessibilityLabel="Choices" class="gap-0.5">
          <Each of={rows()} key={(r) => r.id}>
            {(r, i) => {
              const off = () => !!r().why || (!!r().run && !live());
              const reason = () => r().why ?? (r().run && !live() ? "Core is not connected" : "");
              return (
                <Button onPress={() => r().run?.()} disabled={off()} testID={r().id}
                  accessibilityLabel={off() ? `${r().title}, unavailable: ${reason()}` : r().title}
                  style={phone ? { width: "48%" } : {}}
                  class={`group/row relative flex-row items-center gap-2.5 rounded-(--radius) px-2 ${phone ? "min-h-11 justify-center bg-background" : isNarrow() ? "min-h-11" : "min-h-8"} ${!phone && i() === choice() && !off() ? "bg-row-selected" : ""} ${off() ? "" : "hover:bg-accent"} ${FOCUS}`}>
                  <If when={!phone}><Text class={`shrink-0 w-5 text-center rounded-(--radius) bg-muted text-[16px] leading-6 font-medium ${off() ? "text-muted-foreground" : "text-foreground"}`}>{byId.get(r().cmd)?.keys?.tui ?? ""}</Text></If>
                  <Text style={{ numberOfLines: 1 }} class={`${T.base} ${phone ? "text-center font-semibold" : "flex-1"} min-w-0 ${off() ? "text-muted-foreground" : "text-foreground"}`}>{r().title}</Text>
                  <If when={off()}><Text testID={`${r().id}-reason`} class={T.meta}>{reason()}</Text></If>
                </Button>
              );
            }}
          </Each>
        </View>
        <AnswerHint />
      </If></If>
    </View>
  );
}

/** The question's key hints, the TUI's row: arrows move, Space selects, Enter goes on, Esc leaves the context line or stops. */
function QuestionHints(p: { q: Question; page: number }) {
  const total = p.q.questions.length;
  const one = () => p.q.questions[Math.min(p.page, total - 1)];
  const line = () => !!one().options.length && questionLine();
  const answer = () => answers()[`${p.q.id}:${one().id}`] ?? blankAnswer();
  const ticked = () => one().options.filter((o) => answer().selected.includes(o.id)).length;
  const enter = () => one().multiple && one().options.length && !ticked() && !answer().text.trim()
    ? "tick"
    : total === 1 ? "send" : p.page + 1 < total ? "next" : "review";
  const hint = (key: string, label: string) => <Text class={T.meta}><Text class="font-medium text-foreground-secondary">{key}</Text>{` ${label}`}</Text>;
  return (
    <View class="flex-row flex-wrap items-center gap-x-3.5 gap-y-0.5" testID="question-hints">
      <If when={!!one().options.length && !line()}>
        {hint("↑↓", "move")}
        <If when={one().multiple}>{hint("space", "tick")}</If>
      </If>
      <If when={line()}>{hint("esc", "options")}</If>
      {hint(one().options.length && !line() && !one().multiple ? "space/enter" : "enter", enter())}
      <If when={!line()}>{hint("esc", "stop")}</If>
    </View>
  );
}

function AnswerHint() {
  const c = byId.get("waiting.focus");
  return <If when={!!c && !phone}><Text class={T.meta} testID="waiting-answer-hint"><Text class="font-medium text-foreground">{c ? keyLabel(c) ?? "" : ""}</Text>{" answer"}</Text></If>;
}

function RadioMark(p: { on: boolean; testID?: string }) {
  return <Text testID={p.testID} class={`w-3.5 text-center shrink-0 text-[14px] leading-6 ${p.on ? "text-primary" : "text-muted-foreground"}`}>{p.on ? "•" : " "}</Text>;
}
/** A drawn checkbox: a 14 px square box with a check icon when selected. */
function CheckMark(p: { on: boolean; testID?: string }) {
  return <View testID={p.testID} class={`size-3.5 shrink-0 items-center justify-center rounded-none border ${p.on ? "border-primary bg-primary" : "border-muted-foreground"}`}>
    <If when={p.on}><Icon name="check" size={10} class="tint-on-accent" /></If>
  </View>;
}

function QuestionBody(p: { q: Question }) {
  const q = p.q;
  const total = q.questions.length;
  const single = total === 1;
  const page = () => Math.min(askPageOf(q.id), total);
  const reviewing = () => !single && page() >= total;
  const current = () => q.questions[Math.min(page(), total - 1)];
  const answerOf = (qq: QuestionItem) => answers()[`${q.id}:${qq.id}`] ?? blankAnswer();
  const ticked = () => current().options.filter((o) => (answerOf(current()).selected ?? []).includes(o.id)).length;
  const done = () => submitted().has(q.id);
  let freeRef: any;
  // Each page's string question takes focus when it appears, including after Enter advances.
  effect(() => {
    const cur = current();
    if (!phone || reviewing() || done() || !(cur.allow_free_text || cur.options.length === 0)) return;
    const timer = setTimeout(() => {
      if (askPageOf(q.id) !== page() || reviewing()) return;
      try { freeRef?.focus(); } catch { /* the page changed meanwhile */ }
    }, 0);
    return () => clearTimeout(timer);
  });
  // The highlight starts on the page's first picked option, else the first one. The answer is read
  // untracked: ticking a multi-select must not pull the cursor back to the first ticked row.
  effect(() => {
    const cur = current();
    if (reviewing()) return;
    const picked = untracked(() => answers()[`${q.id}:${cur.id}`]?.selected ?? []);
    const first = cur.options.findIndex((o) => picked.includes(o.id));
    choice.set(Math.max(0, first));
  });
  const go = (to: number) => { waitError.set(null); setAskPage(q.id, to); };
  /** Enter on a question page locks its answer and moves on; the last page goes to the review. */
  const advance = () => {
    const cur = current();
    const problem = answerProblem(cur, answerOf(cur));
    if (problem) { waitError.set(problem); return; }
    go(page() + 1);
  };
  return (
    <View class="gap-3">
      <If when={done()}><View class="flex-row items-center gap-2"><Status kind="running" /><Text class={T.sec}>{reviewing() ? "sending answers…" : "sending answer…"}</Text></View></If>
      <If when={!single}>
        <View class="flex-row items-center gap-2" testID="question-page">
          <Text class={`${T.meta} flex-1`}>{reviewing() ? "Review answers" : `Question ${page() + 1} of ${total}`}</Text>
          <Text class={T.meta} testID="question-page-count">{`${reviewing() ? total : page() + 1} of ${total}`}</Text>
        </View>
      </If>
      <If when={reviewing()} else={
        <View class="gap-1.5">
          <Text class="text-[16px] leading-6 font-normal text-foreground">{current().question}</Text>
          <If when={current().multiple && current().options.length > 0}>
            <Text class={`${T.meta} text-muted-foreground`} testID="question-multi-note">
              {ticked() ? `Select all that apply · ${ticked()} ticked` : "Select all that apply"}
            </Text>
          </If>
          <Each of={current().options} key={(o) => o.id}>
            {(o, n) => {
              const sel = () => (answerOf(current()).selected ?? []).includes(o().id);
              return (
                <Button role={current().multiple ? "checkbox" : "radio"} selected={sel()} disabled={done()}
                  accessibilityLabel={`${current().question} ${[o().label, o().preview].filter(Boolean).join('. ')}`}
                  onPress={() => { choice.set(n()); chooseAnswer(q, current(), o().id); }}
                  class={`flex-row items-center gap-2 rounded-(--radius) px-2.5 ${phone ? "min-h-11" : "min-h-8"} hover:bg-accent ${(phone ? sel() : n() === choice()) ? "bg-row-selected" : ""} ${FOCUS}`}>
                  <Text class={`shrink-0 w-5 text-center text-[14px] leading-6 tabular-nums ${sel() ? "text-primary font-semibold" : "text-muted-foreground"}`}>{n() + 1}</Text>
                  <If when={current().multiple} else={<RadioMark on={sel()} testID={`choice-mark-${o().id}`} />}>
                    <CheckMark on={sel()} testID={`choice-mark-${o().id}`} />
                  </If>
                  <View class="flex-1 min-w-0 py-1">
                    <Text class={`text-[16px] leading-6 ${sel() ? "font-semibold text-foreground" : "text-foreground"}`}>{o().label}</Text>
                    <If when={o().preview}><Text class={`${T.sec} text-muted-foreground`}>{o().preview}</Text></If>
                  </View>
                </Button>
              );
            }}
          </Each>
          <If when={phone}><Input ref={(n: any) => (freeRef = n)} value={answerOf(current()).text} autoFocus={current().allow_free_text || current().options.length === 0} readonly={done()}
            placeholder={current().options.length ? "Add context, or type your own answer" : "Type your answer"}
            onChange={({ value: t }) => {
              const cur = current();
              answers.update((all) => ({ ...all, [`${q.id}:${cur.id}`]: { selected: all[`${q.id}:${cur.id}`]?.selected ?? [], text: t } }));
            }}
            onSubmit={() => confirmQuestion(q)} submitBehavior="submit"
            onFocus={() => questionFieldFocused.set(true)} onBlur={() => questionFieldFocused.set(false)}
            accessibilityLabel={`${current().question} Free-text answer`} testID={`question-free-${current().id}`}
            class={`rounded-(--radius) bg-background px-2.5 ${phone ? "h-11" : "h-8"} text-[16px] text-foreground`} /></If>
          <If when={!phone}><QuestionHints q={q} page={page()} /></If>
          <If when={!single}>
            <View class="flex-row items-center gap-2 pt-1">
              <Btn label="Back" onPress={() => go(Math.max(0, page() - 1))} disabled={page() === 0 || done()} testID="question-back" />
              <View class="flex-1" />
              <Btn label={page() + 1 < total ? "Next" : "Review"} kind="primary" onPress={advance} disabled={done()} testID="question-next" />
            </View>
          </If>
          <If when={single && current().multiple}>
            <View class="flex-row items-center gap-3">
              <Btn label="Submit answers" kind="primary" busy={busyWait() || done()} onPress={() => submitAllQuestions(q)} testID="submit-answers" disabled={!live() || done()} />
              <If when={phone}><AnswerHint /></If>
            </View>
          </If>
        </View>
      }>
        <View class="gap-2" testID="question-review">
          <Each of={q.questions} key={(x) => x.id}>
            {(qq, i) => (
              <View class="gap-0.5">
                <Text class="text-[16px] leading-6 font-normal text-foreground">{`${i() + 1}. ${qq().question}`}</Text>
                <Text testID={`question-review-${qq().id}`} class={`${T.sec} text-muted-foreground`}>{answerLabel(qq(), answerOf(qq())) || "not answered"}</Text>
              </View>
            )}
          </Each>
          <View class="flex-row items-center gap-3 pt-1">
            <Btn label="Back" onPress={() => go(total - 1)} disabled={done()} testID="question-back" />
            <Btn label="Submit answers" kind="primary" busy={busyWait() || done()} onPress={() => submitAllQuestions(q)} testID="submit-answers" disabled={!live() || done()} />
            <If when={!phone}><Text class={T.meta}>{`${keyLabel(byId.get("waiting.submit_answers")!) ?? "enter"} submit`}</Text></If>
            <AnswerHint />
          </View>
        </View>
      </If>
    </View>
  );
}

/**
 * The composer of a session shown by an unfocused group (plan 45): the same card with that session's own draft,
 * agent, model and effort. A press focuses the group, which makes the session the viewed one, and puts the caret
 * in its live composer; the draft is the same text (drafts are kept per session).
 */
export function PeerComposer(p: { sid: string; onFocus: () => void }) {
  const ses = () => { m(); return model.sessions.get(p.sid) ?? null; };
  const text = () => draft()[p.sid] ?? "";
  const agent = () => ses()?.agent ?? "build";
  const busy = () => { m(); return model.isBusy(p.sid) || !!pendingTurns()[p.sid]; };
  const modelName = () => {
    const s = ses();
    const ref = s?.model ? String(s.model) : (agentCatalog().agents.find((a) => a.name === agent())?.model || rememberedModel(s?.project_id ?? null, agent()) || "");
    if (!ref) return { name: "Select a model", provider: "" };
    const entry = modelCatalog().find((item) => item.ref === ref);
    if (!entry) return { name: ref.split("/").at(-1) ?? ref, provider: ref.includes("/") ? ref.split("/")[0] : "" };
    return { name: entry.name || ref.split("/").at(-1) || ref, provider: entry.provider || ref.split("/")[0] };
  };
  const effort = () => { const s: any = ses(); return (s?.effort || s?.extra?.effort || "default") as string; };
  const width = signal(0);
  const peerPath = () => {
    const dir = ses()?.directory ?? "";
    const stateHome = info()?.home ?? "";
    const home = userHome() || (/\/\.nexus(10)?$/.test(stateHome) ? stateHome.replace(/\/\.nexus(10)?$/, "") : "");
    return pathTail(shortPath(dir, home), Math.max(24, Math.floor((width() - 32) / 9.6)));
  };
  const label = (t: string, cls = "") => <Text style={{ numberOfLines: 1, ...UI_FONT, fontSize: 14, lineHeight: 22 }} class={`min-w-0 shrink ${T.sec} ${cls}`}>{t}</Text>;
  const press = () => { p.onFocus(); setTimeout(() => focusComposer.fn(), 0); };
  return (
    <View class="w-full" testID={`peer-composer-${p.sid}`}>
      <View class="w-full bg-background">
        <TimelineColumn class="items-center">
          <View role="button" focusable onPress={press} accessibilityLabel={`Message ${ses()?.title || "Untitled"}`} testID={`peer-composer-press-${p.sid}`}
            class={`w-full pt-3 pb-1 ${FOCUS}`} onLayout={(b: any) => width.set(b.bounds?.size?.width ?? b.size?.width ?? 0)}>
            <View class="w-full bg-card rounded-(--radius-card) px-3.5 pt-3 pb-2 border border-border hover:border-border-strong">
              <View class="w-full flex-row items-end gap-3">
                <Text style={{ numberOfLines: 8, ...UI_FONT, minHeight: 22 }} testID={`peer-composer-text-${p.sid}`}
                  class={`flex-1 min-w-0 ${TS.prose} ${text() ? "text-foreground" : "text-muted-foreground"}`}>
                  {text() || (busy() ? "Type a message… Enter steer · Tab queue · Alt+Enter interrupt" : "Type a message…")}
                </Text>
              </View>
              <View class="h-2.5" />
              <View class="flex-row items-center gap-1 min-w-0 min-h-[30px]">
                <View class="flex-1 min-w-0 flex-row items-center gap-1">
                  <View class="pl-0 pr-2 h-7 flex-row items-center">{label(capitalize(agent()), `font-medium ${agentColor(agent())}`)}</View>
                  <Text class={T.meta}>·</Text>
                  <View class="px-2 h-7 flex-row items-center gap-1.5 min-w-0 shrink">
                    {label(modelName().name)}
                    <If when={width() >= 560 && !!modelName().provider}>{label(modelName().provider)}</If>
                  </View>
                  <Text class={T.meta}>·</Text>
                  <View class="px-2 h-7 flex-row items-center shrink-0">{label(effort())}</View>
                </View>
                <View class="shrink-0 flex-row items-center gap-1 ml-2">
                  <View class={`items-center justify-center rounded-full ${isNarrow() ? "size-11" : "size-[30px]"} bg-raised`}><Icon name="arrow-up" size={15} class="tint-muted-foreground" /></View>
                </View>
              </View>
            </View>
          </View>
          {/* The session's folder, where the live composer has its location strip, so both cards line up. */}
          <View class="w-full flex-row items-center min-w-0 min-h-7 pt-1 pb-1.5 px-4" testID={`peer-location-${p.sid}`}>
            <Text style={{ numberOfLines: 1 }} class={`${T.mono} min-w-0 shrink`}>{peerPath()}</Text>
          </View>
          <ActivityBar busy={busy()} fraction={0} slot={agentSlot(agent())} />
        </TimelineColumn>
      </View>
    </View>
  );
}
