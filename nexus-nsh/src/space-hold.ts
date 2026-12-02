/** Hold Ctrl+Space in the composer to dictate; release to stop and keep the words. */
export const SPACE_HOLD_MS = 350;

export interface SpaceHoldDeps {
  /** Whether a Ctrl+Space press may begin a hold now (empty composer, nothing else dictating). */
  eligible: () => boolean;
  start: () => void;
  stop: () => void;
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (id: unknown) => void;
}

export interface SpaceKey {
  key: string;
  repeat: boolean;
  modifiers?: Partial<Record<"shift" | "ctrl" | "alt" | "meta", boolean>>;
}

export function createSpaceHold(deps: SpaceHoldDeps) {
  const setTimer = deps.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer = deps.clearTimer ?? ((id) => clearTimeout(id as ReturnType<typeof setTimeout>));
  let timer: unknown = null;
  let pressed = false;
  let active = false;

  const clear = () => {
    if (timer !== null) { clearTimer(timer); timer = null; }
  };
  const release = () => {
    clear();
    pressed = false;
    if (active) { active = false; deps.stop(); }
  };

  return {
    engaged: () => pressed,
    down(e: SpaceKey) {
      if (e.key !== " ") { if (pressed && !/^(Control|Shift|Alt|Meta)$/.test(e.key)) release(); return; }
      const m = e.modifiers ?? {};
      if (!m.ctrl || m.shift || m.alt || m.meta) return;
      if (pressed) return;
      if (e.repeat || !deps.eligible()) return;
      pressed = true;
      timer = setTimer(() => {
        timer = null;
        if (!pressed) return;
        active = true;
        deps.start();
      }, SPACE_HOLD_MS);
    },
    up(e: { key: string }) { if (e.key === " ") release(); },
    blur: release,
  };
}
