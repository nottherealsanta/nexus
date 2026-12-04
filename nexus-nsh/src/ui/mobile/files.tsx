// The phone's Files browser and read-only viewer (user-approved 2026-12-03): the session's directory one level at a time
// (GET /files), a path search (GET /files/search), a dot on what this session changed (files-logic.ts). No create, rename,
// delete or edit. A tap reads one through Core's file API from the session's own
// workspace (`?session=`, so a worktree session reads its worktree), and Share hands the file itself to the iOS share sheet.
import { Scroll, Share, Text, View, effect, platform, safeArea, signal } from "nsh";
import { Button, Input } from "nsh/base";
import { mkdir, writeFile } from "fs/promises";
import { ApiError, request } from "../../core/transport";
import { m, model, toast, viewed } from "../../store";
import { FOCUS, Icon, T, TS } from "../kit";
import { VIEW_PAGE_LINES, shareName, touchedFiles, type TouchedFile } from "./files-logic";

/** Closed, the list, or one file of it. */
export const filesView = signal<{ path: string | null; dir: string } | null>(null);
export function openFiles() { query.set(""); filesView.set({ path: null, dir: "" }); }
export function closeFiles() { filesView.set(null); }
/** Back: viewer to list, a folder to its parent, the root to the session. */
export function filesBack() {
  const v = filesView();
  if (v?.path) filesView.set({ ...v, path: null });
  else if (v?.dir && !query().trim()) filesView.set({ path: null, dir: parentOf(v.dir) });
  else closeFiles();
}

type Loaded =
  | { state: "loading" }
  | { state: "ok"; content: string }
  | { state: "error"; message: string };
const loaded = signal<{ key: string; value: Loaded }>({ key: "", value: { state: "loading" } });
let seq = 0;

/** What the viewer says when a file cannot be shown. */
export function readFailure(e: unknown, outside: boolean): string {
  if (outside) return "This file is outside the session's workspace, so it cannot be opened here.";
  if (e instanceof ApiError) {
    if (e.code === "not_text" || e.status === 415) return "This file is binary, not UTF-8 text, or larger than 1 MiB, so it cannot be shown.";
    if (e.status === 404) return "This file no longer exists in the session's workspace: it was deleted or moved.";
    return e.message;
  }
  return e instanceof Error ? e.message : String(e);
}

async function read(file: TouchedFile) {
  const s = viewed();
  if (!s) return;
  const key = `${s.id}:${file.path}`;
  const mine = ++seq;
  loaded.set({ key, value: { state: "loading" } });
  const put = (value: Loaded) => { if (mine === seq) loaded.set({ key, value }); };
  if (file.outside) { put({ state: "error", message: readFailure(null, true) }); return; }
  if (file.kind === "deleted") { put({ state: "error", message: "This session deleted this file." }); return; }
  try {
    const data = await request<{ content: string }>("GET", `/api/project/${s.project_id}/file`, { query: { path: file.path, session: s.id } });
    put({ state: "ok", content: data.content });
  } catch (e) { put({ state: "error", message: readFailure(e, false) }); }
}

/** Write the file under the app's data directory with its own name, and hand that file (not text) to the share sheet. */
async function share(path: string, content: string) {
  try {
    // A browser has no app data directory to write a file into; share the text through the system sheet instead.
    if (platform.os === "web") {
      await Share.show({ title: shareName(path), text: content });
      return;
    }
    const dir = `${process.dataDir}/share`;
    await mkdir(dir, { recursive: true });
    const target = `${dir}/${shareName(path)}`;
    await writeFile(target, content);
    await Share.show({ title: shareName(path), files: [target] });
  } catch (e) { toast("error", e instanceof Error ? e.message : String(e)); }
}

function FilesHeader(p: { title: string; sub?: string; back: () => void; backLabel: string; action?: { label: string; testID: string; onPress: () => void } }) {
  return (
    <View class="flex-row items-center gap-1 px-1 pb-1.5 bg-background border-b border-border" style={{ paddingTop: safeArea().top + 2 }} testID="phone-files-header">
      <Button onPress={p.back} accessibilityLabel={p.backLabel} testID="phone-files-back" class={`items-center justify-center size-11 rounded-full active:bg-row-selected ${FOCUS}`}>
        <Icon name="chevron-left" size={28} class="tint-foreground" />
      </Button>
      <View class="flex-1 min-w-0 px-1">
        <Text style={{ numberOfLines: 1, textOverflow: "ellipsis-middle" }} class={T.title} testID="phone-files-title">{p.title}</Text>
        <If when={!!p.sub}><Text style={{ numberOfLines: 1 }} class={T.meta}>{p.sub}</Text></If>
      </View>
      <If when={!!p.action}>
        <Button onPress={p.action!.onPress} accessibilityLabel={p.action!.label} testID={p.action!.testID}
          class={`items-center justify-center min-h-11 px-3 rounded-full active:bg-row-selected ${FOCUS}`}>
          <Text class={`${TS.body} font-medium text-primary`}>{p.action!.label}</Text>
        </Button>
      </If>
    </View>
  );
}

