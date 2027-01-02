# 101 — Nexus as one assistant for everything

State: **order of work decided** (2027-01-02); reporting back and one-off reminders are on `main` and wait for the trial below.
Areas are still a proposal. Direction (user, 2027-01-01): Nexus becomes the
gateway for all kinds of agents, not only coding agents. WhatsApp is tied to the Manager. From WhatsApp the user wants
to order food, ask about their finances, or ask what happened to an Amazon order. Builds on
[87](complete/87-manager-one-assistant.md) (one assistant) and [97](97-manager-full-tools.md) (full tools).

## Decided (user, 2027-01-01): General and named agents

1. **General is the first entry on the project rail**, diamond-shaped. It is not a project: it cannot be moved, renamed
   or removed. Clicking it shows all General sessions. This reverses the decision of 2026-12-16 that General is not a
   rail entry; Rune had one before (`nexus-rune` `5d9f1ed`, removed in `aab6ec5`).
2. **Agents have names and characters.** Some are sassy, some funny, by their system prompt.

   | Agent | For |
   | --- | --- |
   | **Nex** | manages coding sessions (today's Manager) |
   | **Annie** | personal assistant for general things |
   | **Knuth** | WhatsApp |

3. **An agent is a Markdown file**, and the user can add more.
4. **Each agent has memory.**

How it is built: [plan 103](103-named-agents.md).

A character never changes what an agent may do: its tools, its limits and the yes before a commit are set outside the
character text and enforced by Core.

## The idea

**You talk to one assistant. It has many doors, and it runs many areas of work.**

```mermaid
flowchart LR
  V[Voice] --> M[Manager]
  D[Desktop] --> M
  W[WhatsApp] --> M
  M --> C[Coding]
  M --> F[Food]
  M --> O[Shopping]
  M --> Y[Money]
```

- **Doors** are ways to reach the Manager. WhatsApp is one more door, not a product of its own: the same conversation,
  memory and confirmations. A door only carries messages and knows who is speaking.
- **The Manager** is the one the user talks to. It understands, answers small things itself, hands work to an area,
  asks for approval, and reports back.
- **Areas** are where work happens. Coding is the first and is already built. Food, shopping and money are further ones.

**When an agent acts without being spoken to** is its own part: routines, built on automations
([104](104-routines.md)). An agent messages the user first only for what the user asked for.

## An area is a project that is not about code

A Nexus project is already a folder with instructions, connections, agents, automations and sessions. That is what an
area needs, so this may take little new machinery:

| A coding project has | The Food area has |
| --- | --- |
| a repository | a folder for notes, such as usual orders and addresses |
| `AGENTS.md`: how we work here | how the user likes to order, budget, allergies |
| its own MCP servers (`.mcp.json`) | Swiggy, Zomato |
| its own agents, skills and model | a food agent with only those tools |
| sessions the Manager starts and follows | the same |
| scheduled automations | "every Sunday, suggest groceries" |

**Any agent can do the work of an area:** a Nexus agent, or later an outside one. The Manager and the user deal with the
area, not with what runs inside it. That is what "gateway for all kinds of agents" means here.

**Why areas, and not one Manager holding every connection:** an agent that can read web pages, see bank data and send
messages can be tricked by a page into sending the bank data. If the food agent never has the money connection, that
cannot happen. It is also cheaper and more accurate, and gives one place to set rules and to switch something off.

## Look, prepare, commit

Every action in every area is one of three kinds. The rule is the same everywhere, whichever door the request came from.

| Kind | Examples | Rule |
| --- | --- | --- |
| **Look** | search restaurants, read an order email, see holdings | do it |
| **Prepare** | fill a cart, write a draft | do it, and show the result |
| **Commit** | place an order, pay, send, cancel, delete, trade | show exactly what, to whom and how much; do it only after a yes to that |

Core enforces this per connection, by listing which of its tools commit. A tool nobody has sorted counts as commit. Some
are switched off entirely: trading, for example.

## The user's three examples

Checked 2027-01-01 from the providers' pages; none tried yet.

| Request | Connection | Open |
| --- | --- | --- |
| Order food | [Swiggy](https://github.com/Swiggy/swiggy-mcp-server-manifest) and [Zomato](https://mcp-server.zomato.com/) have official MCP servers | Swiggy takes cash on delivery only. Whether sign-in works from Nexus |
| What happened to my Amazon order | Order emails through [Google's Gmail MCP server](https://developers.google.com/workspace/gmail/api/guides/configure-mcp-server) | That server can also send and delete mail: allow reading only. No official Amazon connection was looked for yet; the signed-in browser is the fallback |
| My finances | Investments: [Zerodha's official server](https://github.com/zerodha/kite-mcp-server), if the user has an account there | It can also trade: allow reading only. Bank accounts: nothing official looked for yet; bank emails may be enough |

The phone ([100](100-phone.md)) is the last resort, for apps with no connection and no website.

## What is missing in Nexus

1. **Hearing back.** The Manager answers only when spoken to. If it hands "order dinner" to an area, nobody tells the
   user that the cart is ready. It must be able to report when the work it was given is done or needs a yes, through
   the door the request came from. Everything here depends on this.
2. **Look, prepare, commit** in Core, per connection tool. Today there is a pattern check for risky calls and a yes.
3. **A closed agent:** one that has only its area's tools. Today every project session can also get a shell, files and
   workspace controls. The restricted session being built for WhatsApp groups is the first version of this.
4. **Areas in the interface**, beside projects, each with its connections, rules and an off switch.

## WhatsApp in this picture

- The user's direct chat is the Manager. Built ([98](98-whatsapp.md)).
- Groups and approved people are **guests**. They talk to a closed agent that knows only that chat. The Manager can read
  what was said there, and the user can ask it.
- The bridge stays a separate small program: it can break or be banned without harming Nexus.

## Order of work

One plan for what is left here, in [103](103-named-agents.md) and in [104](104-routines.md) (2027-01-02; the user left the
call to the orchestrator). Tickets on the Board in brackets.

- [x] 1. Land what is in flight: [tickets](102-tickets.md), WhatsApp groups ([98](98-whatsapp.md)), named agents
      ([103](103-named-agents.md)) and routines ([104](104-routines.md)). On `main` since 2027-01-02.
- [x] 2. Reporting back (103, step 4; NEX-5) and one-off reminders (104, step 5; NEX-6). On `main` 2027-01-02.
- [ ] 3. **The trial**, one day on the everyday Nexus (below). It replaces the umbrella week.
- [ ] 4. WhatsApp joins the Nexus the user uses every day (NEX-3): after one clean trial day, with automatic start, restart
      after a crash and an off switch, and after asking the user. The test Nexus cannot see his everyday sessions, so
      reports become really useful only then. Moved 2027-01-02 at the user's request, before the trial day; trials of
      step 2 therefore run on the everyday Nexus now. Off switch: `nexus whatsapp stop`. The user still has to try it.
- [ ] 5. Annie, read-only (NEX-7): meetings (no account needed), calendar, order emails, then location. Before calendar and
      email, each connection is limited to chosen agents; today the `connections` toolbox gives an agent all of them.
      Google can grant read-only access, so sending and deleting are impossible at the source. Needs the user's sign-in.
- [ ] 6. Passing a friend's question on (103, step 5b; NEX-5), after messaging someone first (98, A5; NEX-2).
- [ ] 7. Look, prepare, commit (NEX-8), before the first area that can commit. Food is left out for now (user,
      2027-01-01).
- [ ] 8. Areas in Rune, then money, read-only (NEX-11).

Any time: agents in Rune (103, step 8; NEX-10). Separate: voice (103, step 6; NEX-9), which first needs a speed test with
real models.

### The trial

From WhatsApp: "Ask Nex to do X in project Y and tell me when it is done or needs me", and "Remind me at 5 to call Ravi".
Chosen because in the 30 days before, the user asked to be told or reminded in 28 messages, about 19 of them on coding
(approximate). It passes when, in one day:

- [ ] A finished job sends one message.
- [ ] A job with a question sends it; the user answers "2" and the work continues.
- [ ] A risky command is shown in full, and one yes runs only that command.
- [x] The reminder comes once, at its time (2027-01-02, on WhatsApp and the desktop).
- [ ] A restart of Core or of the bridge loses and repeats nothing (tested on a scratch Core, not yet with the real bridge).
- [ ] A friend in a group can neither trigger nor see any of it.

## Choices for the user

1. May the Manager message the user when work they asked for is done or needs a yes? The whole idea needs it.
   **Answered (2027-01-01): yes, when the user asked for it.** That includes things to watch for ([104](104-routines.md)).
2. Which area comes first? **Answered (2027-01-01): not food for now;** the umbrella reminder was first. Since 2027-01-02 the
   trial above comes first.

Answered by the user (2027-01-01), see [103](103-named-agents.md): agents know each other and hand work over; memories are
not shared; Nex answers by voice at the computer.

Recommended and assumed unless the user objects: no extra limits on WhatsApp beyond the yes for every commit and an off
switch. With named agents, "one shared conversation across all doors" becomes one conversation per agent.

## Found on the way

- Fixed 2027-01-01: a second Core on the same machine with a local `[web] search_url` deleted the shared `nexus-search`
  container, which left the user's search down. Each home other than `~/.nexus` now names its own
  (`nx-tools/src/searchservice.rs`).
