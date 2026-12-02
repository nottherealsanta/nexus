// Seed with e2e/seed.mjs, then check switching between a draft and a populated session.
// node e2e/tab-return.mjs <host-url> <project-id> <session-id> <output-directory>
import { chromium } from "playwright";
import fs from "node:fs";
import path from "node:path";

const [url, project, sid, out] = process.argv.slice(2);
fs.mkdirSync(out, { recursive: true });
const browser = await chromium.launch({ channel: "chrome" });
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  const id = (value) => page.locator(`[data-testid="${value}"]`);
  await page.goto(url);
  await id("header").waitFor();
  await page.waitForTimeout(1000);
  if (await id("onboarding-skip").isVisible()) await id("onboarding-skip").click();
  await id(`rail-project-${project}`).click();
  await id(`session-${sid}`).click();
  await id("timeline").waitFor();
  const prompt = "Run the full scenario review and finish with the timeline notes.";
  await page.getByText(prompt, { exact: true }).first().waitFor();
  await id("new-session-tab-add").click();
  await id("new-session-tab").waitFor();
  await page.screenshot({ path: path.join(out, "nsh-new-tab.png") });
  await id(`session-tab-${sid}`).click();
  await id("timeline").waitFor();
  await page.getByText(prompt, { exact: true }).first().waitFor();
  if (!await id("new-session-tab").isVisible()) throw new Error("Empty new-session tab disappeared");
  await page.screenshot({ path: path.join(out, "nsh-return.png") });
  await id("new-session-tab").click();
  await id("timeline").waitFor({ state: "hidden" });
  console.log("PASS: new tab stays open, previous timeline restores, new tab reopens");
} finally {
  await browser.close();
}