interface Entry { name: string; kind: "file" | "directory" | "symlink"; }
type Listing = { state: "loading" } | { state: "ok"; entries: Entry[] } | { state: "error"; message: string };
const listing = signal<{ key: string; value: Listing }>({ key: "", value: { state: "loading" } });
type Found = { state: "loading" } | { state: "ok"; paths: string[] } | { state: "error"; message: string };
const found = signal<{ key: string; value: Found }>({ key: "", value: { state: "loading" } });
const query = signal("");
let listSeq = 0;
let findSeq = 0;

const join = (dir: string, name: string) => (dir ? `${dir}/${name}` : name);
const parentOf = (dir: string) => dir.split("/").slice(0, -1).join("/");

async function list(dir: string) {
  const s = viewed();
  if (!s) return;
  const key = `${s.id}:${dir}`;
  const mine = ++listSeq;
  listing.set({ key, value: { state: "loading" } });
  try {
    const data = await request<{ entries: Entry[] }>("GET", `/api/project/${s.project_id}/files`, { query: { path: dir, session: s.id } });
    const entries = [...(data.entries ?? [])].sort((a, b) => (a.kind === "directory" ? 0 : 1) - (b.kind === "directory" ? 0 : 1) || a.name.localeCompare(b.name));
    if (mine === listSeq) listing.set({ key, value: { state: "ok", entries } });
  } catch (e) { if (mine === listSeq) listing.set({ key, value: { state: "error", message: e instanceof Error ? e.message : String(e) } }); }
}

async function find(q: string) {
  const s = viewed();
  if (!s) return;
  const key = `${s.id}:${q}`;
  const mine = ++findSeq;
  found.set({ key, value: { state: "loading" } });
  try {
    const data = await request<{ paths: string[] }>("GET", `/api/project/${s.project_id}/files/search`, { query: { q, limit: 50, session: s.id } });
    if (mine === findSeq) found.set({ key, value: { state: "ok", paths: data.paths ?? [] } });
  } catch (e) { if (mine === findSeq) found.set({ key, value: { state: "error", message: e instanceof Error ? e.message : String(e) } }); }
}

function Dot() { return <View class="size-1.5 rounded-full bg-primary" testID="phone-file-touched" />; }

function FilesList() {
  const dir = () => filesView()?.dir ?? "";
  const touched = () => { m(); const s = viewed(); return new Set(s ? touchedFiles(model.selected?.messages ?? [], s.directory).filter((f) => !f.outside && f.kind !== "deleted").map((f) => f.path) : []); };
  const hasTouched = (path: string) => { const t = touched(); if (t.has(path)) return true; for (const x of t) if (x.startsWith(`${path}/`)) return true; return false; };
  const searching = () => query().trim().length > 0;
  effect(() => { const d = dir(); viewed()?.id; if (!searching()) void list(d); });
  effect(() => { const q = query().trim(); if (q) void find(q); });
  const state = (): Listing => { const l = listing(); const s = viewed(); return s && l.key === `${s.id}:${dir()}` ? l.value : { state: "loading" }; };
  const results = (): Found => { const f = found(); const s = viewed(); return s && f.key === `${s.id}:${query().trim()}` ? f.value : { state: "loading" }; };
  const open = (path: string) => { void read({ path, kind: "edited", order: 0, outside: false }); filesView.update((v) => ({ ...v!, path })); };
  const row = (name: string, path: string, kind: "directory" | "file", sub?: string) => (
    <Button onPress={() => { if (kind === "directory") filesView.set({ path: null, dir: path }); else open(path); }} testID={kind === "directory" ? `phone-dir-${path}` : `phone-file-${path}`}
      accessibilityLabel={`${path}${kind === "directory" ? ", folder" : ""}${hasTouched(path) ? ", changed in this session" : ""}`}
      class={`flex-row items-center gap-3 px-4 min-h-14 border-b border-border active:bg-row-selected ${FOCUS}`}>
      <Icon name={kind === "directory" ? "files" : "read"} size={18} class="tint-foreground-secondary" />
      <View class="flex-1 min-w-0">
        <Text style={{ numberOfLines: 1, textOverflow: "ellipsis-middle" }} class={TS.body + " text-foreground"}>{name}</Text>
        <If when={!!sub}><Text style={{ numberOfLines: 1, textOverflow: "ellipsis-middle" }} class={T.meta}>{sub}</Text></If>
      </View>
      <If when={hasTouched(path)}><Dot /></If>
      <If when={kind === "directory"}><Icon name="chevron-right" size={16} class="tint-muted-foreground" /></If>
    </Button>
  );
  return (
    <View class="flex-1 min-h-0 bg-background" testID="phone-files">
      <FilesHeader title={dir() || "Files"} sub={dir() ? "Files" : "Edited files are marked with a dot"} back={filesBack} backLabel={dir() ? "Up one folder" : "Back to session"} />
      <View class="px-4 py-2">
        <View class="flex-row items-center gap-2 px-3 h-9 rounded-(--radius) bg-phone-control">
          <Icon name="search" size={16} class="tint-muted-foreground" />
          <Input value={query()} placeholder="Find a file by path" accessibilityLabel="Find a file" testID="phone-files-search"
            onChange={({ value }) => query.set(value)}
            class={`h-full flex-1 min-w-0 rounded-none px-0 ${TS.body} text-foreground placeholder:text-muted-foreground bg-phone-control`} />
        </View>
      </View>
      <Scroll class="flex-1 min-h-0" testID="phone-files-list" contentStyle={{ paddingBottom: safeArea().bottom + 16 }}>
        <If when={searching()} else={<>
          <If when={state().state === "loading"}><Text class={`${T.meta} px-5 pt-6`} testID="phone-files-loading">Loading…</Text></If>
          <If when={state().state === "error"}><Text class={`${T.sec} px-5 pt-6`} testID="phone-files-error">{(state() as { message: string }).message}</Text></If>
          <If when={state().state === "ok"}>
            <If when={(state() as { entries: Entry[] }).entries.length > 0} else={<Text class={`${T.meta} px-5 pt-6`} testID="phone-files-empty">This folder is empty.</Text>}>
              <Each of={(state() as { entries: Entry[] }).entries.filter((e) => e.kind !== "symlink")} key={(e) => e.name}>{(e) => row(e().name, join(dir(), e().name), e().kind === "directory" ? "directory" : "file")}</Each>
            </If>
          </If>
        </>}>
          <If when={results().state === "loading"}><Text class={`${T.meta} px-5 pt-6`} testID="phone-files-loading">Searching…</Text></If>
          <If when={results().state === "error"}><Text class={`${T.sec} px-5 pt-6`} testID="phone-files-error">{(results() as { message: string }).message}</Text></If>
          <If when={results().state === "ok"}>
            <If when={(results() as { paths: string[] }).paths.length > 0} else={<Text class={`${T.meta} px-5 pt-6`} testID="phone-files-empty">No files match.</Text>}>
              <Each of={(results() as { paths: string[] }).paths} key={(x) => x}>{(x) => row(x().split("/").pop() ?? x(), x(), "file", parentOf(x()) || undefined)}</Each>
            </If>
          </If>
        </If>
      </Scroll>
    </View>
  );
}

