import { installFileWatch } from "./src/file-watch";
import { mount, View, platform, windowSize, effect, colorScheme } from "nsh";
import { Tray, currentWindow } from "nsh/desktop";
import { Header } from "./src/ui/header";
import { LeftSidebar, SessionRail } from "./src/ui/sidebar";
import { PhoneShell } from "./src/ui/mobile/shell";
import { RightSidebar } from "./src/ui/right";
import { Centre } from "./src/ui/centre";
import { installLayout } from "./src/layout-state";
import { ContextDetailModal } from "./src/ui/newsession";
import { SubagentDoneModal } from "./src/ui/timeline";
import { ManagerContextModal } from "./src/ui/manager/context-modal";
import { ResourcesModal } from "./src/ui/resources";
import { AutomationsModal } from "./src/ui/automations";
import { InspectorModal } from "./src/ui/inspector";
import { AlertDetail } from "./src/ui/alerts";
import { UsageDialog } from "./src/ui/usage";
import { ImagePreview } from "./src/ui/image-preview";
import { Annotate } from "./src/ui/annotate";
import { ManagerStage } from "./src/ui/manager/stage";
import { installManager } from "./src/core/manager";
import { cancelDictation, microphoneAvailable, startDictation, stopDictation } from "./src/dictation";
import { projectTitle, sessionTitle, trayModel } from "./src/tray-logic";
import trayIcon from "./src/icons/tray.svg";
import trayAttentionIcon from "./src/icons/tray-attention.svg";
import { ProjectsOverviewHost } from "./src/ui/projects-overview";
import { AddProject, Blocking, Confirm, Drawers, Palette, Picker, RenameSession, SkillChecklist, FileOperationDialog, WorktreeInfo } from "./src/ui/overlays";
import { RecorderModal } from "./src/ui/recorder";
import { SessionSwitcher } from "./src/ui/switcher";
import { ConnectScreen, coreEditing } from "./src/ui/connect";
import { Splash, splashDone } from "./src/ui/splash";
import { Onboarding } from "./src/ui/onboarding";
import { onboardingOffered, openOnboarding, shouldOfferOnboarding } from "./src/onboarding";
import { bindKeys, rightIsOpen, rightWidthHint } from "./src/commands";
import { config, coreReady, coreUrl, listRev, m, model, selectSession, isNarrow, leftOpen, loadPrefs, native, phone, phonePage, railShown, reloading, startApp, syncView, themeChoice, viewed } from "./src/store";
import { installPwa } from "./src/pwa";
import { setColorScheme } from "nsh";
// A value import, though nothing is read from it: `nsh package` links a native UI set into the web runtime only
// when the bundle imports it, and the modules look it up by name (`nativeModule`), which the packager cannot see.
import "nexus/native";

/** The system tray: projects and session status as a menu, and the icon marks a session that needs attention. */
function installTray(window: ReturnType<typeof currentWindow>) {
  m();
  const t = trayModel(model.projects.values(), model.sessions.values(), model.approvals.values(), model.questions.values(), model.running, model.unreadSessions);
  const open = (id: string) => { window.focus(); void selectSession(id); };
  Tray.set({
    icon: t.attention ? trayAttentionIcon : trayIcon,
    tooltip: t.tooltip,
    onClick: () => window.focus(),
    menu: [
      { label: "Open Nexus", onSelect: () => window.focus() },
      { type: "separator" },
      ...t.projects.map((p) => ({
        label: projectTitle(p),
        submenu: p.sessions.length
          ? [...p.sessions.map((s) => ({ label: sessionTitle(s), onSelect: () => open(s.id) })), ...(p.more ? [{ label: `${p.more} more…`, disabled: true }] : [])]
          : [{ label: "No sessions", disabled: true }],
      })),
      ...(t.projects.length ? [{ type: "separator" as const }] : []),
      { role: "quit" as const },
    ],
  });
}

/** Rebuild the tray at most once a second: model events can arrive dozens of times a second, but a system
 *  menu does not need every one of them. The trailing rebuild catches the state the burst ended on. */
let trayTimer: ReturnType<typeof setTimeout> | null = null;
let trayBuiltAt = 0;
function installTrayThrottled(window: ReturnType<typeof currentWindow>) {
  const now = Date.now();
  if (now - trayBuiltAt >= 1000) {
    trayBuiltAt = now;
    installTray(window);
    return;
  }
  if (trayTimer !== null) return;
  trayTimer = setTimeout(() => {
    trayTimer = null;
    trayBuiltAt = Date.now();
    installTray(window);
  }, 1000 - (now - trayBuiltAt));
}

function App() {
  // `currentWindow()` names a desktop window; the web, terminal and phone surfaces have none.
  const window = platform.os === "macos" || platform.os === "linux" || platform.os === "windows" ? currentWindow() : null;
  void loadPrefs().then(() => { if (themeChoice() !== "system") setColorScheme(themeChoice()); });
  startApp();
  installPwa((id) => void selectSession(id));
  bindKeys();
  installManager({ available: microphoneAvailable, start: startDictation, stop: async () => { await stopDictation(); }, cancel: cancelDictation });
  effect(() => { rightWidthHint.w = windowSize().width; });
  effect(() => { syncView(); });
  installFileWatch();
  if (!phone) installLayout();
  effect(() => { if (window && platform.os === "macos") window.set({ titleBar: { style: "hidden", height: 44 } }); });
  effect(() => { listRev(); if (window && !phone) installTrayThrottled(window); });
  void colorScheme;
  // First run: Core says this home has not seen the tour (ui.onboarded); it opens once the launch splash is gone.
  effect(() => { if (splashDone() && shouldOfferOnboarding(config(), phone, onboardingOffered())) openOnboarding(); });
  const leftPersistent = () => !isNarrow() && leftOpen();
  const rightPersistent = () => !isNarrow() && rightIsOpen(windowSize().width);
  const booting = () => native && !coreReady();
  const connect = () => (native && platform.os !== "macos" && (coreUrl() === null || coreEditing())) || (phone && coreEditing());
  return (
    <View class="flex-1 bg-background text-[16px] leading-6" testID="app">
      <If when={reloading()} else={<If when={booting()} else={<If when={connect()} else={<View class="flex-1 min-h-0">
        <If when={phone} else={<>
        <Header />
        <View class="flex-1 min-h-0">
          <View class="flex-1 flex-row min-h-0">
            <If when={railShown()}><SessionRail /></If>
            <If when={leftPersistent()}><LeftSidebar /></If>
            <Centre />
            <If when={rightPersistent()}><RightSidebar /></If>
          </View>
          <Drawers />
        </View>
        </>}><PhoneShell /></If>
        <If when={!phone}><Onboarding /></If>
        <If when={!phone}><RecorderModal /></If>
        <If when={!phone}><AutomationsModal /></If>
        <ContextDetailModal />
        <SubagentDoneModal />
        <ResourcesModal />
        <InspectorModal />
        <Palette />
        <SessionSwitcher />
        <Picker />
        <ProjectsOverviewHost />
        <SkillChecklist />
        <AlertDetail />
        <UsageDialog />
        <ImagePreview />
        <Annotate />
        <RenameSession />
        <WorktreeInfo />
        <FileOperationDialog />
        <Confirm />
        <AddProject />
        <Blocking />
        <ManagerStage />
        <ManagerContextModal />
      </View>}>
        <ConnectScreen />
      </If>}>
        <View class="flex-1 bg-background" />
      </If>}>
        <View class="flex-1 bg-background" />
      </If>
      <Splash />
    </View>
  );
}
mount(App);
