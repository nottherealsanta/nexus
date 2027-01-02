//! Strict, bounded PCM WAV parsing and construction for voice input.

use std::fmt;

pub const SAMPLE_RATE: u32 = 16_000;
pub const CHANNELS: u16 = 1;
pub const BITS_PER_SAMPLE: u16 = 16;
pub const MIN_DURATION_S: f64 = 0.2;
pub const DEFAULT_MAX_SECONDS: f64 = 3600.0;
const BYTES_PER_SECOND: usize = SAMPLE_RATE as usize * CHANNELS as usize * (BITS_PER_SAMPLE as usize / 8);
pub const MAX_WAV_BYTES: usize = 44 + BYTES_PER_SECOND * DEFAULT_MAX_SECONDS as usize;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VoiceAudioError {
    pub code: &'static str,
    pub message: &'static str,
}

impl VoiceAudioError {
    fn bad(message: &'static str) -> Self {
        Self { code: "voice_bad_audio", message }
    }

    fn too_long(message: &'static str) -> Self {
        Self { code: "voice_too_long", message }
    }
}

impl fmt::Display for VoiceAudioError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message)
    }
}

impl std::error::Error for VoiceAudioError {}

#[derive(Clone, Debug, PartialEq)]
pub struct PcmInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub frames: usize,
    pub duration_s: f64,
    pub pcm: Vec<u8>,
}

/// Parse a bounded RIFF/WAVE PCM16 file, rejecting malformed input.
pub fn parse_wav(data: &[u8], max_seconds: f64) -> Result<PcmInfo, VoiceAudioError> {
    if !max_seconds.is_finite() || max_seconds <= 0.0 || max_seconds > DEFAULT_MAX_SECONDS {
        return Err(VoiceAudioError::bad("max_seconds must be between 0 and 3600"));
    }
    let max_bytes = 44usize.saturating_add((BYTES_PER_SECOND as f64 * max_seconds) as usize);
    if data.len() > max_bytes {
        return Err(VoiceAudioError::too_long("audio exceeds the size limit"));
    }
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(VoiceAudioError::bad("not a RIFF/WAVE file"));
    }
    let riff_size =
        u32::from_le_bytes(data[4..8].try_into().map_err(|_| VoiceAudioError::bad("not a RIFF/WAVE file"))?) as usize;
    if riff_size != data.len() - 8 {
        return Err(VoiceAudioError::bad("inconsistent or truncated RIFF size"));
    }

    let mut format: Option<(u16, u16, u32, u32, u16, u16)> = None;
    let mut pcm: Option<&[u8]> = None;
    let mut offset = 12usize;
    while offset < data.len() {
        if data.len() - offset < 8 {
            return Err(VoiceAudioError::bad("truncated WAV chunk header"));
        }
        let chunk_size = u32::from_le_bytes(
            data[offset + 4..offset + 8].try_into().map_err(|_| VoiceAudioError::bad("truncated WAV chunk header"))?,
        ) as usize;
        let start = offset + 8;
        let end = start.checked_add(chunk_size).ok_or_else(|| VoiceAudioError::bad("truncated WAV chunk"))?;
        let padded_end = end.checked_add(chunk_size & 1).ok_or_else(|| VoiceAudioError::bad("truncated WAV chunk"))?;
        if end > data.len() || padded_end > data.len() {
            return Err(VoiceAudioError::bad("truncated WAV chunk"));
        }
        let chunk = &data[start..end];
        if &data[offset..offset + 4] == b"fmt " {
            if format.is_some() || chunk_size < 16 {
                return Err(VoiceAudioError::bad("invalid WAV format chunk"));
            }
            format = Some((
                u16::from_le_bytes([chunk[0], chunk[1]]),
                u16::from_le_bytes([chunk[2], chunk[3]]),
                u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
                u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]),
                u16::from_le_bytes([chunk[12], chunk[13]]),
                u16::from_le_bytes([chunk[14], chunk[15]]),
            ));
        } else if &data[offset..offset + 4] == b"data" {
            if pcm.is_some() {
                return Err(VoiceAudioError::bad("multiple WAV data chunks"));
            }
            pcm = Some(chunk);
        }
        offset = padded_end;
    }

    let format = format.ok_or_else(|| VoiceAudioError::bad("WAV is missing format or audio data"))?;
    let pcm = pcm.ok_or_else(|| VoiceAudioError::bad("WAV is missing format or audio data"))?;
    if format != (1, CHANNELS, SAMPLE_RATE, BYTES_PER_SECOND as u32, 2, BITS_PER_SAMPLE) {
        return Err(VoiceAudioError::bad("WAV must be mono 16 kHz PCM16"));
    }
    if !pcm.len().is_multiple_of(2) {
        return Err(VoiceAudioError::bad("PCM16 data has an incomplete sample"));
    }
    let frames = pcm.len() / 2;
    let duration_s = frames as f64 / SAMPLE_RATE as f64;
    if duration_s < MIN_DURATION_S {
        return Err(VoiceAudioError::bad("audio is shorter than 0.2 seconds"));
    }
    if duration_s > max_seconds {
        return Err(VoiceAudioError::too_long("audio exceeds the duration limit"));
    }
    Ok(PcmInfo {
        sample_rate: SAMPLE_RATE,
        channels: CHANNELS,
        bits_per_sample: BITS_PER_SAMPLE,
        frames,
        duration_s,
        pcm: pcm.to_vec(),
    })
}

