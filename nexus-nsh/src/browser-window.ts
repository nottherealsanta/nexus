import { signal } from "nsh";
import { request } from "./core/transport";

/** The Nexus browser's window, as `GET /api/browser` and `browser.window` report it. */
export type BrowserWindowState = "stopped" | "minimized" | "normal" | "headless";
const STATES: BrowserWindowState[] = ["stopped", "minimized", "normal", "headless"];

export const browserWindow = signal<BrowserWindowState | null>(null);
export const browserExtension = signal<boolean>(false);
export const browserExtensionConnected = signal<boolean>(false);

/** Fold `GET /api/browser` or a `browser.window` event into the signals. */
export function receiveBrowserWindow(data: unknown): void {
  const d = data as { window?: unknown; extension?: unknown; extension_connected?: unknown } | null;
  if (!d) return;
  if (typeof d.window === "string" && (STATES as string[]).includes(d.window)) browserWindow.set(d.window as BrowserWindowState);
  if (typeof d.extension === "boolean") browserExtension.set(d.extension);
  if (typeof d.extension_connected === "boolean") browserExtensionConnected.set(d.extension_connected);
}

/** Read the current window state; a failure leaves the last known state in place. */
export async function refreshBrowserWindow(): Promise<void> {
  try {
    receiveBrowserWindow(await request("GET", "/api/browser"));
  } catch { /* an older Core has no window state */ }
}
