// The phone's Files list (user-approved 2026-12-03): the files a session changed, read from its own tool calls.
// Modified files only: `edit`, `write` and `patch` count (a patch's Add/Update/Move/Delete sections too); `read`, `bash`
// and `code` do not (their effects are not knowable from arguments). A call that failed or has not finished does not count.
import type { Message } from "../../core/api";

export type TouchKind = "edited" | "written" | "added" | "deleted" | "moved";
export interface TouchedFile {
  /** Workspace-relative path (absolute when the call named a path outside the session's directory). */
  path: string;
  kind: TouchKind;
  /** The call's position, so the list shows the latest change first. */
  order: number;
  /** The path is not under the session's workspace, so Core cannot read it for a phone. */
  outside: boolean;
}

/** `/work/demo/src/a.ts` under `/work/demo` is `src/a.ts`; `./x` is `x`; a path elsewhere stays absolute. */
export function workspacePath(path: string, directory: string | undefined): { path: string; outside: boolean } {
  let p = path.trim().replace(/\\/g, "/");
  const root = (directory ?? "").replace(/\\/g, "/").replace(/\/+$/, "");
  if (p.startsWith("/")) {
    if (root && p.startsWith(`${root}/`)) p = p.slice(root.length + 1);
    else return { path: p, outside: true };
  }
  p = p.replace(/^(\.\/)+/, "");
  return { path: p, outside: p === ".." || p.startsWith("../") };
}

function patchOps(text: string): { kind: TouchKind; path: string; from?: string }[] {
  const out: { kind: TouchKind; path: string; from?: string }[] = [];
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    let m: RegExpMatchArray | null;
    if ((m = line.match(/^\*\*\* Add File: (.+)$/))) out.push({ kind: "added", path: m[1].trim() });
    else if ((m = line.match(/^\*\*\* Delete File: (.+)$/))) out.push({ kind: "deleted", path: m[1].trim() });
    else if ((m = line.match(/^\*\*\* Update File: (.+)$/))) {
      const move = lines[i + 1]?.match(/^\*\*\* Move to: (.+)$/);
      if (move) { out.push({ kind: "moved", path: move[1].trim(), from: m[1].trim() }); i++; }
      else out.push({ kind: "edited", path: m[1].trim() });
    }
  }
  return out;
}

/** The files `messages` changed, latest change first; each path appears once with its last effect. */
export function touchedFiles(messages: readonly Message[], directory: string | undefined): TouchedFile[] {
  const failed = new Set<string>();
  const done = new Set<string>();
  for (const msg of messages) for (const p of msg.parts) if (p.type === "tool_result" && p.call_id) { done.add(p.call_id); if (p.is_error) failed.add(p.call_id); }
  const byPath = new Map<string, TouchedFile>();
  let order = 0;
  const touch = (raw: string, kind: TouchKind) => {
    const w = workspacePath(raw, directory);
    if (!w.path) return;
    byPath.set(w.path, { path: w.path, kind, order: order++, outside: w.outside });
  };
  for (const msg of messages) {
    if (msg.role !== "assistant") continue;
    for (const part of msg.parts) {
      if (part.type !== "tool_call" || !part.id || !done.has(part.id) || failed.has(part.id)) continue;
      let args: any;
      try { args = JSON.parse(part.arguments ?? "{}"); } catch { continue; }
      if (!args || typeof args !== "object") continue;
      if ((part.name === "edit" || part.name === "write") && typeof args.path === "string") touch(args.path, part.name === "edit" ? "edited" : "written");
      else if (part.name === "patch" && typeof args.patch === "string") {
        for (const op of patchOps(args.patch)) {
          if (op.from) touch(op.from, "deleted");
          touch(op.path, op.kind);
        }
      }
    }
  }
  return [...byPath.values()].sort((a, b) => b.order - a.order);
}

export const KIND_LABEL: Record<TouchKind, string> = { edited: "edited", written: "written", added: "added", deleted: "deleted", moved: "moved here" };

/** A file name safe to write on the phone: the last path part, no separators or control characters. */
export function shareName(path: string): string {
  const base = path.split(/[\\/]/).filter(Boolean).pop() ?? "file";
  const clean = base.replace(/[\u0000-\u001f<>:"|?*]/g, "_").replace(/^\.+$/, "file");
  return clean.slice(0, 120) || "file";
}

/** The viewer's lines are drawn a page at a time: a 1 MiB file is thousands of lines. */
export const VIEW_PAGE_LINES = 400;