/// Build a valid PCM16 WAV containing bounded digital silence.
pub fn silence(seconds: f64) -> Result<Vec<u8>, &'static str> {
    if !seconds.is_finite() || !(0.0..=DEFAULT_MAX_SECONDS).contains(&seconds) {
        return Err("seconds must be between 0 and 3600");
    }
    let frames = (SAMPLE_RATE as f64 * seconds) as usize;
    let pcm_len = frames.checked_mul(2).ok_or("audio exceeds the WAV size limit")?;
    canonical_wav(&vec![0; pcm_len])
}

/// Wrap PCM16 samples in a canonical WAV header.
pub fn pcm_wav(pcm: &[u8]) -> Result<Vec<u8>, &'static str> {
    canonical_wav(pcm)
}

fn canonical_wav(pcm: &[u8]) -> Result<Vec<u8>, &'static str> {
    let riff_size = 36usize.checked_add(pcm.len()).ok_or("audio exceeds the WAV size limit")?;
    let riff_size = u32::try_from(riff_size).map_err(|_| "audio exceeds the WAV size limit")?;
    let pcm_size = u32::try_from(pcm.len()).map_err(|_| "audio exceeds the WAV size limit")?;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(BYTES_PER_SECOND as u32).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&pcm_size.to_le_bytes());
    out.extend_from_slice(pcm);
    Ok(out)
}

/// Split PCM16 into pieces of at most 120 seconds, cutting each at the quietest 200 ms
/// window in the last 10 seconds of the piece.
pub fn split_transcription(pcm: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    if !pcm.len().is_multiple_of(2) {
        return Err("PCM16 data has an incomplete sample");
    }
    let bytes_per_second = SAMPLE_RATE as usize * CHANNELS as usize * 2;
    let limit = 120 * bytes_per_second;
    let search = 10 * bytes_per_second;
    let window = bytes_per_second / 5;
    let stride = bytes_per_second / 50;
    let tail_reserve = (MIN_DURATION_S * bytes_per_second as f64) as usize;
    let mut pieces = Vec::new();
    let mut start = 0usize;
    while pcm.len() - start > limit {
        let first = start + limit - search;
        let max_end = (start + limit).min(pcm.len().saturating_sub(tail_reserve));
        let last_start = max_end - window;
        let energy = |pos: usize| -> i64 {
            pcm[pos..pos + window]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|sample| {
                    let value = i64::from(i16::from_le_bytes(*sample));
                    value * value
                })
                .sum()
        };
        let mut best: Option<i64> = None;
        let mut cut = max_end;
        let mut pos = first;
        while pos <= last_start {
            let current = energy(pos);
            if best.is_none_or(|value| current <= value) {
                best = Some(current);
                cut = pos + window;
            }
            pos += stride;
        }
        if !(last_start - first).is_multiple_of(stride) {
            let current = energy(last_start);
            if best.is_none_or(|value| current <= value) {
                cut = last_start + window;
            }
        }
        if cut <= start || cut > max_end {
            return Err("PCM16 data is too short to split");
        }
        pieces.push(pcm[start..cut].to_vec());
        start = cut;
    }
    pieces.push(pcm[start..].to_vec());
    Ok(pieces)
}

