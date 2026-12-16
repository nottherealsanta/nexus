"""Streaming pitch-preserving time-stretch (WSOLA) for mono speech samples."""

import numpy as np


class TimeStretcher:
    """Speed up speech by `speed` while keeping pitch, across arbitrary chunks.

    Frames are ~30 ms with 50% Hann overlap-add at synthesis hop Hs. Each analysis
    frame starts near `frame * Hs * speed`, nudged within a small search window to
    best match the natural continuation of the previous frame, so phase stays
    continuous across overlaps and chunk boundaries. `speed == 1.0` is a pass-through.
    """

    def __init__(self, speed, sample_rate):
        self.speed = float(speed)
        if self.speed <= 0:
            raise ValueError("speed must be positive")
        self.passthrough = self.speed == 1.0
        if self.passthrough:
            return
        self.W = 2 * max(1, int(round(sample_rate * 0.015)))  # 30 ms window
        self.Hs = self.W // 2
        self.Ha = self.Hs * self.speed
        self.delta = max(1, self.W // 4)
        self.window = (0.5 - 0.5 * np.cos(2 * np.pi * np.arange(self.W) / self.W)).astype(np.float32)
        self.buf = np.zeros(0, np.float32)
        self.base = 0
        self.total_in = 0
        self.frame_idx = 0
        self.prev_pos = None
        self.out = np.zeros(0, np.float32)
        self.out_base = 0
        self.emitted = 0

    def _read(self, start, length):
        result = np.zeros(length, np.float32)
        buf_end = self.base + len(self.buf)
        s = max(start, self.base)
        e = min(start + length, buf_end)
        if e > s:
            result[s - start:e - start] = self.buf[s - self.base:e - self.base]
        return result

    def _choose(self, target, template):
        lo = max(0, target - self.delta)
        hi = target + self.delta
        region = self._read(lo, hi - lo + self.Hs)
        windows = np.lib.stride_tricks.sliding_window_view(region, self.Hs)
        scores = windows @ template
        norms = np.sqrt(np.einsum("ij,ij->i", windows, windows) * float(template @ template))
        scores = np.where(norms > 1e-9, scores / np.maximum(norms, 1e-9), -np.inf)
        return lo + int(np.argmax(scores))

    def _add_frame(self, pos, frame):
        rel = pos - self.out_base
        need = rel + self.W - len(self.out)
        if need > 0:
            self.out = np.concatenate([self.out, np.zeros(need, np.float32)])
        self.out[rel:rel + self.W] += frame * self.window

    def process(self, samples, final=False):
        samples = np.asarray(samples, dtype=np.float32).reshape(-1)
        if self.passthrough:
            return samples
        if len(samples):
            self.buf = np.concatenate([self.buf, samples])
            self.total_in += len(samples)
        total_out = int(round(self.total_in / self.speed))

        while True:
            target = int(round(self.frame_idx * self.Ha))
            if final:
                if target >= self.total_in:
                    break
            elif target + self.delta + self.W > self.total_in:
                break
            if self.prev_pos is None:
                pos = target
            else:
                template = self._read(self.prev_pos + self.Hs, self.Hs)
                pos = self._choose(target, template)
            self._add_frame(self.frame_idx * self.Hs, self._read(pos, self.W))
            self.prev_pos = pos
            self.frame_idx += 1

        complete = self.frame_idx * self.Hs
        limit = min(complete, total_out) if final else complete
        if limit < self.emitted:
            limit = self.emitted
        start = self.emitted
        start_rel = start - self.out_base
        result = self.out[start_rel:start_rel + (limit - start)].copy()
        self.emitted = limit

        if final:
            return result[:max(0, total_out - start)]
        # Drop consumed input and output, keeping the previous frame's tail for alignment.
        next_target = int(round(self.frame_idx * self.Ha))
        keep = self.base
        if self.prev_pos is not None:
            keep = min(self.prev_pos + self.Hs, next_target - self.delta)
        keep = max(0, keep)
        if keep > self.base:
            self.buf = self.buf[keep - self.base:].copy()
            self.base = keep
        if self.emitted > self.out_base:
            drop = self.emitted - self.out_base
            self.out = self.out[drop:].copy()
            self.out_base = self.emitted
        return result
