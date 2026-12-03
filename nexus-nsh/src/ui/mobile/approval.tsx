import { Text, View } from "nsh";
import { Button } from "nsh/base";
import { FOCUS, T, TS } from "../kit";

/**
 * The phone's approval choices (plans/05 sections 5.2 and 5.5): the command in a compact block, then `Deny`,
 * `Always allow` and `Allow once` as three pills in one row, `Allow once` the primary. There is no separate note field:
 * the composer below the card says "Or tell it what to do instead…", and sending from it (or pressing Deny with text in
 * it) denies with that text as the note. 48 px targets. "Always allow" is the desktop's "Allow for session".
 *
 * A non-grantable card (plan 62.6's hand-back card) has no Always allow. A take-control card labels its ends
 * `Hand back` and `Keep control`, the same words as the TUI and NSH desktop.
 */
export function PhoneApprovalChoices(p: {
  id: string; command: string; busy: boolean; live: boolean; grantable: boolean; control: boolean;
  onAllowOnce: () => void; onAllowSession: () => void; onDeny: () => void;
}) {
  const off = () => p.busy || !p.live;
  const pill = `flex-1 min-h-12 items-center justify-center rounded-(--radius) disabled:opacity-50 ${FOCUS}`;
  const label = `${TS.base} font-medium`;
  const allow = () => p.control ? "Hand back" : "Allow once";
  const deny = () => p.control ? "Keep control" : "Deny";
  return (
    <View class="gap-3" testID="phone-approval">
      <View class="rounded-(--radius-card) bg-background px-3 py-2.5" testID="waiting-compact">
        <Text style={{ numberOfLines: 4, userSelect: "text" }} class="font-mono text-[14px] leading-5 text-foreground">{p.command}</Text>
      </View>
      <View class="flex-row gap-2">
        <Button onPress={p.onDeny} disabled={off()} testID="deny" accessibilityLabel={deny()}
          class={`${pill} bg-diff-del-bg active:opacity-80`}>
          <Text class={`${label} font-semibold text-error`}>{deny()}</Text>
        </Button>
        <If when={p.grantable}>
          <Button onPress={p.onAllowSession} disabled={off()} testID="allow-session" accessibilityLabel="Always allow, for this session"
            class={`${pill} bg-phone-control active:opacity-70`}>
            <Text style={{ numberOfLines: 1 }} class={`${label} font-medium text-foreground`}>Always allow</Text>
          </Button>
        </If>
        <Button onPress={p.onAllowOnce} disabled={off()} testID="allow-once" accessibilityLabel={allow()}
          class={`${pill} bg-foreground active:opacity-80`}>
          <Text style={{ numberOfLines: 1 }} class={`${label} font-semibold text-background`}>{allow()}</Text>
        </Button>
      </View>
      <If when={p.grantable}>
        <Text class={`${T.meta} text-center`} testID="allow-session-note">Always allow covers this session only.</Text>
      </If>
    </View>
  );
}