function FileViewer(p: { path: string }) {
  const pages = signal(1);
  const state = (): Loaded => { const l = loaded(); const s = viewed(); return s && l.key === `${s.id}:${p.path}` ? l.value : { state: "loading" }; };
  effect(() => { p.path; pages.set(1); });
  const lines = () => { const st = state(); return st.state === "ok" ? st.content.split("\n") : []; };
  const shown = () => lines().slice(0, pages() * VIEW_PAGE_LINES).join("\n");
  const more = () => lines().length - pages() * VIEW_PAGE_LINES;
  const ok = () => state().state === "ok";
  return (
    <View class="flex-1 min-h-0 bg-background" testID="phone-file-viewer">
      <FilesHeader title={p.path} back={filesBack} backLabel="Back to Files"
        action={ok() ? { label: "Share", testID: "phone-file-share", onPress: () => { const st = state(); if (st.state === "ok") void share(p.path, st.content); } } : undefined} />
      <Scroll class="flex-1 min-h-0" testID="phone-file-scroll" contentStyle={{ padding: 16, paddingBottom: safeArea().bottom + 24 }}>
        <If when={state().state === "loading"}><Text class={T.meta} testID="phone-file-loading">Loading…</Text></If>
        <If when={state().state === "error"}><Text class={T.sec} testID="phone-file-error">{(state() as { message: string }).message}</Text></If>
        <If when={ok()}>
          <If when={lines().length > 1 || lines()[0] !== ""} else={<Text class={T.meta} testID="phone-file-empty">This file is empty.</Text>}>
            <Text style={{ userSelect: "text" }} class={`${TS.mono} text-foreground`} testID="phone-file-text">{shown()}</Text>
          </If>
          <If when={more() > 0}>
            <Button onPress={() => pages.update((n) => n + 1)} testID="phone-file-more" class={`mt-3 self-start rounded-(--radius) px-3 min-h-11 justify-center active:bg-row-selected ${FOCUS}`}>
              <Text class={`${TS.body} text-primary`}>{`Show more (${more()} lines left)`}</Text>
            </Button>
          </If>
        </If>
      </Scroll>
    </View>
  );
}

/** The Files surface over a conversation: the list, or the open file. */
export function PhoneFiles() {
  return <View class="absolute inset-0 bg-background" style={{ zIndex: 20 }} testID="phone-files-surface">
    <If when={!!filesView()?.path} else={<FilesList />}>{() => <FileViewer path={filesView()!.path!} />}</If>
  </View>;
}
