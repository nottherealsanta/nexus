// Step 60.2b: the line-range form of `edit`, from the shared scenario `edit-line-ranges.json`
// (the TUI's `tests/scenarios.rs` `edit_line_ranges` reads the same file).
import { describe, expect, test } from "nsh/test";
import scenario from "../interface/scenarios/edit-line-ranges.json";
import { detailOf } from "./src/ui/timeline";
import { approvalParts } from "./src/ui/composer";

const call = (id: string) => (scenario.messages[1].parts as any[]).find((p) => p.id === id);
const text = (lines: { text: string }[]) => lines.map((l) => l.text).join("\n");

describe("edit by line range", () => {
  test("the approval card names each range and shows the new text as + lines", () => {
    const parts = approvalParts({ ...scenario.approval, session_id: "ses_1" } as any);
    const shown = [...parts.table.flat(), ...parts.diff.map((l) => l.text)].join("\n");
    for (const fact of scenario.expect_pending) expect(shown).toContain(fact);
    expect(parts.table.map(([k]) => k)).toEqual(["path", "version"]);
    expect(parts.diff.map((l) => l.text)).toContain("+# settings");
  });

  test("the argument view stands in while the call has no result", () => {
    const lines = detailOf("edit", call("call_1").arguments, undefined, false);
    expect(text(lines)).toContain("@@ replace lines 2–3");
    expect(lines.filter((l) => l.tone === "add").map((l) => l.text)).toEqual(["+DEBUG = False", "+TIMEOUT = 30", "+RETRIES = 3"]);
  });

  test("a result diff replaces the arguments", () => {
    const res = (scenario.messages[2].parts as any[])[0];
    const lines = detailOf("edit", call("call_1").arguments, res.output, false, false, undefined, true, undefined, res.diff);
    const shown = text(lines);
    for (const fact of ["DEBUG = True", "TIMEOUT = 5", "@@ -1,5 +1,6 @@"]) expect(shown).toContain(fact);
    expect(lines.filter((l) => l.tone === "add")).toHaveLength(3);
    expect(lines.filter((l) => l.tone === "del")).toHaveLength(2);
  });

  test("old forms render as before", () => {
    const old = JSON.stringify({ path: "a.py", old_string: "x", new_string: "y\nz" });
    expect(text(detailOf("edit", old, "edited", false))).toBe("@@ a.py\n-x\n+y\n+z");
  });
});
