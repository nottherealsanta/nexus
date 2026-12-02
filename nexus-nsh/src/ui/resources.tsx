// The kernels and background shells of the viewed session tree.
import { Image, Scroll, Text, View, effect, keymap, signal } from "nsh";
import { Modal, modalBodyHeight, ModalFooter, ModalTitle } from "./modal";
import { T, TS } from "./kit";
import { EntryList, type EntryItem, type EntrySection } from "./entry-list";
import { loadResources, model, resourcesError, resourcesOpen, resourcesKind, toast, viewResources } from "../store";
import { request, requestDataUrl } from "../core/transport";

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

/** Close an agent browser tab; Core announces the change with `browser.tabs`. */
export async function closeBrowserTab(id: string): Promise<void> {
  try {
    await request("DELETE", `/api/browser/tabs/${encodeURIComponent(id)}`);
    toast("success", "Browser tab closed");
  } catch (e) {
    toast("error", `Could not close the browser tab: ${e instanceof Error ? e.message : String(e)}`);
  }
  void loadResources();
}

/** Bring a tab to the front. Core refuses (409) while its own browser is hidden, and says what to turn on. */
export async function frontBrowserTab(id: string): Promise<void> {
  try {
    await request("POST", `/api/browser/tabs/${encodeURIComponent(id)}/front`);
  } catch (e) {
    toast("error", `Could not bring the tab to the front: ${e instanceof Error ? e.message : String(e)}`);
  }
}

/** The latest screenshot of an expanded tab as a data URL, or why it could not be taken. */
export const tabPreviews = signal<Record<string, { url: string } | { error: string }>>({});
export async function refreshTabPreview(id: string): Promise<void> {
  try {
    const url = await requestDataUrl(`/api/browser/tabs/${encodeURIComponent(id)}/screenshot?t=${Date.now()}`);
    tabPreviews.update((all) => ({ ...all, [id]: { url } }));
  } catch (e) {
    tabPreviews.update((all) => ({ ...all, [id]: { error: e instanceof Error ? e.message : String(e) } }));
  }
}
/** How often an expanded tab's preview refreshes while the modal is open. */
export const PREVIEW_MS = 2000;

const tabBrowserLabel = (tab: any) => tab.mode === "chrome" ? "your Chrome" : "Nexus browser";

