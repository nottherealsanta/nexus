// One modal recipe (DESIGN_PLAN D13): a borderless raised block over the scrim, 24 px
// padding and the shadow `0 12px 40px rgb(0 0 0 / .4)`. Title first,
// key hints last. Rows are 32 px with a selection band.
import { Text, View, windowSize } from "nsh";
import type { JSX } from "nsh";
import { Dialog } from "nsh/base";
import { T, TS } from "./kit";
import { config, isNarrow } from "../store";

export const SCRIM = "bg-black/65";
const SHADOW = "0 12px 40px rgb(0 0 0 / 0.4)";
const WIDTH = { small: 500, medium: 600, large: 740, settings: 960 };

/** Room for a scrollable body after padding, title, footer and any extra controls. */
export const modalBodyHeight = (extra = 0) => Math.max(48, Math.floor(windowSize().height * 0.70) - 140 - extra);

export function Modal(p: {
  size?: "small" | "medium" | "large" | "settings"; testID?: string; label: string; scrim?: string;
  onCancel: () => void; onOpenChange?: (open: boolean) => void; closeOnBackdropPress?: boolean;
  padded?: boolean; tall?: boolean; children?: JSX.Element;
}) {
  return (
    <Dialog
      open closeOnEscape={false} onCancel={p.onCancel} closeOnBackdropPress={p.closeOnBackdropPress ?? true}
      onOpenChange={({ open }) => p.onOpenChange?.(open)} animation={config()?.values?.ui?.reduced_motion ? "none" : "fade"} backdropClass={p.scrim ?? SCRIM}
      style={{ pointerEvents: "box-none" }} class="absolute inset-0 px-3 items-center justify-center"
    >
      <View testID={p.testID ? `${p.testID}-shell` : undefined}
        style={{ boxShadow: SHADOW, width: isNarrow() ? "100%" : WIDTH[p.size ?? "medium"], maxWidth: "100%", pointerEvents: "auto" }}
        class={`${p.tall ? "max-h-[90%]" : "max-h-[70%]"} rounded-(--radius-card) border border-border bg-popover overflow-hidden ${p.padded === false ? "" : "px-5 pt-[18px] pb-3"}`}>
        <View accessibilityLabel={p.label} testID={p.testID} class="min-h-0">
          {p.children}
        </View>
      </View>
    </Dialog>
  );
}

/** The title uses the full row; dismissal belongs in the footer. */
export function ModalTitle(p: { title: string }) {
  return (
    <View class="flex-row items-center min-h-8 gap-3">
      <Text class={`flex-1 ${TS.title} font-semibold text-popover-foreground`}>{p.title}</Text>
    </View>
  );
}

/**
 * The last row: key hints on the left, an optional count on the right. A hint
 * given as segments is drawn as the TUI's hint row is: each part on its own,
 * separated by `·`, so every key/verb pair keeps its own weight and name.
 */
export function ModalFooter(p: { hints: string | readonly string[]; right?: string }) {
  const parts = () => typeof p.hints === "string" ? [p.hints] : p.hints;
  return (
    <View class="flex-row items-center gap-3 pt-3">
      <View class={`flex-1 flex-row flex-wrap items-center gap-x-2 gap-y-1 ${T.meta}`}>
        {() => parts().map((hint, i) => (<>
          <If when={i > 0}><Text class={T.meta}>·</Text></If>
          <Text class={T.meta}>{hint}</Text>
        </>))}
      </View>
      <If when={!!p.right}><Text class={T.meta}>{p.right!}</Text></If>
    </View>
  );
}

/** A muted section heading (also used by Settings). */
export function Heading(p: { text: string; first?: boolean }) {
  return <Text class={`${T.section} ${p.first ? "pt-1" : "pt-5"} pb-1.5`}>{p.text}</Text>;
}
