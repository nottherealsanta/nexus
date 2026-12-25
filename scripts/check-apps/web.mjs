// Driving the Rune web app. It draws on a canvas, so controls are found in its accessibility tree
// (`[data-rune-a11y]`) by role and name; outcomes are read from Core and from that tree.
import { sleep } from "./env.mjs";

// Console errors that are not defects, each with the reason.
const ALLOWED = [
  // The browser asks for /favicon.ico by itself; the web build ships none.
  (entry) => /status of 404/.test(entry.text) && entry.url.endsWith("/favicon.ico"),
];

export async function openApp(browser, env, { width, height = 900, phone = false }) {
  const context = await browser.newContext({
    viewport: { width, height }, colorScheme: "dark", hasTouch: phone,
    ...(phone && browser.browserType().name() === "chromium" ? { isMobile: true } : {}),
  });
  const page = await context.newPage();
  const errors = [];
  const report = (text, url = "") => {
    const entry = { text: text.slice(0, 400), url };
    if (!ALLOWED.some((allowed) => allowed(entry))) errors.push(`${entry.text}${url ? ` (${url})` : ""}`);
  };
  page.on("console", (message) => {
    if (message.type() === "error" || message.text().includes("panicked at")) report(message.text(), message.location().url);
  });
  page.on("pageerror", (error) => report(`page error: ${error}`));
  page.on("crash", () => report("the page crashed"));

  const tree = page.locator("[data-rune-a11y]");
  const role = (name, options = {}) => tree.getByRole(name, options);

  const app = {
    page, context, phone, errors, tree, role,
    async text() {
      return tree.ariaSnapshot({ timeout: 5000 }).catch(() => "");
    },
    async until(check, what, seconds = 20) {
      const end = Date.now() + seconds * 1000;
      for (;;) {
        const value = await check();
        if (value) return value;
        const panic = errors.find((error) => error.includes("panicked at") || error.startsWith("page error"));
        if (panic) throw new Error(`while waiting for ${what}: ${panic}`);
        if (Date.now() > end) throw new Error(`timed out after ${seconds}s waiting for ${what}`);
        await sleep(150);
      }
    },
    async sees(needle, seconds) {
      await app.until(async () => (await app.text()).includes(needle), `"${needle}" on screen`, seconds);
    },
    async box(locator, what, seconds = 15) {
      return app.until(async () => (await locator.count()) ? locator.first().boundingBox({ timeout: 1000 }).catch(() => null) : null, what, seconds);
    },
    async press(locator, what, options = {}) {
      const box = await app.box(locator, what);
      const x = box.x + box.width / 2;
      const y = box.y + box.height / 2;
      if (phone && !options.button) await page.touchscreen.tap(x, y);
      else await page.mouse.click(x, y, options);
      await sleep(300);
    },
    async click(name, kind = "button", options) {
      await app.press(role(kind, typeof name === "string" ? { name, exact: true } : { name }), `the ${kind} ${name}`, options);
    },
    async load() {
      await page.goto(env.url);
      await app.ready();
    },
    async reload() {
      await page.reload();
      await app.ready();
    },
    async ready() {
      await app.until(async () => (await role("button", { name: /^(New session|Back to Sessions)$/ }).count()) > 0, "the app to draw", 30);
    },
    async openSession(title) {
      if (!phone) return app.press(tree.getByText(title, { exact: true }), `the session "${title}" in the sidebar`);
      if (await role("button", { name: "Back to Sessions" }).count()) await app.click("Back to Sessions");
      await app.click(new RegExp(`^${title}, `));
    },
    async newSession() {
      if (phone && (await role("button", { name: "Back to Sessions" }).count())) await app.click("Back to Sessions");
      await app.press(role("button", { name: "New session", exact: true }), "New session");
      await app.until(async () => (await role("button", { name: "Send message" }).count()) > 0, "the new session's composer");
    },
    async type(message) {
      // A focused field leaves the tree (typing goes to Rune's hidden input), so it is pressed only if listed.
      const field = role("textbox", { name: "Message", exact: true });
      if (await field.count()) await app.press(field, "the composer");
      await page.keyboard.type(message);
      await sleep(250);
    },
    async send(message) {
      await app.type(message);
      if (phone) await app.click("Send message");
      else await page.keyboard.press("Enter");
    },
    async queue(message) {
      await app.type(message);
      if (!phone) return page.keyboard.press("Tab");
      await app.click("Send message", "button", { button: "right" });
      await app.click("Queue");
    },
    // Whether the pixels under `locator` show a drawing: `ink` differ from the background, `colored` are saturated.
    async pixels(locator, what) {
      const clip = await app.box(locator, what);
      const png = (await page.screenshot({ clip })).toString("base64");
      return page.evaluate(async (data) => {
        const bitmap = await createImageBitmap(await (await fetch(`data:image/png;base64,${data}`)).blob());
        const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
        const paint = canvas.getContext("2d");
        paint.drawImage(bitmap, 0, 0);
        const rgba = paint.getImageData(0, 0, bitmap.width, bitmap.height).data;
        let ink = 0;
        let colored = 0;
        const total = bitmap.width * bitmap.height;
        for (let i = 0; i < rgba.length; i += 4) {
          const [r, g, b] = [rgba[i], rgba[i + 1], rgba[i + 2]];
          if (Math.abs(r - rgba[0]) + Math.abs(g - rgba[1]) + Math.abs(b - rgba[2]) > 12) ink++;
          if (Math.max(r, g, b) - Math.min(r, g, b) > 50) colored++;
        }
        return { ink: ink / total, colored: colored / total };
      }, png);
    },
  };
  return app;
}
