// The one list modal body (Tools, Skills, MCP, kernels and shells), as the TUI's
// `draw_entry_list`: a switch column where the list has switches, the fold chevron,
// the name and its facts, one cut-off description line, and the entry's details
// under it once opened. Up and Down move, Return opens or closes the details,
// Space flips the switch.
import { Text, View, effect, keymap, signal } from "nsh";
import type { Signal } from "nsh";
import { Button, TextView } from "nsh/base";
import { FOCUS, Icon, PROSE, T, TS } from "./kit";
import { Heading } from "./modal";

export type EntrySwitch = {
  on: boolean;
  locked: boolean;
  /** Absent when the list only shows state (a started session's header). */
  onToggle?: () => void;
  /** The switch button's id, and the state mark's when the switch is read-only. */
  testID: string;
  stateTestID?: string;
};

export type EntryItem = {
  key: string;
  name: string;
  /** Facts after the name, such as a shell's status and duration. */
  meta?: { text: string; class?: string }[];
  description?: string;
  switch?: EntrySwitch;
  /** A right-aligned action on the name line, such as Stop. */
  action?: { label: string; onPress: () => void; testID: string; accessibilityLabel: string };
  /** A second action left of `action`, such as a browser tab's Front. */
  extraAction?: { label: string; onPress: () => void; testID: string; accessibilityLabel: string };
  /** More under the details once opened, such as a browser tab's screenshot. */
  extra?: () => any;
  /** The details, or how to load them the first time they open. */
  full?: string;
  load?: () => Promise<string>;
  markdown?: boolean;
  testID: string;
  accessibilityLabel?: string;
};

export type EntrySection = { heading?: string; empty?: string; items: EntryItem[] };

export const entryId = (key: string) => key.replace(/[^A-Za-z0-9_-]/g, "-");

export function EntryList(p: { sections: EntrySection[]; selected?: Signal<string | null>; open?: Signal<string | null>; focus?: string; switches?: boolean; note?: string }) {
  const selected = p.selected ?? signal<string | null>(null);
  const open = p.open ?? signal<string | null>(null);
  const loaded = signal<Record<string, string>>({});
  const nodes = new Map<string, { focus: () => void }>();
  const items = () => p.sections.flatMap((section) => section.items);
  const details = (item: EntryItem) => item.full ?? loaded()[item.key];
  const toggle = (item: EntryItem) => {
    selected.set(item.key);
    if (open() === item.key) { open.set(null); return; }
    open.set(item.key);
    if (item.full !== undefined || loaded()[item.key] !== undefined) return;
    if (!item.load) { loaded.update((all) => ({ ...all, [item.key]: "Nothing more recorded." })); return; }
    item.load().then((text) => loaded.update((all) => ({ ...all, [item.key]: text })))
      .catch((error) => loaded.update((all) => ({ ...all, [item.key]: `Could not load this: ${error instanceof Error ? error.message : String(error)}` })));
  };
  const move = (delta: number) => {
    const list = items();
    if (!list.length) return;
    const at = list.findIndex((item) => item.key === selected());
    const next = list[Math.max(0, Math.min(list.length - 1, at < 0 ? 0 : at + delta))];
    selected.set(next.key);
    try { nodes.get(next.key)?.focus(); } catch { /* not focusable yet */ }
  };
  effect(() => {
    const offs = [
      keymap.bind("down", () => move(1), { when: "always" }),
      keymap.bind("up", () => move(-1), { when: "always" }),
    ];
    return () => offs.forEach((off) => off());
  });
  // The list opens on its first entry, or on the one the header named, opened.
  setTimeout(() => {
    const list = items();
    const first = list.find((item) => item.key === p.focus) ?? list.find((item) => item.key === selected()) ?? list[0];
    if (!first) return;
    selected.set(first.key);
    if (first.key === p.focus) toggle(first);
    try { nodes.get(first.key)?.focus(); } catch { /* not focusable yet */ }
  }, 0);
  return (
    <View class="gap-0.5">
      <Each of={p.sections} key={(section, index) => section.heading ?? String(index)}>{(section, index) => <>
        <If when={!!section().heading}><Heading text={section().heading!} first={index() === 0} /></If>
        <If when={section().items.length === 0 && !!section().empty}><Text class={T.sec}>{section().empty!}</Text></If>
        <Each of={section().items} key={(item) => item.key}>{(item) => <EntryRow
          item={item} switches={!!p.switches} selected={() => selected() === item().key} open={() => open() === item().key}
          details={() => details(item())} onToggle={() => toggle(item())} onFocus={() => selected.set(item().key)}
          node={(node) => nodes.set(item().key, node)} />}</Each>
      </>}</Each>
      <If when={items().length === 0 && p.sections.every((section) => !section.empty)}><Text class={T.sec}>{p.note ?? "Nothing here."}</Text></If>
    </View>
  );
}

