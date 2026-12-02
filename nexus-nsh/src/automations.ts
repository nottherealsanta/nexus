// The Automations list's data (plan 56, docs/automations.md): the list of this
// project or of all projects, each opened automation's details, and the pause,
// resume and run-now actions. The TUI's `app/automations.rs` is the same logic.
import { signal } from "nsh";
import { request } from "./core/transport";
import { automationHooks, confirmDialog, currentProject, model, notificationSoundsOn, phone, toast } from "./store";
import { playNotificationCue } from "./cues";
import { notifyAutomation } from "./os-notify";
import { openFileTab } from "./layout-state";
import { clockTime } from "./time";

export const automationsOpen = signal(false);
/** All projects (`a` switches); otherwise this project and the global ones that run in it. */
export const automationsAll = signal(false);
/** Core's list, `null` until the first answer. */
export const automations = signal<any[] | null>(null);
export const automationsError = signal<string | null>(null);
/** Each opened automation's details (its file and recent checks), by id. */
export const automationDetails = signal<Record<string, any>>({});
/** The id whose details are open, so a refresh reads them again. */
export const openAutomation = signal<string | null>(null);

let seq = 0;
export async function loadAutomations(): Promise<void> {
  const mine = ++seq;
  const project = automationsAll() ? undefined : currentProject() ?? undefined;
  try {
    const body = await request<{ automations: any[] }>("GET", "/api/automation", project ? { query: { project } } : {});
    if (mine === seq) { automations.set(body.automations ?? []); automationsError.set(null); }
  } catch (e) {
    if (mine === seq) automationsError.set(e instanceof Error ? e.message : String(e));
  }
  const open = openAutomation();
  if (open) void loadAutomationDetail(open);
}

export async function loadAutomationDetail(id: string): Promise<void> {
  try {
    const detail = await request<any>("GET", `/api/automation/${encodeURIComponent(id)}`);
    automationDetails.update((all) => ({ ...all, [id]: detail }));
  } catch { /* the summary still shows; the next refresh tries again */ }
}

export function openAutomations(): void {
  automationsAll.set(false);
  automations.set(null);
  openAutomation.set(null);
  automationsOpen.set(true);
  void loadAutomations();
}

export function toggleAutomationsScope(): void {
  automationsAll.update((v) => !v);
  automations.set(null);
  openAutomation.set(null);
  void loadAutomations();
}

/** Pause or resume (`toggle`), or check now (`run`), as the TUI's `automation_action`. */
export async function automationAction(entry: any, action: "toggle" | "run"): Promise<void> {
  if (!entry) return;
  if (entry.error) { toast("warning", "Fix the automation's file first"); return; }
  let verb: string = action;
  if (action === "toggle") {
    if (entry.paused) verb = "resume";
    else if (entry.enabled === false) { toast("info", "This automation is off in its file (enabled: false)"); return; }
    else verb = "pause";
  }
  try {
    const reply = await request<any>("POST", `/api/automation/${encodeURIComponent(entry.id)}/${verb}`);
    toast("success", verb === "pause" ? "Automation paused" : verb === "resume" ? "Automation resumed" : `Checked: ${firingOutcome(reply)}`);
  } catch (e) {
    toast("error", `Automation action failed: ${e instanceof Error ? e.message : String(e)}`);
  }
  void loadAutomations();
}

/** Open an automation's file in the editor, when it is one of this project's files (the TUI's `edit_automation`). */
export function editAutomation(entry: any): boolean {
  if (!entry) return false;
  const project = currentProject();
  const root = project ? model.projects.get(project)?.path : undefined;
  const path = String(entry.path ?? "");
  const relative = root && path.startsWith(`${root.replace(/\/$/, "")}/`) ? path.slice(root.replace(/\/$/, "").length + 1) : "";
  if (!relative) { toast("info", `Not in this project's files: ${path}`); return false; }
  automationsOpen.set(false);
  openFileTab(relative);
  return true;
}

/** Ask before deleting an automation's file and its history (the TUI's `ask_delete_automation`). */
export function askDeleteAutomation(entry: any, deleted?: () => void): void {
  if (!entry) return;
  confirmDialog.set({
    title: "Delete automation",
    body: `Delete ${entry.name ?? "automation"}?\nRemoves ${entry.path ?? ""} and its check history.\nThis cannot be undone.`,
    confirm: "Delete", destructive: true,
    run: async () => {
      try {
        await request("DELETE", `/api/automation/${encodeURIComponent(entry.id)}`);
        deleted?.();
        if (openAutomation() === entry.id) openAutomation.set(null);
        automationDetails.update(({ [entry.id]: _, ...rest }) => rest);
        toast("success", "Automation deleted");
      } catch (e) {
        toast("error", `Automation action failed: ${e instanceof Error ? e.message : String(e)}`);
      }
      void loadAutomations();
    },
  });
}

