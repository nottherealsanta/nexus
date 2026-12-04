// The installable phone client's pure rules (plans/63-pwa-experiment.md): notification deep links, the settings
// control's visibility and the VAPID key conversion.
import { describe, expect, test } from "nsh/test";
import { pwaNotificationControl, sessionFromMessage, sessionFromSearch, urlBase64ToBytes } from "./src/pwa";

describe("phone PWA", () => {
  test("the notification control exists only in the PWA build, and only installs on a home-screen web app", () => {
    expect(pwaNotificationControl(false, true, true).visible).toBe(false);
    expect(pwaNotificationControl(true, false, true)).toEqual({ visible: true, hint: "Add to Home Screen first", canEnable: false });
    expect(pwaNotificationControl(true, true, false).visible).toBe(true);
    expect(pwaNotificationControl(true, true, false).canEnable).toBe(false);
    expect(pwaNotificationControl(true, true, true)).toEqual({ visible: true, hint: null, canEnable: true });
  });

  test("a service-worker notification click names the session it opens", () => {
    expect(sessionFromMessage({ type: "nexus.open-session", sessionId: "ses_1" })).toBe("ses_1");
    expect(sessionFromMessage({ type: "nexus.open-session", sessionId: null })).toBe(null);
    expect(sessionFromMessage({ type: "something.else", sessionId: "ses_1" })).toBe(null);
    expect(sessionFromMessage("ses_1")).toBe(null);
  });

  test("a ?session= deep link opens that session, and only that parameter", () => {
    expect(sessionFromSearch("?session=ses_2")).toBe("ses_2");
    expect(sessionFromSearch("session=ses_3")).toBe("ses_3");
    expect(sessionFromSearch("?other=1")).toBe(null);
    expect(sessionFromSearch("?session=")).toBe(null);
  });

  test("a base64url VAPID key becomes the subscription's bytes", () => {
    expect([...urlBase64ToBytes("AQID")]).toEqual([1, 2, 3]);
    expect([...urlBase64ToBytes("-_8")]).toEqual([251, 255]);
  });
});