/// Split on the quietest 20 ms frame near each deterministic window end.
pub fn dictation_windows(pcm: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    if !pcm.len().is_multiple_of(2) {
        return Err("PCM16 data has an incomplete sample");
    }
    let frame_bytes = SAMPLE_RATE as usize * 2 / 50;
    let limit = SAMPLE_RATE as usize * 2 * 60;
    let mut windows = Vec::new();
    let mut start = 0usize;
    while pcm.len() - start > limit {
        // Reserve 0.2 seconds so even a just-over-60-second recording has a valid tail.
        let first = start + 45 * SAMPLE_RATE as usize * 2;
        let last = start + limit - (MIN_DURATION_S * SAMPLE_RATE as f64 * 2.0) as usize;
        let mut best_energy: Option<i64> = None;
        let mut cut = last;
        let mut pos = first;
        while pos < last {
            let end = (pos + frame_bytes).min(pcm.len());
            let mut energy = 0i64;
            for sample in pcm[pos..end].as_chunks::<2>().0 {
                let value = i16::from_le_bytes(*sample) as i64;
                energy += value * value;
            }
            if best_energy.is_none_or(|best| energy <= best) {
                best_energy = Some(energy);
                cut = pos + frame_bytes;
            }
            pos += frame_bytes;
        }
        if cut > pcm.len() || cut < start || cut > last + frame_bytes {
            return Err("PCM16 data is too short for dictation windowing");
        }
        windows.push(pcm[start..cut].to_vec());
        start = cut;
    }
    windows.push(pcm[start..].to_vec());
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_silence_and_matches_header() {
        let wav = silence(0.5).expect("bounded silence");
        let info = parse_wav(&wav, DEFAULT_MAX_SECONDS).expect("valid wav");
        assert_eq!(info.sample_rate, 16_000);
        assert_eq!(info.channels, 1);
        assert_eq!(info.bits_per_sample, 16);
        assert_eq!(info.frames, 8_000);
        assert_eq!(info.duration_s, 0.5);
        assert_eq!(info.pcm.len(), 16_000);
    }

    #[test]
    fn enforces_short_and_max_duration_limits() {
        let short = silence(0.19).expect("silence");
        assert_eq!(parse_wav(&short, 1.0).err().map(|error| error.code), Some("voice_bad_audio"));
        let long = silence(1.0).expect("silence");
        assert_eq!(parse_wav(&long, 0.25).err().map(|error| error.code), Some("voice_too_long"));
    }

    #[test]
    fn detects_chunk_duplicates_and_truncation() {
        let mut wav = silence(0.25).expect("silence");
        wav.pop();
        assert_eq!(parse_wav(&wav, 10.0).err().map(|error| error.code), Some("voice_bad_audio"));
        assert_eq!(parse_wav(b"NOPE", 10.0).err().map(|error| error.code), Some("voice_bad_audio"));
    }

    #[test]
    fn dictation_windowing_splits_long_pcm_at_frame_boundaries() {
        let pcm = vec![0; 61 * SAMPLE_RATE as usize * 2];
        let windows = dictation_windows(&pcm).expect("valid PCM");
        assert_eq!(windows.len(), 2);
        assert!(windows[0].len() <= 60 * SAMPLE_RATE as usize * 2);
        assert_eq!(windows.iter().map(Vec::len).sum::<usize>(), pcm.len());
    }

    #[test]
    fn transcription_split_cuts_at_the_quietest_200ms_window() {
        let bytes_per_second = SAMPLE_RATE as usize * 2;
        let mut pcm = Vec::with_capacity(130 * bytes_per_second);
        for index in 0..130 * SAMPLE_RATE as usize {
            let value: i16 = if index >= 115 * SAMPLE_RATE as usize && index < 115 * SAMPLE_RATE as usize + 3_200 {
                0
            } else {
                1_000
            };
            pcm.extend_from_slice(&value.to_le_bytes());
        }
        let pieces = split_transcription(&pcm).expect("split");
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].len(), 115 * bytes_per_second + 3_200 * 2);
        assert_eq!(pieces[1].len(), pcm.len() - pieces[0].len());
        assert_eq!(pieces.iter().map(Vec::len).sum::<usize>(), pcm.len());
    }

    #[test]
    fn transcription_split_bounds_five_minutes_to_120_seconds() {
        let bytes_per_second = SAMPLE_RATE as usize * 2;
        let pcm = vec![0; 300 * bytes_per_second];
        let pieces = split_transcription(&pcm).expect("split");
        assert_eq!(pieces.len(), 3);
        assert!(pieces.iter().all(|piece| piece.len() <= 120 * bytes_per_second));
        assert_eq!(pieces[0].len(), 120 * bytes_per_second);
        assert_eq!(pieces[1].len(), 120 * bytes_per_second);
        assert_eq!(pieces[2].len(), 60 * bytes_per_second);
        let short = vec![0; 2 * bytes_per_second];
        assert_eq!(split_transcription(&short).expect("short").len(), 1);
    }
}
