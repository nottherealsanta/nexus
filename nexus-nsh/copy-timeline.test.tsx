import { describe, expect, open, test } from "nsh/test";
import { copyActionReveal, copyTurn, tableTsv } from "./src/ui/timeline";

const reply = "**Done**\n\n| **Name** | Value |\n| --- | --- |\n| [Link](https://example.test) | `x` |";

describe("turn and table copy", () => {
  test("turn boundaries, fenced backticks, and cell whitespace stay unambiguous", () => {
    const messages = [
      { role: "user", parts: [{ type: "text", text: "first" }] },
      { role: "assistant", parts: [{ type: "tool_call", id: "a", name: "bash", arguments: "```" }] },
      { role: "tool", parts: [{ type: "tool_result", call_id: "a", output: "a\nb" }] },
      { role: "assistant", parts: [{ type: "text", text: "reply" }] },
    ] as any;
    expect(copyTurn(messages).copyAll).toContain("````\n```\n````");
    expect(tableTsv({ head: [{ content: [{ type: "strong", content: [{ type: "text", text: "A\tB" }] }] }], rows: [[{ content: [{ type: "text", text: "x\ny" }] }]] })).toBe("A B\nx y");
  });
  test("footer hover exposes Copy and Copy all with the turn's raw text", async () => {
    const app = await open("./CopyTimelineFixture.tsx", { width: 1024, height: 768, platform: "web" });
    await app.waitFor("id:turn-footer");
    await app.hover("id:turn-footer");
    await app.press("id:turn-copy");
    await app.waitUntil(() => app.clipboard() === reply);
    await app.hover("id:turn-footer");
    await app.press("id:turn-copy-all");
    await app.waitUntil(() => app.clipboard()?.includes("## Tool: read") ?? false);
    expect(app.clipboard()).toBe('## User\n\nPlease inspect\n\n## Assistant\n\nBefore\n\n## Tool: read\n\n### Arguments\n\n```\n{"path":"a"}\n```\n\n### Output\n\n```\ncontents\n```\n\n## Assistant\n\n' + reply);
  });

  test("footer and table copy are hover-revealed, as in the TUI, and always reachable on touch", () => {
    for (const group of ["table", "footer"] as const) {
      expect(copyActionReveal(false, group)).toContain("opacity-0");
      expect(copyActionReveal(false, group)).toContain(`group-hover/${group}:opacity-100`);
      expect(copyActionReveal(false, group)).toContain(`group-focus-within/${group}:opacity-100`);
      expect(copyActionReveal(true, group)).toBe("");
    }
  });

  test("table copy produces plain TSV", async () => {
    const app = await open("./CopyTimelineFixture.tsx", { width: 1024, height: 768, platform: "web" });
    await app.waitFor("id:table-copy");
    await app.press("id:table-copy");
    await app.waitUntil(() => app.clipboard() === "Name\tValue\nLink\tx");
  });
});