/** Everything known about a browser tab, shown when its entry opens. */
export function tabDetails(tab: any): string {
  return [`URL: ${tab.url ?? ""}`, `Session: ${sessionLabel(tab.session)}`, `Browser: ${tabBrowserLabel(tab)}`].join("\n");
}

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
  const title = () => kind() === "kernels" ? "Kernels" : kind() === "shells" ? "Shells" : kind() === "browser" ? "Browser tabs" : "Kernels, shells and browser tabs";
  const close = () => resourcesOpen.set(false);
  const kernels = () => kind() === "all" || kind() === "kernels" ? r().kernels : [];
  const jobs = () => kind() === "all" || kind() === "shells" ? r().jobs : [];
  const tabs = () => kind() === "all" || kind() === "browser" ? r().tabs : [];
  const running = () => r().jobs.filter((job) => job.status === "running").length;
  // The shared entry list: kernels first, then shells; `s` stops the selected running shell.
  const selected = signal<string | null>(null);
  const open = signal<string | null>(null);
  const selectedTab = () => tabs().find((tab) => `tab:${tab.id}` === selected());
  const openTabId = () => tabs().find((tab) => `tab:${tab.id}` === open())?.id as string | undefined;
  // `x` closes and `f` fronts the selected browser tab.
  effect(() => {
    if (tabs().length === 0) return;
    const offs = [
      keymap.bind("x", () => { const tab = selectedTab(); if (tab) void closeBrowserTab(tab.id); }, { when: "notEditing" }),
      keymap.bind("f", () => { const tab = selectedTab(); if (tab) void frontBrowserTab(tab.id); }, { when: "notEditing" }),
    ];
    return () => offs.forEach((off) => off());
  });
  // An expanded tab's screenshot refreshes about every 2 s, only while it is expanded and this modal is open.
  let previewing: string | undefined;
  let previewTimer: ReturnType<typeof setInterval> | undefined;
  const stopPreview = () => { if (previewTimer !== undefined) clearInterval(previewTimer); previewTimer = undefined; previewing = undefined; };
  effect(() => {
    const id = openTabId();
    if (id === previewing) return;
    stopPreview();
    if (!id) return;
    previewing = id;
    void refreshTabPreview(id);
    previewTimer = setInterval(() => void refreshTabPreview(id), PREVIEW_MS);
  });
  effect(() => stopPreview);
  const stopSelected = () => { const job = jobs().find((job) => `job:${job.id}` === selected()); if (job?.status === "running") void stopShell(job.id); };
  effect(() => {
    if (jobs().length === 0) return;
    return keymap.bind("s", stopSelected, { when: "notEditing" });
  });
  const sections = (): EntrySection[] => [
    ...(kind() === "all" || kind() === "kernels" ? [{
      heading: `Kernels (${r().kernels.length})`, empty: "No live kernels.",
      items: kernels().map((k: any): EntryItem => ({
        key: `kernel:${k.id}`, name: String(k.id), testID: `resource-kernel-${k.id}`,
        meta: [{ text: k.busy ? "busy" : "idle", class: k.busy ? "text-warning" : undefined }, { text: plural(k.cell_count ?? 0, "cell", "cells") }],
        description: variables(k).join(" · "), full: kernelDetails(k),
      })),
    }] : []),
    ...(kind() === "all" || kind() === "shells" ? [{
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
    }] : []),
    ...(kind() === "all" || kind() === "browser" ? [{
      heading: `Browser tabs (${tabs().length})`, empty: "No browser tabs.",
      items: tabs().map((t: any): EntryItem => ({
        key: `tab:${t.id}`, name: String(t.title || t.url || t.id), testID: `resource-tab-${t.id}`, accessibilityLabel: `Browser tab ${t.title || t.url || t.id}`,
        meta: [{ text: tabBrowserLabel(t) }],
        description: String(t.url ?? ""), full: tabDetails(t),
        extraAction: { label: "Front", onPress: () => void frontBrowserTab(t.id), testID: `resource-tab-front-${t.id}`, accessibilityLabel: `Bring tab ${t.title || t.url || t.id} to the front` },
        action: { label: "Close", onPress: () => void closeBrowserTab(t.id), testID: `resource-tab-close-${t.id}`, accessibilityLabel: `Close tab ${t.title || t.url || t.id}` },
        extra: () => <TabPreview id={String(t.id)} />,
      })),
    }] : []),
  ];
  const hints = () => [
    ...(kernels().length + jobs().length + tabs().length > 0 ? ["↑↓ move", "enter details"] : []),
    ...(jobs().length > 0 ? ["s stop"] : []),
    ...(tabs().length > 0 ? ["x close tab", "f front"] : []),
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
          <EntryList sections={sections()} selected={selected} open={open} />
        </Scroll>
        <ModalFooter hints={hints()} />
      </View>
    </Modal>
  );
}

/** The tab's latest screenshot, or why there is none (the TUI draws the same states). */
function TabPreview(p: { id: string }) {
  const preview = () => tabPreviews()[p.id];
  return (
    <View class="pt-2" testID={`resource-tab-preview-${p.id}`}>
      <If when={!!preview()} else={<Text class={T.meta}>preview: loading…</Text>}>
        {() => <If when={"url" in preview()!} else={<Text class={`${TS.base} text-warning`}>{`preview unavailable: ${(preview() as { error: string }).error}`}</Text>}>
          <Image src={(preview() as { url: string }).url} style={{ width: 320, height: 200, objectFit: "contain" }} accessibilityLabel="Browser tab screenshot" />
        </If>}
      </If>
    </View>
  );
}
