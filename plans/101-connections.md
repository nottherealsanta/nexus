# 101 — Nexus as one assistant for everything

State: **being designed** (2027-01-01). The user decided on General and named agents (below); the rest is still a
proposal. Direction (user, 2027-01-01): Nexus becomes the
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

- [x] 1. Land what is in flight: [tickets](102-tickets.md), WhatsApp groups ([98](98-whatsapp.md)), named agents
      ([103](103-named-agents.md)) and routines ([104](104-routines.md)). On `main` since 2027-01-02.
- [ ] 2. **The umbrella reminder, end to end** on the test Nexus ([104](104-routines.md)): Annie, one routine, one WhatsApp
      message. It tests the whole chain without money or a new account.
- [ ] 3. Read-only: calendar, then orders and deliveries from email.
- [ ] 4. Look, prepare, commit (2 above), before the first area that can commit. Food is left out for now (user,
      2027-01-01).
- [ ] 5. WhatsApp joins the Nexus the user uses every day, after some days without a lost, repeated or misordered
      message, groups that hold against attempts to break out, and recovery from sleep, network loss and restarts.
- [ ] 6. Areas in Rune. Then money, read-only.

## Choices for the user

1. May the Manager message the user when work they asked for is done or needs a yes? The whole idea needs it.
   **Answered (2027-01-01): yes, when the user asked for it.** That includes things to watch for ([104](104-routines.md)).
2. Which area comes first? **Answered (2027-01-01): not food for now;** the umbrella reminder is first.

Answered by the user (2027-01-01), see [103](103-named-agents.md): agents know each other and hand work over; memories are
not shared; Nex answers by voice at the computer.

Recommended and assumed unless the user objects: no extra limits on WhatsApp beyond the yes for every commit and an off
switch. With named agents, "one shared conversation across all doors" becomes one conversation per agent.

## Found on the way

- Fixed 2027-01-01: a second Core on the same machine with a local `[web] search_url` deleted the shared `nexus-search`
  container, which left the user's search down. Each home other than `~/.nexus` now names its own
  (`nx-tools/src/searchservice.rs`).
