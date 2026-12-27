// Push-to-talk recording for the Nexus extension. This document owns the microphone and posts
// mono 16 kHz PCM16 WAVs to Core's extension-only transcribe route; the page never sees audio.
let rec = null;
let cfg = null;
const SETTINGS = 'Voice needs the speech model: Settings > Voice';

const send = (msg) => { chrome.runtime.sendMessage(msg).catch(() => {}); };
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function config() {
  if (cfg) return cfg;
  const res = await fetch(chrome.runtime.getURL('config.json'));
  cfg = await res.json();
  return cfg;
}

async function transcribe(wav, partial) {
  let c;
  try { c = await config(); } catch (_) { throw { code: 'unavailable', message: "Voice isn't available: extension config missing" }; }
  const url = c.core.replace(/\/$/, '') + '/api/browser/ext/transcribe' + (partial ? '?partial=1' : '');
  let res;
  try {
    res = await fetch(url, { method: 'POST', headers: { 'content-type': 'audio/wav', authorization: 'Bearer ' + c.token }, body: wav });
  } catch (_) {
    throw { code: 'failed', message: 'Voice transcription failed' };
  }
  if (res.status === 404) throw { code: 'unavailable', message: "Voice isn't available: Core has no voice route" };
  if (res.status === 409) return { busy: true };
  if (res.status === 503) {
    let body = {};
    try { body = await res.json(); } catch (_) {}
    throw { code: body.code || 'no_model', message: body.error || SETTINGS };
  }
  if (!res.ok) throw { code: 'failed', message: 'Voice transcription failed' };
  let body = {};
  try { body = await res.json(); } catch (_) {}
  return { text: typeof body.text === 'string' ? body.text : '' };
}

function cleanup(current) {
  try { current.processor.disconnect(); } catch (_) {}
  try { current.source.disconnect(); } catch (_) {}
  try { current.mute.disconnect(); } catch (_) {}
  for (const track of current.stream.getTracks()) track.stop();
  try { current.ctx.close(); } catch (_) {}
}

function fail(id, error) {
  const current = rec;
  if (current && current.id === id) {
    rec = null;
    clearInterval(current.timer);
    cleanup(current);
  }
  send({ type: 'voice-error', id, error: error && error.message, code: (error && error.code) || 'failed' });
}

async function start(id) {
  if (rec) {
    send({ type: 'voice-error', id, error: 'Voice is already recording', code: 'busy' });
    return;
  }
  let stream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({ audio: {
      channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true,
    } });
  } catch (error) {
    const denied = error && (error.name === 'NotAllowedError' || error.name === 'SecurityError');
    send({ type: 'voice-error', id, error: denied ? 'Microphone blocked for Nexus Browser' : 'Microphone is unavailable',
      code: 'mic_denied' });
    return;
  }
  const ctx = new AudioContext();
  try { await ctx.resume(); } catch (_) {}
  const source = ctx.createMediaStreamSource(stream);
  const processor = ctx.createScriptProcessor(4096, 1, 1);
  const mute = ctx.createGain();
  mute.gain.value = 0;
  const current = { id, stream, ctx, source, processor, mute, chunks: [], sampleRate: ctx.sampleRate, timer: 0, busy: false };
  rec = current;
  processor.onaudioprocess = (event) => {
    if (rec !== current) return;
    current.chunks.push(new Float32Array(event.inputBuffer.getChannelData(0)));
  };
  source.connect(processor);
  processor.connect(mute);
  mute.connect(ctx.destination);
  send({ type: 'voice-recording', id });
  current.timer = setInterval(() => partial(current), 600);
}

async function partial(current) {
  if (rec !== current || current.busy || !current.chunks.length) return;
  current.busy = true;
  try {
    const result = await transcribe(encodeWav(current.chunks, current.sampleRate), true);
    if (rec !== current || result.busy) return;
    if (result.text) send({ type: 'voice-partial', id: current.id, text: result.text });
  } catch (error) {
    fail(current.id, error);
  } finally {
    current.busy = false;
  }
}

async function stop(id) {
  const current = rec;
  if (!current || current.id !== id) return;
  rec = null;
  clearInterval(current.timer);
  const wav = encodeWav(current.chunks, current.sampleRate);
  cleanup(current);
  for (let attempt = 0; attempt < 6; attempt++) {
    try {
      const result = await transcribe(wav, false);
      if (result.busy) { await sleep(200); continue; }
      send({ type: 'voice-final', id, text: result.text || '' });
      return;
    } catch (error) {
      send({ type: 'voice-error', id, error: error.message, code: error.code });
      return;
    }
  }
  send({ type: 'voice-error', id, error: 'Voice is busy', code: 'busy' });
}

function cancel(id) {
  const current = rec;
  if (current && current.id === id) {
    rec = null;
    clearInterval(current.timer);
    cleanup(current);
  }
  send({ type: 'voice-cancelled', id });
}

function encodeWav(chunks, inputRate) {
  let total = 0;
  for (const chunk of chunks) total += chunk.length;
  const merged = new Float32Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.length;
  }
  const pcm = resample(merged, inputRate, 16000);
  const buffer = new ArrayBuffer(44 + pcm.length * 2);
  const view = new DataView(buffer);
  const text = (at, value) => { for (let i = 0; i < value.length; i++) view.setUint8(at + i, value.charCodeAt(i)); };
  text(0, 'RIFF');
  view.setUint32(4, 36 + pcm.length * 2, true);
  text(8, 'WAVE');
  text(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, 16000, true);
  view.setUint32(28, 32000, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  text(36, 'data');
  view.setUint32(40, pcm.length * 2, true);
  for (let i = 0; i < pcm.length; i++) {
    const sample = Math.max(-1, Math.min(1, pcm[i]));
    view.setInt16(44 + i * 2, sample < 0 ? sample * 0x8000 : sample * 0x7fff, true);
  }
  return new Blob([buffer], { type: 'audio/wav' });
}

function resample(input, inputRate, outputRate) {
  if (inputRate === outputRate) return input;
  const length = Math.max(0, Math.floor(input.length * outputRate / inputRate));
  const output = new Float32Array(length);
  const ratio = inputRate / outputRate;
  for (let i = 0; i < length; i++) {
    const position = i * ratio;
    const index = Math.floor(position);
    const fraction = position - index;
    const first = input[index] || 0;
    const second = index + 1 < input.length ? input[index + 1] : first;
    output[i] = first + (second - first) * fraction;
  }
  return output;
}

chrome.runtime.onMessage.addListener((msg, sender, respond) => {
  if (sender.tab) return; // pages' own voice messages go to the worker, which relays them
  if (!msg || typeof msg.id !== 'string') return;
  if (msg.type === 'voice-start') { start(msg.id); respond({ ok: true }); }
  else if (msg.type === 'voice-stop') stop(msg.id);
  else if (msg.type === 'voice-cancel') cancel(msg.id);
});
