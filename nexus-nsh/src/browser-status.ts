import { signal } from "nsh";
import { apiBase, newKey, request } from "./core/transport";
import { confirmDialog, coreUrl, native, toast } from "./store";
import { type BrowserWindowState, refreshBrowserWindow } from "./browser-window";

/** Core's `/api/browser`: what browser_exec and browser_screenshot need on Core's machine (Settings › Browser). */
export type BrowserStatus = {
  ok: boolean; mode: "own" | "chrome"; uvx: string | null;
  browser: { name: string; path: string } | null; chrome: { name: string; path: string } | null;
  problems: string[]; note: string;
  install?: BrowserInstall; window?: BrowserWindowState; profile?: string; extension?: boolean; extension_connected?: boolean;
};
export type BrowserInstall = { state: "missing" | "downloading" | "ready" | "broken"; version?: string | null; path?: string | null; bytes?: number; total?: number; error?: string | null };

export const browserStatus = signal<BrowserStatus | null>(null);
export const browserStatusError = signal<string | null>(null);

export async function refreshBrowserStatus(): Promise<void> {
  try {
    browserStatus.set(await request<BrowserStatus>("GET", "/api/browser"));
    browserStatusError.set(null);
  } catch (error) { browserStatusError.set(error instanceof Error ? error.message : String(error)); }
}

/** Restore and focus the Nexus window, bringing the session's tab forward when it has one. */
export async function showBrowserWindow(tab?: string | null): Promise<void> {
  try {
    await request("POST", "/api/browser/show", { body: tab ? { tab } : {} });
  } catch (e) {
    toast("error", e instanceof Error ? e.message : String(e));
  } finally { void refreshBrowserWindow(); }
}

/** Minimise the Nexus window. */
export async function hideBrowserWindow(): Promise<void> {
  try {
    await request("POST", "/api/browser/hide", { body: {} });
  } catch (e) {
    toast("error", e instanceof Error ? e.message : String(e));
  } finally { void refreshBrowserWindow(); }
}

/** Bring one tab to the front (the Chrome equivalent of Show browser). */
export async function bringBrowserTabFront(id: string): Promise<void> {
  try {
    await request("POST", `/api/browser/tabs/${encodeURIComponent(id)}/front`, { body: {} });
  } catch (e) {
    toast("error", e instanceof Error ? e.message : String(e));
  }
}

/** Hand the page to the user (`take`) or give it back to the agent (`release`). */
export async function setBrowserControl(id: string, action: "take" | "release"): Promise<void> {
  try {
    await request("POST", `/api/browser/tabs/${encodeURIComponent(id)}/control`, { body: { action } });
  } catch (e) {
    toast("error", e instanceof Error ? e.message : String(e));
  }
}

/**
 * Core's host when it is not this machine, so the browser action can say the window opens there.
 * The native app knows its Core address; the web page's own origin is the Core it talks to.
 */
export function coreHostElsewhere(): string | null {
  let base = "";
  try { base = native ? coreUrl() ?? "" : apiBase(); } catch { return null; }
  if (!base) return null;
  try {
    const host = new URL(base).hostname.replace(/^\[|\]$/g, "");
    return host && !["127.0.0.1", "::1", "localhost"].includes(host) ? host : null;
  } catch { return null; }
}

/** Ready or not, the browser and profile, each gap with its fix, the note. The TUI's `browser_status_lines` says the same. */
export function browserStatusLines(): string[] {
  const s = browserStatus();
  if (!s) return [browserStatusError() ? "status unavailable" : "loading status…"];
  const mine = s.mode === "chrome";
  const found = mine && s.chrome ? s.chrome : s.browser;
  return [
    s.ok ? "ready" : "not ready",
    ...(found ? [`${found.name} · ${mine ? "your Chrome profile" : "own profile"}`] : []),
    ...s.problems,
    ...(s.note ? [s.note] : []),
  ];
}

const megabytes = (bytes: number) => Math.round(bytes / 1_000_000);

/** The Nexus Chromium row's value. The TUI's `browser_chromium_line` says the same. */
export function browserChromiumLine(): string {
  const install = browserStatus()?.install;
  if (!install) return browserStatusError() ? "status unavailable" : "loading status…";
  switch (install.state) {
    case "downloading": {
      const bytes = install.bytes ?? 0, total = install.total ?? 0;
      return total > 0 ? `Downloading ${Math.min(100, Math.floor(bytes * 100 / total))}% · ${megabytes(bytes)} of ${megabytes(total)} MB` : `Downloading · ${megabytes(bytes)} MB`;
    }
    case "ready": return `Installed ${install.version ?? ""}`.trim();
    case "broken": return `Broken: ${install.error || "unknown error"}`;
    default: return "Not installed";
  }
}

/** Why the Download button cannot be used, or undefined. */
export function browserDownloadReason(): string | undefined {
  const state = browserStatus()?.install?.state;
  if (!state) return "Browser status is loading.";
  if (state === "downloading") return "A Nexus Chromium download is already running.";
  if (state === "ready") return "Nexus Chromium is already installed.";
  return undefined;
}

/** A `browser.install` event: fold the progress into the status, and refresh when it ends. */
export function receiveBrowserInstall(data: unknown) {
  const d = data as { state?: BrowserInstall["state"]; bytes?: number; total?: number; error?: string | null } | null;
  if (!d || typeof d.state !== "string") return;
  const current = browserStatus();
  if (current) browserStatus.set({ ...current, install: { ...current.install, state: d.state, bytes: d.bytes, total: d.total, error: d.error ?? null } });
  if (d.state !== "downloading") void refreshBrowserStatus();
}

export function askBrowserDownload() {
  const reason = browserDownloadReason();
  if (reason) { toast("info", reason); return; }
  confirmDialog.set({
    title: "Download Nexus Chromium?",
    body: "Size: about 200 MB\nSource: Chrome for Testing\nDestination: Core's machine\n\nNexus Chromium is downloaded only after you confirm.",
    confirm: "Download",
    destructive: false,
    run: async () => {
      try {
        const install = await request<BrowserInstall>("POST", "/api/browser/install", { key: newKey() });
        const current = browserStatus();
        if (current) browserStatus.set({ ...current, install });
      } finally { await refreshBrowserStatus(); }
    },
  });
}

export function askBrowserClear() {
  confirmDialog.set({
    title: "Clear browser data?",
    body: "Delete the Nexus browser's sign-ins, cookies and history?",
    confirm: "Clear",
    destructive: true,
    run: async () => {
      await request("POST", "/api/browser/clear", { key: newKey() });
      toast("success", "Cleared the Nexus browser's data");
    },
  });
}