function EntryRow(p: {
  item: () => EntryItem; switches: boolean; selected: () => boolean; open: () => boolean; details: () => string | undefined;
  onToggle: () => void; onFocus: () => void; node: (node: { focus: () => void }) => void;
}) {
  const e = p.item;
  const id = () => entryId(e().key);
  // Space on a focused row flips its switch; Return stays the row's own press (details).
  let space: (() => void) | null = null;
  const focus = () => {
    p.onFocus();
    space?.();
    const flip = e().switch?.onToggle;
    space = flip && !e().switch?.locked ? keymap.bind("space", () => e().switch?.onToggle?.(), { forFocus: true }) : null;
  };
  const blur = () => { space?.(); space = null; };
  const mark = () => e().switch?.locked ? " " : e().switch?.on ? "●" : "○";
  const switchLabel = () => `${e().name} ${e().switch?.on ? "on" : "off"}${e().switch?.locked ? ", new session" : ""}`;
  return (
    <View testID={e().testID}>
      <View class={`flex-row items-start gap-1 rounded-(--radius) ${p.selected() ? "bg-row-selected" : ""}`}>
        <If when={p.switches}>
          <If when={!!e().switch?.onToggle && !e().switch?.locked} else={
            <View accessibilityLabel={switchLabel()} testID={e().switch?.stateTestID} class="shrink-0 w-6 h-7 items-center justify-center">
              <Text class={`${TS.meta} text-muted-foreground`}>{mark()}</Text>
            </View>
          }>
            <Button role="switch" selected={e().switch?.on ?? false} onPress={() => e().switch?.onToggle?.()} accessibilityLabel={switchLabel()} testID={e().switch?.testID}
              class={`shrink-0 w-6 h-7 items-center justify-center rounded-(--radius) hover:bg-accent ${FOCUS}`}>
              <Text class={`${TS.meta} text-muted-foreground`}>{mark()}</Text>
            </Button>
          </If>
        </If>
        <View role="button" focusable ref={(node: any) => p.node(node)} onFocus={focus} onBlur={blur} onPress={p.onToggle}
          accessibilityLabel={e().accessibilityLabel ?? `${e().name}, ${p.open() ? "collapse" : "expand"}`} testID={`${e().testID}-toggle`}
          class={`flex-1 min-w-0 flex-row items-start gap-2 rounded-(--radius) px-1 py-1 hover:bg-accent ${FOCUS}`}>
          <View class="w-4 h-5 shrink-0 items-center justify-center"><Icon name={p.open() ? "chevron-down" : "chevron-right"} size={14} class="tint-muted-foreground" /></View>
          <View class="flex-1 min-w-0">
            <View class="flex-row items-center gap-1.5 min-w-0">
              <Text style={{ numberOfLines: 1 }} class={`${TS.base} text-foreground ${p.selected() ? "font-semibold" : ""}`}>{e().name}</Text>
              <Each of={e().meta ?? []} key={(_, index) => String(index)}>{(fact) => <>
                <Text class={T.meta}>·</Text>
                <Text class={`${TS.base} ${fact().class ?? "text-muted-foreground"}`}>{fact().text}</Text>
              </>}</Each>
            </View>
            <If when={!!e().description}><Text style={{ numberOfLines: 1 }} class={T.sec}>{e().description!}</Text></If>
          </View>
        </View>
        <If when={!!e().extraAction}>
          <Button onPress={() => e().extraAction?.onPress()} accessibilityLabel={e().extraAction!.accessibilityLabel} testID={e().extraAction!.testID}
            class={`shrink-0 self-start mt-1 rounded-(--radius) px-2 min-h-6 justify-center bg-secondary hover:bg-accent ${FOCUS}`}>
            <Text class={`${TS.base} text-info`}>{e().extraAction!.label}</Text>
          </Button>
        </If>
        <If when={!!e().action}>
          <Button onPress={() => e().action?.onPress()} accessibilityLabel={e().action!.accessibilityLabel} testID={e().action!.testID}
            class={`shrink-0 self-start mt-1 rounded-(--radius) px-2 min-h-6 justify-center bg-secondary hover:bg-accent ${FOCUS}`}>
            <Text class={`${TS.base} text-warning`}>{e().action!.label}</Text>
          </Button>
        </If>
      </View>
      <If when={p.open()}>
        <View class={`${p.switches ? "ml-[60px]" : "ml-8"} mr-1 mt-1 mb-2 pl-3 border-l border-border`} testID={`${e().testID}-full`}>
          <If when={p.details() !== undefined} else={<Text class={T.meta}>Loading…</Text>}>
            {() => <If when={!!e().markdown} else={<Text style={{ userSelect: "text" }} class={`${TS.mono} text-foreground-secondary`}>{p.details()!}</Text>}>
              <TextView selectable links="open" markdown={p.details()!} classes={PROSE} />
            </If>}
          </If>
          <If when={!!e().extra}>{() => e().extra!()}</If>
        </View>
      </If>
    </View>
  );
}
