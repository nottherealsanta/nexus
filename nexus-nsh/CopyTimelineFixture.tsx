import { View, mount } from "nsh";
import { Timeline } from "./src/ui/timeline";
import { railSession, seedRail } from "./turn-rail-fixture-state";

const message = (id: string, seq: number, role: string, parts: unknown[]) => ({ id, session_id: railSession.id, seq, role, parts, created: seq });

function CopyTimelineFixture() {
  seedRail([
    message("m1", 1, "user", [{ type: "text", text: "Please inspect" }]),
    message("m2", 2, "assistant", [{ type: "text", text: "Before" }, { type: "tool_call", id: "call_1", name: "read", arguments: '{"path":"a"}' }]),
    message("m3", 3, "tool", [{ type: "tool_result", call_id: "call_1", output: "contents" }]),
    message("m4", 4, "assistant", [{ type: "text", text: "**Done**\n\n| **Name** | Value |\n| --- | --- |\n| [Link](https://example.test) | `x` |" }]),
  ] as any);
  return <View class="flex-1"><Timeline /></View>;
}
mount(CopyTimelineFixture);
