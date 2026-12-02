// The Automations list (plan 56, docs/automations.md), as the TUI's `draw_automations`: every automation of this
// project (or of all projects), grouped by project, in the shared entry list. The switch pauses or resumes, Run checks
// it now, Return opens its details and recent checks, `o` opens its newest run, `a` switches the scope.
import { Scroll, Text, View, effect, keymap, signal } from "nsh";
import { Modal, modalBodyHeight, ModalFooter, ModalTitle } from "./modal";
import { TS } from "./kit";
import { EntryList, type EntryItem, type EntrySection } from "./entry-list";
import { m, model, selectSession, toast } from "../store";
import {
  askDeleteAutomation, automationAction, automationDetails, automationDetailsText, automations, automationsAll, automationsError,
  automationsOpen, editAutomation, loadAutomationDetail, openAutomation, toggleAutomationsScope,
} from "../automations";

export function AutomationsModal() {
  return <If when={automationsOpen()}>{() => <AutomationsBody />}</If>;
}

const lastClass = (status: string) => status === "started" ? "text-success" : status === "error" ? "text-error" : "text-muted-foreground";

function AutomationsBody() {
  const close = () => automationsOpen.set(false);
  const selected = signal<string | null>(null);
  const opened = signal<string | null>(null);
  const list = () => automations() ?? [];
  const entry = (id: string | null) => list().find((a) => a.id === id);
  // The selected automation's details and recent checks are read when it is selected.
  effect(() => {
    const id = selected();
    if (!id) return;
    openAutomation.set(id);
    void loadAutomationDetail(id);
  });
  const openRun = () => {
    const sessions = entry(selected())?.last?.sessions;
    const id = Array.isArray(sessions) ? sessions[sessions.length - 1] : undefined;
    if (!id) { toast("info", "No run yet"); return; }
    close();
    void selectSession(id);
  };
  effect(() => {
    const offs = [
      keymap.bind("r", () => void automationAction(entry(selected()), "run"), { when: "notEditing" }),
      keymap.bind("o", openRun, { when: "notEditing" }),
      keymap.bind("e", () => void editAutomation(entry(selected())), { when: "notEditing" }),
      keymap.bind("d", () => askDeleteAutomation(entry(selected()), () => { selected.set(null); opened.set(null); }), { when: "notEditing" }),
      keymap.bind("a", () => { selected.set(null); opened.set(null); toggleAutomationsScope(); }, { when: "notEditing" }),
    ];
    return () => offs.forEach((off) => off());
  });
  const groupOf = (a: any) => { m(); return a.scope === "global" ? "Global" : model.projects.get(a.project_id)?.name ?? "Project"; };
  const item = (a: any): EntryItem => {
    const active = a.active === true, enabled = a.enabled !== false;
    const meta: EntryItem["meta"] = [];
    if (!a.error) meta.push({ text: String(a.schedule ?? "") });
    if (a.error) meta.push({ text: "error", class: "text-error" });
    else if (!active && !enabled) meta.push({ text: "off in its file" });
    else if (!active) meta.push({ text: "paused", class: "text-warning" });
    if (a.running) meta.push({ text: "checking", class: "text-info" });
    else if (a.last?.status) meta.push({ text: `last ${a.last.status}`, class: lastClass(a.last.status) });
    return {
      key: a.id, name: String(a.name ?? "automation"), testID: `automation-${a.id}`, meta,
      description: a.error ?? (a.description || a.condition?.summary || "No condition: every check runs the prompt"),
      switch: { on: !a.error && active, locked: !!a.error, testID: `automation-switch-${a.id}`,
        onToggle: !a.error && enabled ? () => void automationAction(a, "toggle") : undefined },
      action: a.error ? undefined : { label: "Run", onPress: () => void automationAction(a, "run"), testID: `automation-run-${a.id}`, accessibilityLabel: `Run ${a.name} now` },
      full: automationDetailsText(a, automationDetails()[a.id]),
    };
  };
  const sections = (): EntrySection[] => {
    const out: EntrySection[] = [];
    for (const a of list()) {
      const heading = groupOf(a);
      if (out[out.length - 1]?.heading !== heading) out.push({ heading, items: [] });
      out[out.length - 1].items.push(item(a));
    }
    return out;
  };
  const title = () => automationsAll() ? "Automations · All projects" : "Automations · This project";
  const note = () => automations() === null && !automationsError() ? "Loading…" : "No automations. Add a file under .nexus/automations/ or ask an agent to make one.";
  // One line of hints within the modal's width (so no arrows hint): an open automation's details swap the list's
  // keys for its file's (the TUI's `draw_automations`).
  const hints = () => opened() && entry(opened())
    ? ["enter close", "r run now", "o open run", "e edit", "d delete", "esc close"]
    : [
      ...(list().length ? ["enter details", "space pause", "r run now", "o open run"] : []),
      automationsAll() ? "a this project" : "a all projects",
      "esc close",
    ];
  return (
    <Modal size="large" label={title()} testID="automations" onCancel={close} onOpenChange={(open) => { if (!open) close(); }}>
      <View class="gap-3">
        <ModalTitle title={title()} />
        <If when={!!automationsError()}>
          <Text class={`${TS.base} text-warning`}>Could not refresh: {automationsError()}</Text>
        </If>
        <Scroll style={{ height: Math.min(480, modalBodyHeight()) }} testID="automations-list">
          <EntryList sections={sections()} selected={selected} open={opened} switches note={note()} />
        </Scroll>
        <ModalFooter hints={hints()} />
      </View>
    </Modal>
  );
}
