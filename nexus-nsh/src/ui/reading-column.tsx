// One reading column for the timeline and the new-session starting context (TUI D04/I9):
// every card shares the column's left edge, and prose/activity use the same inner inset.
import { View } from "nsh";
import type { JSX } from "nsh";
import { width } from "../store";

/** A fixed compact gutter, like the Rust TUI, leaves the available width to the conversation. */
export function timelineColumnClass(w: number): string {
  return w < 640 ? "px-4" : w >= 1100 ? "px-8" : "px-6";
}

/** The inset in pixels, for tests and the docs; the class above is what lays it out. */
export function timelineColumnPx(w: number): number {
  return w < 640 ? 16 : w >= 1100 ? 32 : 24;
}

/** The same inset the timeline uses, for the new-session starting context. */
export const columnClass = () => timelineColumnClass(width());

/** A card's inner inset; assistant prose and activity rows start at this same text edge. */
export const CARD_INSET = "px-4";
/** The one text edge: prose, cards and full rows all start 16 px inside the column. */
export const TEXT_INSET = "px-4";
/** Prose and activity rows sit one card inset in from the column edge. */
export const TEXT_INDENT = "pl-4";
/** User bands and activity affordances share the same crisp text edge. */
export const TURN_INSET = "px-4";
export const USER_BAND_INSET = "px-4";
/** The activity row's chevron slot starts on the shared turn text edge. */
export const ACTIVITY_CHEVRON = "w-4 shrink-0 -ml-1 mr-1 items-center";

/** Match visible strokes, not SVG canvases: code and shell have more empty space. */
export function activityIconSize(name: string): number {
  if (name.startsWith("chevron-") || name === "code") return 14;
  if (name === "shell") return 12;
  if (name === "session") return 11;
  if (name === "edit" || name === "search") return 10;
  return 9;
}

export function TimelineColumn(p: { class?: string; style?: Record<string, string | number>; testID?: string; children?: JSX.Element; onLayout?: (b: any) => void }) {
  return (
    <View class={`w-full ${columnClass()} ${p.class ?? ""}`} style={{ maxWidth: 860, alignSelf: "center", ...p.style }} testID={p.testID} onLayout={p.onLayout}>
      {p.children}
    </View>
  );
}
