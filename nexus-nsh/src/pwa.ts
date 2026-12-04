// The installable phone client (experimental, plans/63-pwa-experiment.md): service-worker registration, notification
// deep links and Web Push. This module is inert in normal builds (`PWA` false) and on a page that is not the phone PWA.
import { signal } from "nsh";
import { request } from "./core/transport";
import { PWA } from "./gen/pwa";
import { measurePhoneViewportGap } from "./mobile-viewport";

export type PushPhase = "unsupported" | "install" | "off" | "denied" | "on" | "working" | "error";
/** What the settings control shows: the PWA build with no standalone mode says "install", not "off". */
export const pushPhase = signal<PushPhase>("off");
/** The last push action's result or failure, as one line. */
export const pushMessage = signal<string | null>(null);

type OpenSession = (sessionId: string) => void;

type PushSubscriptionLike = { endpoint: string; toJSON(): unknown; unsubscribe(): Promise<boolean> };
type RegistrationLike = {
  pushManager: {
    getSubscription(): Promise<PushSubscriptionLike | null>;
    subscribe(options: { userVisibleOnly: boolean; applicationServerKey: Uint8Array }): Promise<PushSubscriptionLike>;
  };
};
type ServiceWorkerLike = {
  register(url: string, options: { scope: string }): Promise<unknown>;
  ready: Promise<unknown>;
  getRegistration(scope: string): Promise<RegistrationLike | undefined>;
  addEventListener?(type: string, listener: (event: { data: unknown }) => void): void;
};
type WebRoot = {
  navigator?: { serviceWorker?: ServiceWorkerLike; standalone?: boolean };
  Notification?: { permission: string; requestPermission(): Promise<string> };
  PushManager?: unknown;
  location?: { search?: string };
  matchMedia?: (query: string) => { matches: boolean };
};
const web = () => globalThis as unknown as WebRoot;

/** `display-mode: standalone` or iOS's `navigator.standalone`: the app was opened from the home screen. */
export function isStandalone(): boolean {
  try { return !!web().matchMedia?.("(display-mode: standalone)")?.matches || web().navigator?.standalone === true; } catch { return false; }
}

/** The browser has the three APIs Web Push needs. iOS only exposes them to a home-screen web app. */
export function pwaSupported(): boolean {
  const root = web();
  return !!root.navigator?.serviceWorker && typeof root.PushManager !== "undefined" && typeof root.Notification !== "undefined";
}

/**
 * What the Settings control offers. It exists only in the PWA build; outside standalone it explains the install step
 * instead of subscribing (iOS refuses Web Push in a Safari tab).
 */
export function pwaNotificationControl(pwa: boolean, standalone: boolean, supported: boolean): { visible: boolean; hint: string | null; canEnable: boolean } {
  if (!pwa) return { visible: false, hint: null, canEnable: false };
  if (!supported) return { visible: true, hint: "This browser cannot show push notifications.", canEnable: false };
  if (!standalone) return { visible: true, hint: "Add to Home Screen first", canEnable: false };
  return { visible: true, hint: null, canEnable: true };
}

/** A session id from a `?session=` deep link (a notification opened the app), or null. */
export function sessionFromSearch(search: string): string | null {
  try {
    const q = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
    const id = (q.get("session") ?? "").trim();
    return id || null;
  } catch { return null; }
}

/** A session id from the service worker's `nexus.open-session` message, or null for any other message. */
export function sessionFromMessage(data: unknown): string | null {
  if (!data || typeof data !== "object") return null;
  const message = data as { type?: unknown; sessionId?: unknown };
  return message.type === "nexus.open-session" && typeof message.sessionId === "string" && message.sessionId ? message.sessionId : null;
}

/** base64url (the VAPID key Core serves) as the bytes `pushManager.subscribe` takes. */
export function urlBase64ToBytes(text: string): Uint8Array {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  const clean = text.replace(/=+$/, "").replace(/-/g, "+").replace(/_/g, "/");
  const out: number[] = [];
  let bits = 0;
  let value = 0;
  for (const ch of clean) {
    const index = alphabet.indexOf(ch);
    if (index < 0) continue;
    value = (value << 6) | index;
    bits += 6;
    if (bits >= 8) { bits -= 8; out.push((value >> bits) & 255); }
  }
  return new Uint8Array(out);
}

