// System notifications (macOS, iOS, web) through nsh's `Notifications`.
// Shown for sessions out of view, or for any session while the app is not in front;
// presses open the session. Best effort: no permission or no platform support stays silent.
import { Notifications, lifecycle } from "nsh";
import { PWA } from "./gen/pwa";

type Open = (sessionId: string) => void;
type Kind = "finished" | "input";

let asked = false;
async function allowed(): Promise<boolean> {
  let state = await Notifications.permission();
  if (state === "default" && !asked) {
    asked = true;
    state = await Notifications.requestPermission();
  }
  return state === "granted";
}

export function listenNotificationPresses(open: Open) {
  try {
    Notifications.on("press", ({ id }) => {
      const sessionId = id.slice(id.indexOf(":") + 1);
      if (sessionId) open(sessionId);
    });
  } catch { /* the notifications capability or platform is missing */ }
}

/** An automation's notification (docs/automations.md): skipped while its run is in front; a press opens the run. */
export async function notifyAutomation(title: string, message: string, sessionId: string | null, viewedId: string | null) {
  try {
    // The installable phone client gets finished/input notifications from Core push instead (plans/63).
    if (PWA) return;
    if (lifecycle() === "active" && sessionId && viewedId === sessionId) return;
    if (!(await allowed())) return;
    await Notifications.show({ id: `automation-${Date.now()}:${sessionId ?? ""}`, title: title || "Nexus", body: message });
  } catch { /* notifications are optional */ }
}

export async function notifySession(kind: Kind, sessionId: string, title: string, viewedId: string | null) {
  try {
    // The installable phone client gets finished/input notifications from Core push instead (plans/63).
    if (PWA) return;
    if (lifecycle() === "active" && viewedId === sessionId) return;
    if (!(await allowed())) return;
    await Notifications.show({
      id: `${kind}:${sessionId}`,
      title: title || "Nexus",
      body: kind === "input" ? "Needs your input" : "Finished",
    });
  } catch { /* notifications are optional */ }
}
