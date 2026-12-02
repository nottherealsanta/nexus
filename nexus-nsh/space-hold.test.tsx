import { describe, expect, test } from "nsh/test";
import { createSpaceHold, SPACE_HOLD_MS } from "./src/space-hold";

function harness(eligible = true) {
  const log: string[] = [];
  let pending: (() => void) | null = null;
  let ms = 0;
  const hold = createSpaceHold({
    eligible: () => eligible,
    start: () => log.push("start"),
    stop: () => log.push("stop"),
    setTimer: (fn, t) => { pending = fn; ms = t; return 1; },
    clearTimer: () => { pending = null; },
  });
  return { hold, log, fire: () => { const f = pending; pending = null; f?.(); }, ms: () => ms };
}
const space = { key: " ", repeat: false, modifiers: { ctrl: true } };

describe("space hold dictation", () => {
  test("holding past the delay starts and releasing stops", () => {
    const h = harness();
    h.hold.down(space);
    expect(h.hold.engaged()).toBe(true);
    expect(h.ms()).toBe(SPACE_HOLD_MS);
    h.hold.down({ key: " ", repeat: true, modifiers: { ctrl: true } });
    h.fire();
    expect(h.log).toEqual(["start"]);
    h.hold.up({ key: " " });
    expect(h.log).toEqual(["start", "stop"]);
    expect(h.hold.engaged()).toBe(false);
  });

  test("a tap never starts", () => {
    const h = harness();
    h.hold.down(space);
    h.hold.up({ key: " " });
    h.fire();
    expect(h.log).toEqual([]);
  });

  test("another key or blur ends the hold", () => {
    const h = harness();
    h.hold.down(space);
    h.fire();
    h.hold.blur();
    expect(h.log).toEqual(["start", "stop"]);
    const g = harness();
    g.hold.down(space);
    g.hold.down({ key: "a", repeat: false });
    g.fire();
    expect(g.log).toEqual([]);
  });

  test("ineligible composers and modified spaces are ignored", () => {
    const h = harness(false);
    h.hold.down(space);
    expect(h.hold.engaged()).toBe(false);
    const g = harness();
    g.hold.down({ key: " ", repeat: false });
    expect(g.hold.engaged()).toBe(false);
  });
});
