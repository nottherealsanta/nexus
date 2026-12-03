// A subagent card mounts before its child session and result arrive. As Core reports them, the same card must gain
// its spinner, background badge, model/time metadata, become clickable and settle to done (TUI parity).
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";
import { spinner } from "./src/gen/theme";
const spinnerFrames: readonly string[] = spinner.subagent;

const network = { "GET */api/*": { body: {} } };

describe("live subagent card on desktop", () => {
  test("the mounted card follows the child and result, then opens the child", async () => {
    const app = await open("./ChildCardLiveFixture.tsx", { network, width: 1200, height: 800, platform: "web", clock: {} });
    await app.waitFor("id:child-card");

    // Before any child or result: no metadata, badge, spinner or navigation.
    expect(app.shows("id:child-meta")).toBe(false);
    expect(app.texts().join("\n")).not.toContain("Background");
    expect(app.enabled("id:child-card")).toBe(false);
    expect(app.texts().some((text) => spinnerFrames.includes(text))).toBe(false);

    // The child session arrives: running spinner, model and effort, elapsed time, and it can now be opened.
    await app.press("id:fixture-child");
    await app.waitFor("id:child-meta");
    expect(app.enabled("id:child-card")).toBe(true);
    expect(app.texts().find((text) => text.includes("scripted/m/high"))).toMatch(/scripted\/m\/high · \d+(?:\.\d+)?s/);
    await app.waitUntil(() => app.texts().some((text) => spinnerFrames.includes(text)));

    // The background start result arrives on the same card.
    await app.press("id:fixture-result");
    await app.waitFor("text:Background");
    expect(app.shows("id:child-outcome")).toBe(false);

    // The elapsed time advances even without another Core event.
    const meta = () => app.texts().find((text) => text.includes("scripted/m/high"));
    const beforeTick = meta();
    await app.clock!.fastForward(2000);
    await app.press("id:fixture-tick");
    await app.waitUntil(() => !!meta() && meta() !== beforeTick);

    // The child stops: the spinner settles to done.
    await app.press("id:fixture-idle");
    await app.waitFor("text:⣿");
    expect(app.texts().some((text) => spinnerFrames.includes(text))).toBe(false);

    // The press reads the child that arrived after mounting.
    await app.press("id:child-card");
    await app.waitFor("text:ses_child");
  });
});
