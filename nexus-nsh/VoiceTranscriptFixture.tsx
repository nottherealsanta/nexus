// Drives the composer's voice signals without requiring a real microphone in the web test.
import "./App";
import { effect } from "nsh";
import { draftKey } from "./src/commands";
import { cancelDictation } from "./src/dictation";
import { appendTranscript } from "./src/dictation-logic";
import { draft } from "./src/store";
import { dictationPhase, dictationPreview, dictationTarget } from "./src/voice-state";

effect(() => {
  const target = draftKey();
  const text = draft()[target] ?? "";
  if (text.includes("[start voice]")) {
    draft.update((all) => ({ ...all, [target]: text.replace("[start voice]", "") }));
    dictationTarget.set(target);
    dictationPhase.set("recording");
    dictationPreview.set("provisional speech that wraps across the composer when repeated ".repeat(30) + " " + "unbroken".repeat(160) + " LATESTWORDS");
  } else if (text.includes("[finish voice]")) {
    draft.update((all) => ({ ...all, [target]: appendTranscript(text.replace("[finish voice]", ""), "final speech") }));
    cancelDictation();
  }
});