/** A firing's outcome as one line: `started · 2 sessions`, `skipped · nothing new since the last run`. */
export function firingOutcome(firing: any): string {
  const status = String(firing?.status ?? "unknown");
  const sessions = Array.isArray(firing?.sessions) ? firing.sessions.length : 0;
  if (status === "started") return `started · ${sessions} ${sessions === 1 ? "session" : "sessions"}`;
  return firing?.reason ? `${status} · ${firing.reason}` : status;
}

/** Lines of a model's input or answer shown in an automation's details. */
const MODEL_LINES = 12;

function clipLines(text: string, max: number): string[] {
  const all = text ? text.replace(/\r?\n$/, "").split(/\r?\n/) : [];
  return all.length > max ? [...all.slice(0, max), `… ${all.length - max} more lines`] : all;
}

/** What a firing's condition found: `3 matched · 1 new: PROJ-1` (the TUI's `condition_result`). */
export function conditionResult(data: any): string | null {
  if (typeof data?.matched !== "number") return null;
  let out = `${data.matched} matched`;
  if (typeof data.new === "number") out += ` · ${data.new} new`;
  const keys: string[] = Array.isArray(data.matches) ? data.matches.map((m: any) => m?.key).filter((k: unknown) => typeof k === "string") : [];
  if (keys.length) out += `: ${keys.slice(0, 5).join(", ")}${keys.length > 5 ? ` +${keys.length - 5} more` : ""}`;
  return out;
}

const clock = (at: unknown) => typeof at === "number" ? clockTime(new Date(at * 1000)) : "?";

/** Everything shown when an automation's entry opens (the TUI's `automation_details`). */
export function automationDetailsText(summary: any, detail: any | undefined): string {
  if (summary.error) return [`Error: ${summary.error}`, `File: ${summary.path ?? ""}`].join("\n");
  const lines: string[] = [];
  const next = summary.active && typeof summary.next_due === "number" ? ` · next ${clock(summary.next_due)}` : "";
  lines.push(`Schedule: ${summary.schedule ?? ""}${next}`);
  lines.push(summary.condition?.summary ? `Condition: ${summary.condition.summary}` : "Condition: none (every check runs the prompt)");
  lines.push(`Repeat: ${summary.repeat ?? "new"} · Batch: ${summary.batch ?? "one"} · Runs in: ${summary.run_in ?? "checkout"}`);
  const limits = summary.limits ?? {};
  lines.push(`Limits: ${limits.steps ?? 0} steps · ${limits.minutes ?? 0} min · ${limits.tokens ? `${limits.tokens} tokens` : "no token cap"}`);
  lines.push(`Agent: ${summary.agent ?? "default"} · Model: ${summary.model ?? "default"}`);
  lines.push(`File: ${summary.path ?? ""}`);
  lines.push("");
  const firings = detail?.firings;
  if (!Array.isArray(firings)) lines.push("Recent checks: loading…");
  else if (!firings.length) lines.push("Recent checks: none yet");
  else {
    lines.push("Recent checks:");
    for (const f of firings.slice(0, 10)) {
      lines.push(`  ${clock(f.started)} ${firingOutcome(f)}${f.trigger === "manual" ? " (run now)" : ""}`);
      const result = conditionResult(f.data);
      if (result) lines.push(`      ${result}`);
      for (const note of Array.isArray(f.data?.notifications) ? f.data.notifications : []) lines.push(`      notified: ${note.title ?? ""}: ${note.message ?? ""}`);
    }
    // The newest model call (a plain-words check or a grouping), as the model read and answered it.
    let asked: [string, any] | undefined;
    for (const f of firings) {
      const kind = ([["check", "plain-words check"], ["grouping", "grouping"]] as const).find(([key]) => f.data?.[key] && typeof f.data[key] === "object");
      if (kind) { asked = [kind[1], f.data[kind[0]]]; break; }
    }
    if (asked) {
      const [label, record] = asked;
      lines.push("", `Last ${label} by ${record.model ?? "a model"}:`);
      for (const [name, key] of [["Asked", "input"], ["Answered", "answer"]]) {
        lines.push(`  ${name}:`);
        for (const l of clipLines(String(record[key] ?? ""), MODEL_LINES)) lines.push(`    ${l}`);
      }
    }
  }
  return lines.join("\n");
}

/** An automation told the user something (its run's `notify`, or Nexus's notice of a failure): a notice that opens
 * the run, a system notification unless the run is in front, and the input cue (the TUI's `automation_notified`). */
export function automationNotified(data: any): void {
  if (phone) return;  // the phone's notifications wait for its overhaul (plans/57-phone-overhaul.md)
  const level = data?.level === "error" ? "error" : data?.level === "warning" ? "warning" : "info";
  const title = String(data?.title ?? "Automation"), message = String(data?.message ?? "");
  const session = typeof data?.session === "string" ? data.session : null;
  void notifyAutomation(title, message, session, model.selected?.sessionId ?? null);
  if (notificationSoundsOn()) playNotificationCue("input");
  toast(level, `${title}\n${message}`, session ?? undefined);
}

automationHooks.event = (e) => {
  if (e.type === "automation.notified") automationNotified(e.data);
  if (automationsOpen()) void loadAutomations();
};
