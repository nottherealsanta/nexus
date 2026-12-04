// Test fixture: a subagent card whose child session and result arrive after it mounts, as a background start does.
// The buttons stand in for those later Core events; the timeline itself is the real one.
import { Text, View, mount } from "nsh";
import { bump, m, model, tick } from "./src/store";
import { Timeline } from "./src/ui/timeline";

const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const parent = {
  id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Parent", model: "scripted/m",
  permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null,
  archived: 0, revision: 1, disabled_tools: "[]", status: "idle",
};
const childCreated = Math.floor(Date.now() / 1000) - 5;
const child = (status: "busy" | "idle") => ({
  id: "ses_child", project_id: "prj_1", directory: "/work/demo", title: "Research", model: "scripted/m",
  permission: "ask", created: childCreated, updated: Math.floor(Date.now() / 1000),
  effort: "high", agent: "scout", parent_id: "ses_1", parent_call_id: "call_1",
  archived: 0, revision: 1, disabled_tools: "[]", status,
});
const messages = [
  { id: "m1", session_id: "ses_1", seq: 1, role: "user", parts: [{ type: "text", text: "start" }], created: 1 },
  {
    id: "m2", session_id: "ses_1", seq: 2, role: "assistant", created: 2,
    parts: [{ type: "tool_call", id: "call_1", name: "session", arguments: JSON.stringify({ agent: "scout", title: "Research", prompt: "Research the store" }) }],
  },
];
const result = { id: "m3", session_id: "ses_1", seq: 3, role: "tool", created: 3, parts: [{ type: "tool_result", call_id: "call_1", output: "Started sub agent ses_child", is_error: false }] };

function seed() {
  model.projects.set(project.id, project as any);
  model.sessions.set(parent.id, parent as any);
  model.select(parent.id);
  model.applyHistory({
    sessionId: parent.id, messages: messages as any, messagesMore: false, turns: [], floor: null,
    usage: null, starting: null, turnsGap: null,
  });
  bump();
}

seed();

function ChildCardLiveFixture() {
  return (
    <View class="flex-1" testID="fixture-root">
      <Text testID="fixture-child" onPress={() => { model.sessions.set("ses_child", child("busy") as any); model.markChanged(); bump(); }}>child</Text>
      <Text testID="fixture-result" onPress={() => { model.selected!.messages = [...model.selected!.messages, result as any]; bump(); }}>result</Text>
      <Text testID="fixture-tick" onPress={() => tick.set(Date.now())}>tick</Text>
      <Text testID="fixture-idle" onPress={() => { model.sessions.set("ses_child", child("idle") as any); model.markChanged(); bump(); }}>idle</Text>
      <Text testID="fixture-selected">{m().selected?.sessionId ?? ""}</Text>
      <View class="flex-1"><Timeline /></View>
    </View>
  );
}

mount(ChildCardLiveFixture);
