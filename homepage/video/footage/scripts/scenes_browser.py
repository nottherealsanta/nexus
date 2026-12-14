"""Scene 6 (browser + page comments): the scripted steps and the demo pricing page.

`browser` records the agent driving the page; `browser_comment` warms that turn up, then a page comment arrives
(setups.browser_comment posts what the annotate overlay posts) and the agent fixes the button.
"""
from scenes import Step, all_results, tool  # noqa: F401

BROWSER_PORT = 47921
BROWSER_URL = f"http://127.0.0.1:{BROWSER_PORT}/"
BROWSER_NAV = f"""new_tab({BROWSER_URL!r})
wait_for_load()
print(page_info())
"""
BROWSER_CLICK = """import time
time.sleep(1.5)
r = js("(() => { const b = document.querySelector('#yearly').getBoundingClientRect(); return [b.x + b.width / 2, b.y + b.height / 2]; })()")
click_at_xy(r[0], r[1])
time.sleep(0.8)
print(js("document.querySelector('#pro-price').textContent"))
"""
BROWSER_RELOAD = f"""goto_url({BROWSER_URL!r})
wait_for_load()
print(js("getComputedStyle(document.querySelector('#choose-pro')).fontSize"))
"""
BROWSER_FIX = """*** Begin Patch
*** Update File: styles.css
@@
 .cta {
-  font-size: 11px;
-  padding: 4px 10px;
+  font-size: 20px;
+  font-weight: 700;
+  padding: 16px 40px;
+  width: 100%;
   border: 0; border-radius: 8px; background: #5b5bf0; color: #fff; cursor: pointer;
 }
*** End Patch"""


def browser_step(req, n: int) -> Step:
    """Turn 1 (n 0-3): open the page, click, screenshot. After the page comment (n 4-8): read the rule, patch, reload, look."""
    if n == 0:
        return Step(think="Open the local page, switch the pricing to yearly, then take a screenshot to see how it looks.",
                    text="Opening the pricing page and trying the yearly toggle.", pause_before=0.5,
                    calls=[tool("browser_exec", code=BROWSER_NAV)])
    if n == 1:
        return Step(text="Loaded. Switching to yearly billing.", pause_before=0.3, calls=[tool("browser_exec", code=BROWSER_CLICK)])
    if n == 2:
        return Step(think="Capture the page after the click.", calls=[tool("browser_screenshot", max_dim=1200)], pause_before=0.6)
    if n == 3:
        return Step(text="The yearly toggle works: Pro drops to $15 a month, billed annually.", text_chunk=3, text_delay=0.04,
                    pause_before=0.3)
    if n == 4:
        return Step(think="The comment points at `.cta` on the Pro card: 11px text and 4px padding. Look at the rule before changing it.",
                    text="Agreed, that button is easy to miss. Checking its style.", pause_before=0.8,
                    calls=[tool("grep", pattern="cta", path="styles.css")])
    if n == 5:
        return Step(think="Make it a full-width, 20px, bold primary action.", text="Making it bigger and full width.",
                    calls=[tool("patch", patch=BROWSER_FIX)], pause_before=0.4)
    if n == 6:
        return Step(think="Reload the page and check the result.", calls=[tool("browser_exec", code=BROWSER_RELOAD)], pause_before=0.4)
    if n == 7:
        return Step(calls=[tool("browser_screenshot", max_dim=1200)], pause_before=0.6)
    return Step(text="Done: the button is now 20px bold with 16px of padding and spans the card.",
                text_chunk=3, text_delay=0.04, pause_before=0.3)


BROWSER_FILES = {
        "index.html": """<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Acme Pricing</title>
<link rel="stylesheet" href="styles.css"></head>
<body>
<header><b>acme</b><nav>Product &nbsp; Docs &nbsp; Pricing</nav></header>
<main>
  <h1>Simple pricing</h1>
  <p class="sub">Pick a plan. Change it any time.</p>
  <div class="toggle"><button id="monthly" class="on">Monthly</button><button id="yearly">Yearly <i>-20%</i></button></div>
  <section class="cards">
    <article class="card"><h2>Starter</h2><p class="price">$0</p><ul><li>1 project</li><li>Community support</li></ul>
      <button class="cta ghost">Start free</button></article>
    <article class="card hot"><h2>Pro</h2><p class="price"><span id="pro-price">$19</span><small>/mo</small></p>
      <ul><li>Unlimited projects</li><li>Priority support</li></ul>
      <button class="cta" id="choose-pro">Choose plan</button></article>
    <article class="card"><h2>Team</h2><p class="price">$49<small>/mo</small></p><ul><li>SSO</li><li>Audit log</li></ul>
      <button class="cta ghost">Contact us</button></article>
  </section>
</main>
<script>
const pro = document.querySelector('#pro-price'), yearly = document.querySelector('#yearly'), monthly = document.querySelector('#monthly');
function plan(p) { localStorage.plan = p; pro.textContent = p === 'yearly' ? '$15' : '$19'; yearly.classList.toggle('on', p === 'yearly'); monthly.classList.toggle('on', p !== 'yearly'); }
yearly.onclick = () => plan('yearly'); monthly.onclick = () => plan('monthly');
plan(localStorage.plan || 'monthly');
</script>
</body></html>
""",
        "styles.css": """* { box-sizing: border-box; }
html { color-scheme: dark; }
body { margin: 0; font-family: -apple-system, 'Helvetica Neue', Arial, sans-serif; background: #0b0b0b; color: #f2f3f5; }
header { display: flex; justify-content: space-between; padding: 18px 48px; background: #121212; border-bottom: 1px solid #262626; }
main { max-width: 980px; margin: 0 auto; padding: 40px 24px; text-align: center; }
h1 { font-size: 40px; margin: 8px 0; }
.sub { color: #9aa1ab; margin: 0 0 24px; }
.toggle { display: inline-flex; background: #1e1e1e; border: 1px solid #2c2c2c; border-radius: 999px; padding: 4px; margin-bottom: 32px; }
.toggle button { border: 0; background: none; color: #a9b0ba; padding: 8px 18px; border-radius: 999px; font-size: 15px; cursor: pointer; }
.toggle button.on { background: #2f2f2f; color: #fff; box-shadow: 0 1px 3px rgba(0,0,0,.5); }
.toggle i { color: #8fc46a; font-style: normal; font-size: 12px; }
.cards { display: grid; grid-template-columns: repeat(3, 1fr); gap: 20px; }
.card { background: #161616; border: 1px solid #282828; border-radius: 14px; padding: 28px 24px; text-align: left; }
.card.hot { border-color: #5b5bf0; box-shadow: 0 8px 28px rgba(91,91,240,.25); }
.card h2 { margin: 0; font-size: 18px; }
.price { font-size: 44px; font-weight: 700; margin: 12px 0; }
.price small { font-size: 16px; color: #9aa1ab; font-weight: 400; }
ul { padding-left: 18px; color: #b3b9c2; line-height: 1.9; margin: 0 0 24px; }
.cta {
  font-size: 11px;
  padding: 4px 10px;
  border: 0; border-radius: 8px; background: #5b5bf0; color: #fff; cursor: pointer;
}
.cta.ghost { background: #24262e; color: #c7cbff; }
""",
        "README.md": "# acme-pricing\n\nStatic pricing page. Served on http://127.0.0.1:%d/.\n" % BROWSER_PORT,
}