async function registration(): Promise<RegistrationLike> {
  const workers = web().navigator!.serviceWorker!;
  const reg = await workers.register("/sw.js", { scope: "/" });
  // Ready resolves once the new worker controls the page, so a subscription made now is not thrown away.
  await workers.ready;
  return (await workers.getRegistration("/")) ?? (reg as RegistrationLike);
}

/** Read whether this install already subscribes, for the settings control. */
export async function refreshPush(): Promise<void> {
  if (!PWA) return;
  if (!pwaSupported()) { pushPhase.set("unsupported"); return; }
  if (!isStandalone()) { pushPhase.set("install"); return; }
  if (web().Notification?.permission === "denied") { pushPhase.set("denied"); return; }
  try {
    const reg = await web().navigator!.serviceWorker!.getRegistration("/");
    const subscription = await reg?.pushManager.getSubscription();
    pushPhase.set(subscription ? "on" : "off");
  } catch { pushPhase.set("off"); }
}

/** Ask permission and subscribe. Must run from a user gesture (iOS requirement). */
export async function enablePush(): Promise<void> {
  if (!PWA) return;
  pushMessage.set(null);
  if (!pwaSupported()) { pushPhase.set("unsupported"); return; }
  if (!isStandalone()) { pushPhase.set("install"); return; }
  pushPhase.set("working");
  try {
    const permission = await web().Notification!.requestPermission();
    if (permission !== "granted") { pushPhase.set(permission === "denied" ? "denied" : "off"); return; }
    const reg = await registration();
    const { publicKey } = await request<{ publicKey: string }>("GET", "/api/push/vapid");
    const existing = await reg.pushManager.getSubscription();
    const subscription = existing ?? await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: urlBase64ToBytes(publicKey) });
    await request("POST", "/api/push/subscriptions", { body: subscription.toJSON() });
    pushPhase.set("on");
    pushMessage.set("Notifications are on for this device.");
  } catch (e) {
    pushPhase.set("error");
    pushMessage.set(e instanceof Error ? e.message : String(e));
  }
}

/** Unsubscribe and tell Core to forget the endpoint. */
export async function disablePush(): Promise<void> {
  if (!PWA) return;
  pushMessage.set(null);
  pushPhase.set("working");
  try {
    const reg = await web().navigator!.serviceWorker!.getRegistration("/");
    const subscription = await reg?.pushManager.getSubscription();
    if (subscription) {
      await request("DELETE", "/api/push/subscriptions", { body: { endpoint: subscription.endpoint } });
      await subscription.unsubscribe();
    }
    pushPhase.set("off");
  } catch (e) {
    pushPhase.set("error");
    pushMessage.set(e instanceof Error ? e.message : String(e));
  }
}

/** Ask Core to send one push through the same path a real notification takes. */
export async function sendTestPush(): Promise<void> {
  pushMessage.set(null);
  try {
    const result = await request<{ sent: number; failed: number }>("POST", "/api/push/test");
    pushMessage.set(`Test push: ${result.sent} sent, ${result.failed} failed.`);
  } catch (e) {
    pushMessage.set(e instanceof Error ? e.message : String(e));
  }
}

/**
 * PWA startup: register the service worker, follow its notification messages, and open a `?session=` deep link.
 * Called once by App; it does nothing outside the PWA build.
 */
let installed = false;
export function installPwa(open: OpenSession): void {
  if (!PWA || installed) return;
  installed = true;
  const workers = web().navigator?.serviceWorker;
  if (workers) {
    workers.register("/sw.js", { scope: "/" }).then(() => { void refreshPush(); }).catch(() => {});
    workers.addEventListener?.("message", (event) => {
      const id = sessionFromMessage(event.data);
      if (id) open(id);
    });
  }
  const search = web().location?.search ?? "";
  const linked = sessionFromSearch(search);
  if (linked) setTimeout(() => open(linked), 0);
  // Record the at-rest phantom keyboard height once layout has settled (and keep it current across rotation).
  measurePhoneViewportGap();
  setTimeout(measurePhoneViewportGap, 0);
  setInterval(measurePhoneViewportGap, 1000);
  void refreshPush();
}
