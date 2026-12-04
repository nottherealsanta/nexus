// Drives the composer's voice signals without requiring a real microphone in the web test.
import "./App";
import { effect } from "nsh";
import { draftKey } from "./src/commands";
import { draft } from "./src/store";
import { dictationPhase, dictationPreview, dictationSeconds, dictationTarget } from "./src/voice-state";
import scenario from "../interface/scenarios/voice-transcript.json";

// The real capture and transcription flow, with synthetic PCM instead of a device.
Object.defineProperty(Reflect.get(globalThis, "navigator"), "mediaDevices", { configurable: true, value: {
  getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
} });
Object.defineProperty(globalThis, "AudioContext", { configurable: true, value: class {
  sampleRate = 16_000;
  destination = {};
  async resume() {}
  async close() {}
  createMediaStreamSource() { return { connect() {}, disconnect() {} }; }
  createGain() { return { ...this.createMediaStreamSource(), gain: { value: 1 } }; }
  createScriptProcessor() {
    const node = { connect() {}, disconnect() { clearInterval(timer); }, onaudioprocess: null as ((e: unknown) => void) | null };
    const timer = setInterval(() => node.onaudioprocess?.({
      inputBuffer: { numberOfChannels: 1, getChannelData: () => new Float32Array(1024).fill(0.1) },
      outputBuffer: { numberOfChannels: 0 },
    }), 100);
    return node;
  }
} });

effect(() => {
  const target = draftKey();
  const text = draft()[target] ?? "";
  const marker = ["[long voice]", "[start voice]", "[finishing voice]", "[short voice]"].find((marker) => text.includes(marker));
  if (marker) {
    draft.update((all) => ({ ...all, [target]: text.replace(marker, "") }));
    dictationTarget.set(target);
    dictationPhase.set(marker === "[finishing voice]" ? "stopping" : "recording");
    dictationSeconds.set(marker === "[short voice]" ? scenario.minSeconds - 1 : scenario.minSeconds);
    dictationPreview.set(marker === "[long voice]"
      ? `${scenario.takeover.preview} that wraps across the composer when repeated `.repeat(30) + " " + "unbroken".repeat(160) + " LATESTWORDS"
      : scenario.takeover.preview);
  }
});
