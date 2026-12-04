// The phone's keyboard height. With iOS standalone + black-translucent, the layout viewport (and NSH's keyboard
// measurement) can be short by the status-bar height while the visual viewport is full. At rest that shows up as a
// small constant "keyboard" height; the first measurement before any editable is focused records it, and later real
// keyboards are corrected by the same constant. The app bundle's globalThis is NSH's sandbox, so this uses only the
// reactive nsh values, not the page's innerHeight or visualViewport.
import { keyboardFrame, signal } from "nsh";

const viewportGap = signal(0);

type SandboxDocument = {
  document?: { activeElement?: { tagName?: string; isContentEditable?: boolean } | null } | null;
};

function editableFocused(): boolean {
  const el = (globalThis as unknown as SandboxDocument).document?.activeElement;
  return !!el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.isContentEditable === true);
}

/**
 * Record the at-rest shortfall. call it repeatedly: when no input is focused a small keyboard height is the phantom
 * status-bar gap (0 on a full visual viewport), and a real keyboard (larger) leaves the last recorded gap alone.
 */
export function measurePhoneViewportGap(): void {
  if (editableFocused()) return;
  const height = keyboardFrame().height;
  if (height >= 0 && height < 120) viewportGap.set(height);
}

export function phoneKeyboardHeight(): number {
  // A real keyboard is taller than the recorded at-rest gap; only the phantom at-rest reading is zeroed.
  const height = keyboardFrame().height;
  return height <= viewportGap() ? 0 : height;
}
