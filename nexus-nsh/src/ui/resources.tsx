// The kernels and background shells of the viewed session tree.
import { Scroll, Text, View, effect, keymap, signal } from "nsh";
import { Modal, modalBodyHeight, ModalFooter, ModalTitle } from "./modal";
import { TS } from "./kit";
import { EntryList, type EntryItem, type EntrySection } from "./entry-list";
import { loadResources, model, resourcesError, resourcesOpen, resourcesKind, toast, viewResources } from "../store";
import { request } from "../core/transport";

/** Stop (kill) a background shell; Core announces it to the session as a finished job. */
export async function stopShell(id: string): Promise<void> {
  try {
    await request("DELETE", `/api/bash/${encodeURIComponent(id)}`);
    toast("success", "Shell stopped");
  } catch (e) {
    toast("error", `Could not stop the shell: ${e instanceof Error ? e.message : String(e)}`);
  }
  void loadResources();
}
import { fmtDuration } from "./timeline";

const sessionLabel = (id?: string) => {
  if (!id) return "unknown session";
  return model.sessions.get(id)?.title?.trim() || id;
};

const statusClass = (status: string) =>
  status === "running" ? "text-info"
    : status === "done" ? "text-success"
    : status === "error" ? "text-error"
    : status === "timeout" || status === "killed" ? "text-warning"
    : "text-muted-foreground";

export function ResourcesModal() {
  return <If when={resourcesOpen()}>{() => <ResourcesBody />}</If>;
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
const variables = (kernel: any): string[] => Array.isArray(kernel.variables) ? kernel.variables.map((v: any) => `${v.name ?? "?"}: ${v.type ?? "?"} = ${v.repr ?? ""}`) : [];

/** Everything known about a kernel, shown when its entry opens (the TUI's `resource_details`). */
export function kernelDetails(kernel: any): string {
  const users = Array.isArray(kernel.users) ? kernel.users.length : 0;
  const age = Date.now() / 1000 - (typeof kernel.created === "number" ? kernel.created : Date.now() / 1000);
  const vars = variables(kernel);
  return [`Created by ${sessionLabel(kernel.created_by)} · ${plural(users, "user", "users")} · ${fmtDuration(age)} ago`, ...(vars.length ? vars : ["No variables."])].join("\n");
}

/** Everything known about a background shell, shown when its entry opens. */
export function shellDetails(job: any): string {
  const chars = typeof job.output_chars === "number" ? job.output_chars : 0;
  const dropped = typeof job.dropped_chars === "number" ? job.dropped_chars : 0;
  return [
    `$ ${job.command ?? ""}`,
    `Session: ${sessionLabel(job.session_id)}`,
    ...(job.directory ? [`Directory: ${job.directory}`] : []),
    `Output: ${plural(chars, "char", "chars")}${dropped > 0 ? ` · ${dropped} dropped` : ""}`,
    ...(typeof job.timeout === "number" ? [`Timeout: ${fmtDuration(job.timeout)}`] : []),
  ].join("\n");
}

function ResourcesBody() {
  const r = () => viewResources();
  const kind = () => resourcesKind();
  const title = () => kind() === "kernels" ? "Kernels" : kind() === "shells" ? "Shells" : "Kernels and shells";
  const close = () => resourcesOpen.set(false);
  const kernels = () => kind() === "shells" ? [] : r().kernels;
  const jobs = () => kind() === "kernels" ? [] : r().jobs;
  const running = () => r().jobs.filter((job) => job.status === "running").length;
  // The shared entry list: kernels first, then shells; `s` stops the selected running shell.
  const selected = signal<string | null>(null);
  const stopSelected = () => { const job = jobs().find((job) => `job:${job.id}` === selected()); if (job?.status === "running") void stopShell(job.id); };
  effect(() => {
    if (jobs().length === 0) return;
    return keymap.bind("s", stopSelected, { when: "notEditing" });
  });
  const sections = (): EntrySection[] => [
    ...(kind() === "shells" ? [] : [{
      heading: `Kernels (${r().kernels.length})`, empty: "No live kernels.",
      items: kernels().map((k: any): EntryItem => ({
        key: `kernel:${k.id}`, name: String(k.id), testID: `resource-kernel-${k.id}`,
        meta: [{ text: k.busy ? "busy" : "idle", class: k.busy ? "text-warning" : undefined }, { text: plural(k.cell_count ?? 0, "cell", "cells") }],
        description: variables(k).join(" · "), full: kernelDetails(k),
      })),
    }]),
    ...(kind() === "kernels" ? [] : [{
      heading: `Background shells (${running()} live, ${r().jobs.length} kept)`, empty: "No background shells.",
      items: jobs().map((j: any): EntryItem => ({
        key: `job:${j.id}`, name: String(j.id), testID: `resource-job-${j.id}`, accessibilityLabel: `Shell ${j.id}, ${j.status}`,
        meta: [
          { text: String(j.status), class: statusClass(String(j.status)) },
          ...(typeof j.exit_code === "number" ? [{ text: `exit ${j.exit_code}` }] : []),
          { text: fmtDuration(typeof j.duration_s === "number" ? j.duration_s : 0) },
        ],
        description: `$ ${j.command ?? ""}`, full: shellDetails(j),
        action: j.status === "running" ? { label: "Stop", onPress: () => void stopShell(j.id), testID: `resource-job-stop-${j.id}`, accessibilityLabel: `Stop shell ${j.id}` } : undefined,
      })),
    }]),
  ];
  const hints = () => [
    ...(kernels().length + jobs().length > 0 ? ["↑↓ move", "enter details"] : []),
    ...(jobs().length > 0 ? ["s stop"] : []),
    "esc close",
  ];
  return (
    <Modal size="large" label={title()} testID="resources" onCancel={close} onOpenChange={(open) => { if (!open) close(); }}>
      <View class="gap-3">
        <ModalTitle title={title()} />
        <If when={!!resourcesError()}>
          <Text class={`${TS.base} text-warning`}>Could not refresh: {resourcesError()}</Text>
        </If>
        <Scroll style={{ height: Math.min(480, modalBodyHeight()) }} testID="resources-list">
          <EntryList sections={sections()} selected={selected} />
        </Scroll>
        <ModalFooter hints={hints()} />
      </View>
    </Modal>
  );
}
