// An orchestrating agent's delegates (Core's `delegates`, docs/agents.md) with no model of their own run on its
// model. Settings > Agents and the agent picker warn while one is unset; the TUI shares the wording.
import { uiText } from "./gen/manifest";

/** The agent's delegates with no `[agents.models]` pool and no model in their file. */
export function unsetDelegates(agent: any, agents: any[], configValue: any): string[] {
  const pools = configValue?.values?.agents?.models ?? {};
  return ((agent?.delegates ?? []) as string[]).filter((name) => {
    const child = agents.find((a) => a.name === name);
    return !(pools[name]?.length) && !(child?.subagent?.effective?.source === "agent" && child.subagent.effective.model);
  });
}

/** Settings > Agents: one warning line per agent with unset delegates. */
export function delegateWarnings(agents: any[], configValue: any): string[] {
  return agents.flatMap((a) => {
    const unset = unsetDelegates(a, agents, configValue);
    return unset.length ? [uiText("agents.delegates_unset", { agent: a.name, agents: unset.join(", ") })] : [];
  });
}

/** The agent picker's hint suffix, or "" when every delegate has a model. */
export function delegateHint(agent: any, agents: any[], configValue: any): string {
  const unset = unsetDelegates(agent, agents, configValue);
  return unset.length ? uiText("agents.delegates_unset_hint", { agents: unset.join(", ") }) : "";
}
