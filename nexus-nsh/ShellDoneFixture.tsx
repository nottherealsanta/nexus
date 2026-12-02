import { View, mount } from "nsh";
import { Timeline } from "./src/ui/timeline";
import { ContextDetailModal } from "./src/ui/newsession";
import { railSession, seedRail } from "./turn-rail-fixture-state";
import scenario from "../interface/scenarios/subagent-done.json";

function ShellDoneFixture() {
  seedRail(scenario.messages.filter((m) => m.id === "m4").map((m) => ({ ...m, session_id: railSession.id })) as any);
  return <View class="flex-1 bg-background"><Timeline /><ContextDetailModal /></View>;
}
mount(ShellDoneFixture);
