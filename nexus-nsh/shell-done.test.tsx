import { expect, open, test } from "nsh/test";

test("background shell details stay hidden until clicked", async () => {
  const app = await open("./ShellDoneFixture.tsx", {
    network: { "GET */api/*": { body: {} } }, width: 1200, height: 900, platform: "web",
  });
  await app.waitFor("id:background-shell-done");
  const shown = app.texts().join("\n");
  expect(shown).toContain("Background Shell Done");
  expect(shown).not.toContain("cargo test");
  expect(shown).not.toContain("show full output");
  await app.screenshot("/private/tmp/nexus-shell-done-collapsed.png");
  await app.press("id:background-shell-done");
  await app.waitFor("id:context-detail");
  expect(app.texts().join("\n")).toContain("cd nexus-tui && cargo test");
  await app.screenshot("/private/tmp/nexus-shell-done-open.png");
});
