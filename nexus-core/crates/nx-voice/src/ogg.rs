//! Ogg/Opus voice note decoding to 16 kHz mono PCM16 and transcription of long notes.

use std::io::Cursor;

use audiopus::{Channels, MutSignals, SampleRate, coder::Decoder, packet::Packet};
use ogg::PacketReader;

use crate::{
    audio::{self, BITS_PER_SAMPLE, CHANNELS, MIN_DURATION_S, PcmInfo, SAMPLE_RATE, VoiceAudioError},
    manager::VoiceManager,
    model::VoiceError,
};

/// WhatsApp voice notes longer than this are refused before they can fill memory.
pub const MAX_OGG_SECONDS: f64 = 900.0;
const MAX_OPUS_FRAME_SAMPLES_16K: usize = 1920;
/// The most a final granule position may cut from the end: one second of encoder padding.
const MAX_END_TRIM_16K: u128 = 16_000;

fn bad(message: &'static str) -> VoiceAudioError {
    VoiceAudioError { code: "voice_bad_audio", message }
}

fn too_long() -> VoiceAudioError {
    VoiceAudioError { code: "voice_too_long", message: "audio exceeds the 15 minute limit" }
}

/// Decode an Ogg/Opus stream into 16 kHz mono PCM16.
pub fn parse_ogg_opus(data: &[u8], max_seconds: f64) -> Result<PcmInfo, VoiceAudioError> {
    if !max_seconds.is_finite() || max_seconds <= 0.0 || max_seconds > MAX_OGG_SECONDS {
        return Err(bad("max_seconds must be between 0 and 900"));
    }
    if !data.starts_with(b"OggS") {
        return Err(bad("not an Ogg stream"));
    }
    let max_frames = (max_seconds * SAMPLE_RATE as f64) as u64;
    let mut reader = PacketReader::new(Cursor::new(data));
    let head = match reader.read_packet() {
        Ok(Some(packet)) => packet,
        Ok(None) | Err(_) => return Err(bad("invalid Ogg Opus stream")),
    };
    if !head.data.starts_with(b"OpusHead") || head.data.len() < 19 {
        return Err(bad("Ogg stream is not Opus"));
    }
    let serial = head.stream_serial();
    if head.data[8] != 1 {
        return Err(bad("unsupported Opus version"));
    }
    let channels = match head.data[9] {
        1 => Channels::Mono,
        2 => Channels::Stereo,
        _ => return Err(bad("Ogg Opus must be mono or stereo")),
    };
    if head.data[18] != 0 {
        return Err(bad("unsupported Opus channel mapping"));
    }
    let pre_skip = u64::from(u16::from_le_bytes([head.data[10], head.data[11]]));
    let gain_raw = i16::from_le_bytes([head.data[16], head.data[17]]);
    let skip = pre_skip * u64::from(SAMPLE_RATE) / 48_000;

    let tags = match reader.read_packet() {
        Ok(Some(packet)) => packet,
        Ok(None) | Err(_) => return Err(bad("truncated Ogg Opus stream")),
    };
    if tags.stream_serial() != serial || !tags.data.starts_with(b"OpusTags") {
        return Err(bad("invalid Ogg Opus comments"));
    }

    let mut decoder = Decoder::new(SampleRate::Hz16000, channels).map_err(|_| bad("cannot decode Opus audio"))?;
    let channel_count = match channels {
        Channels::Mono => 1usize,
        Channels::Stereo => 2usize,
        Channels::Auto => return Err(bad("Ogg Opus must be mono or stereo")),
    };
    let gain = if gain_raw == 0 { 1.0 } else { 10f64.powf((f64::from(gain_raw) / 256.0) / 20.0) };

    let mut samples: Vec<i16> = Vec::new();
    let mut raw_frames: u64 = 0;
    let mut last_granule: Option<u64> = None;
    let mut saw_eos = false;
    let mut buffer = vec![0i16; MAX_OPUS_FRAME_SAMPLES_16K * channel_count];
    loop {
        let packet = match reader.read_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(_) => return Err(bad("truncated or corrupt Ogg stream")),
        };
        if packet.stream_serial() != serial {
            return Err(bad("multiple Ogg Opus streams are not supported"));
        }
        if packet.data.is_empty() {
            continue;
        }
        let input = Packet::try_from(&packet.data[..]).map_err(|_| bad("invalid Opus packet"))?;
        let signals = MutSignals::try_from(&mut buffer[..]).map_err(|_| bad("invalid Opus decode buffer"))?;
        let decoded = decoder.decode(Some(input), signals, false).map_err(|_| bad("invalid Opus packet"))?;
        let frames = decoded as u64;
        let before = raw_frames;
        raw_frames = raw_frames.checked_add(frames).ok_or_else(too_long)?;
        let skip_here = skip.saturating_sub(before).min(frames) as usize;
        let keep = decoded.saturating_sub(skip_here);
        if samples.len() as u64 + keep as u64 > max_frames {
            return Err(too_long());
        }
        match channels {
            Channels::Mono => {
                if gain_raw == 0 {
                    samples.extend_from_slice(&buffer[skip_here..decoded]);
                } else {
                    for &sample in &buffer[skip_here..decoded] {
                        samples.push(scaled(sample, gain));
                    }
                }
            }
            Channels::Stereo => {
                for frame in skip_here..decoded {
                    let left = i32::from(buffer[frame * 2]);
                    let right = i32::from(buffer[frame * 2 + 1]);
                    let mixed = ((left + right) / 2) as i16;
                    samples.push(if gain_raw == 0 { mixed } else { scaled(mixed, gain) });
                }
            }
            Channels::Auto => return Err(bad("Ogg Opus must be mono or stereo")),
        }
        last_granule = Some(packet.absgp_page());
        if packet.last_in_stream() {
            saw_eos = true;
        }
    }
    if samples.is_empty() {
        return Err(bad("Ogg Opus file has no audio"));
    }
    // Phones often write no end-of-stream flag or an inexact final granule position. The packets are the
    // audio; the granule only trims the encoder's padding, so any other value is ignored.
    if let Some(granule) = last_granule.filter(|_| saw_eos) {
        let end_48k = granule.saturating_sub(pre_skip);
        let target = u128::from(end_48k) * u128::from(SAMPLE_RATE) / 48_000;
        let len = samples.len() as u128;
        if target < len && len - target <= MAX_END_TRIM_16K {
            samples.truncate(target as usize);
        }
    }
    let duration_s = samples.len() as f64 / f64::from(SAMPLE_RATE);
    if duration_s < MIN_DURATION_S {
        return Err(bad("audio is shorter than 0.2 seconds"));
    }
    let pcm: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    Ok(PcmInfo {
        sample_rate: SAMPLE_RATE,
        channels: CHANNELS,
        bits_per_sample: BITS_PER_SAMPLE,
        frames: samples.len(),
        duration_s,
        pcm,
    })
}

fn scaled(sample: i16, gain: f64) -> i16 {
    (f64::from(sample) * gain).round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// Transcribe decoded PCM in bounded WAV pieces, joining non-empty texts in order.
pub async fn transcribe_pieces<F, Fut>(pcm: &[u8], mut transcribe: F) -> Result<String, VoiceError>
where
    F: FnMut(Vec<u8>) -> Fut,
    Fut: std::future::Future<Output = Result<crate::model::TranscribeResult, VoiceError>>,
{
    let pieces = audio::split_transcription(pcm).map_err(|message| VoiceError::new("voice_bad_audio", message))?;
    let mut texts = Vec::new();
    for piece in pieces {
        let wav = audio::pcm_wav(&piece).map_err(|message| VoiceError::new("voice_bad_audio", message))?;
        let result = transcribe(wav).await?;
        let text = result.text.trim();
        if !text.is_empty() {
            texts.push(text.to_owned());
        }
    }
    Ok(texts.join(" "))
}

/// Transcribe a decoded Ogg voice note through the existing manager, one WAV piece at a time.
pub async fn transcribe_voice_note(voice: &VoiceManager, info: &PcmInfo) -> Result<String, VoiceError> {
    transcribe_pieces(&info.pcm, |wav| async move { voice.transcribe(wav, false).await }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::DEFAULT_MAX_SECONDS;
    use audiopus::{Application, coder::Encoder};
    use ogg::{PacketWriteEndInfo, PacketWriter};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Clone, Debug)]
    struct Fixture {
        bytes: Vec<u8>,
        packets: usize,
        raw_frames_16k: u64,
    }

    fn opus_head(channels: u8, pre_skip: u16, gain: i16, mapping: u8) -> Vec<u8> {
        let mut head = b"OpusHead".to_vec();
        head.push(1);
        head.push(channels);
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&gain.to_le_bytes());
        head.push(mapping);
        head
    }

    fn opus_tags() -> Vec<u8> {
        let mut tags = b"OpusTags".to_vec();
        let vendor = b"nexus-test";
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes());
        tags
    }

    fn sine(channels: usize, frames: usize, start_frame: u64) -> Vec<i16> {
        (0..frames)
            .flat_map(|frame| {
                let n = start_frame + frame as u64;
                let mono = ((n as f64 * 2.0 * std::f64::consts::PI * 440.0 / 16_000.0).sin() * 6000.0) as i16;
                if channels == 1 {
                    vec![mono]
                } else {
                    let right = ((n as f64 * 2.0 * std::f64::consts::PI * 660.0 / 16_000.0).sin() * 6000.0) as i16;
                    vec![mono, right]
                }
            })
            .collect()
    }

    fn encode_packets(channels: usize, frame_samples: usize, packet_count: usize) -> Vec<Vec<u8>> {
        let channel_kind = if channels == 1 { Channels::Mono } else { Channels::Stereo };
        let encoder = Encoder::new(SampleRate::Hz16000, channel_kind, Application::Voip).expect("encoder");
        let mut packets = Vec::new();
        let mut start = 0u64;
        for _ in 0..packet_count {
            let input = sine(channels, frame_samples, start);
            start += frame_samples as u64;
            let mut output = vec![0u8; 4000];
            let written = encoder.encode(&input, &mut output).expect("encode");
            output.truncate(written);
            packets.push(output);
        }
        packets
    }

    fn write_ogg(packets: &[Vec<u8>], channels: u8, pre_skip: u16, granule: u64, mapping: u8) -> Vec<u8> {
        let serial = 0x1234_5678;
        let mut writer = PacketWriter::new(Cursor::new(Vec::new()));
        writer
            .write_packet(opus_head(channels, pre_skip, 0, mapping), serial, PacketWriteEndInfo::EndPage, 0)
            .expect("head");
        writer.write_packet(opus_tags(), serial, PacketWriteEndInfo::EndPage, 0).expect("tags");
        let per_packet_granule = if packets.is_empty() { 0 } else { granule / packets.len() as u64 };
        for (index, packet) in packets.iter().enumerate() {
            let last = index + 1 == packets.len();
            let info = if last { PacketWriteEndInfo::EndStream } else { PacketWriteEndInfo::NormalPacket };
            let absgp = if last { granule } else { per_packet_granule * (index as u64 + 1) };
            writer.write_packet(packet.clone(), serial, info, absgp).expect("audio packet");
        }
        writer.into_inner().into_inner()
    }

    fn fixture(channels: usize, play_frames_16k: u64, pre_skip: u16) -> Fixture {
        let skip_frames = u64::from(pre_skip) / 3;
        let packets = ((play_frames_16k + skip_frames) / 320 + 2) as usize;
        let encoded = encode_packets(channels, 320, packets);
        let granule = u64::from(pre_skip) + play_frames_16k * 3;
        let bytes = write_ogg(&encoded, channels as u8, pre_skip, granule, 0);
        Fixture { bytes, packets, raw_frames_16k: packets as u64 * 320 }
    }

    #[test]
    fn decodes_expected_duration_and_tone() {
        let fixture = fixture(1, 8_000, 312);
        let info = parse_ogg_opus(&fixture.bytes, MAX_OGG_SECONDS).expect("valid Ogg Opus");
        assert_eq!(info.sample_rate, 16_000);
        assert_eq!(info.channels, 1);
        assert_eq!(info.bits_per_sample, 16);
        assert_eq!(info.frames, 8_000);
        assert_eq!(info.duration_s, 0.5);
        assert_eq!(info.pcm.len(), 16_000);
        let samples: Vec<i16> = info.pcm.as_chunks::<2>().0.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
        let middle = &samples[800..7200];
        let crossings = middle.windows(2).filter(|pair| (pair[0] < 0) != (pair[1] < 0)).count();
        let frequency = crossings as f64 / 2.0 / (middle.len() as f64 / 16_000.0);
        assert!((frequency - 440.0).abs() < 25.0, "decoded tone frequency {frequency}");
        assert!(samples.iter().any(|sample| sample.unsigned_abs() > 1000));
    }

    #[test]
    fn honours_pre_skip_and_final_granule() {
        let packets = encode_packets(1, 320, 40);
        let granule = 40 * 960;
        let no_skip = write_ogg(&packets, 1, 0, granule, 0);
        let skipped = write_ogg(&packets, 1, 4_800, granule, 0);
        let full = parse_ogg_opus(&no_skip, MAX_OGG_SECONDS).expect("no pre-skip");
        let trimmed = parse_ogg_opus(&skipped, MAX_OGG_SECONDS).expect("pre-skip");
        assert_eq!(full.frames, 40 * 320);
        assert_eq!(trimmed.frames, (40 * 960 - 4_800) / 3);
        assert_eq!(trimmed.duration_s, trimmed.frames as f64 / 16_000.0);
        let offset = 4_800 / 3 * 2;
        assert_eq!(trimmed.pcm, full.pcm[offset..offset + trimmed.pcm.len()]);
    }

    #[test]
    fn decodes_stereo_to_mono_and_rejects_other_mappings() {
        let fixture = fixture(2, 8_000, 312);
        let info = parse_ogg_opus(&fixture.bytes, MAX_OGG_SECONDS).expect("stereo");
        assert_eq!(info.frames, 8_000);
        assert_eq!(info.channels, 1);
        let samples: Vec<i16> = info.pcm.as_chunks::<2>().0.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
        assert!(samples.iter().any(|sample| sample.unsigned_abs() > 500));
        let packets = encode_packets(2, 320, 10);
        let bad_channels = write_ogg(&packets, 3, 312, 10 * 3 * 320 + 312, 0);
        assert_eq!(parse_ogg_opus(&bad_channels, MAX_OGG_SECONDS).err().map(|e| e.code), Some("voice_bad_audio"));
        let bad_mapping = write_ogg(&packets, 2, 312, 10 * 3 * 320 + 312, 1);
        assert_eq!(parse_ogg_opus(&bad_mapping, MAX_OGG_SECONDS).err().map(|e| e.code), Some("voice_bad_audio"));
    }

    #[test]
    fn rejects_truncated_garbage_and_empty_streams() {
        let valid = fixture(1, 8_000, 312);
        let mut truncated = valid.bytes.clone();
        truncated.truncate(truncated.len() - 9);
        assert_eq!(parse_ogg_opus(&truncated, MAX_OGG_SECONDS).err().map(|e| e.code), Some("voice_bad_audio"));
        assert_eq!(parse_ogg_opus(b"OggS garbage", MAX_OGG_SECONDS).err().map(|e| e.code), Some("voice_bad_audio"));
        assert_eq!(parse_ogg_opus(b"not ogg", MAX_OGG_SECONDS).err().map(|e| e.code), Some("voice_bad_audio"));
        let empty = write_ogg(&[], 1, 312, 0, 0);
        assert_eq!(parse_ogg_opus(&empty, MAX_OGG_SECONDS).err().map(|e| e.code), Some("voice_bad_audio"));
    }

    #[test]
    fn accepts_phone_recordings_without_end_flag_or_with_a_wrong_length() {
        let packets = encode_packets(1, 320, 100);
        let played = 100 * 320 - 312 / 3;
        for granule in [0, 312, 100 * 320, 100 * 960 * 2, u64::MAX] {
            let info = parse_ogg_opus(&write_ogg(&packets, 1, 312, granule, 0), MAX_OGG_SECONDS).expect("wrong length");
            assert_eq!(info.frames, played, "granule {granule}");
        }

        let serial = 7;
        let mut writer = PacketWriter::new(Cursor::new(Vec::new()));
        writer.write_packet(opus_head(1, 312, 0, 0), serial, PacketWriteEndInfo::EndPage, 0).expect("head");
        writer.write_packet(opus_tags(), serial, PacketWriteEndInfo::EndPage, 0).expect("tags");
        for (index, packet) in packets.iter().enumerate() {
            let info = if index % 10 == 9 { PacketWriteEndInfo::EndPage } else { PacketWriteEndInfo::NormalPacket };
            writer.write_packet(packet.clone(), serial, info, (index as u64 + 1) * 960).expect("packet");
        }
        writer.write_packet(Vec::new(), serial, PacketWriteEndInfo::EndPage, 96_000).expect("empty packet");
        let no_end_flag = writer.into_inner().into_inner();
        assert_eq!(parse_ogg_opus(&no_end_flag, MAX_OGG_SECONDS).expect("no end flag").frames, played);
    }

    #[test]
    fn refuses_over_fifteen_minutes_early() {
        let encoder = Encoder::new(SampleRate::Hz16000, Channels::Mono, Application::Voip).expect("encoder");
        let silence = vec![0i16; 1920];
        let mut one = vec![0u8; 4000];
        let written = encoder.encode(&silence, &mut one).expect("encode silence");
        one.truncate(written);
        let serial = 0x1234_5678;
        let mut writer = PacketWriter::new(Cursor::new(Vec::new()));
        writer.write_packet(opus_head(1, 0, 0, 0), serial, PacketWriteEndInfo::EndPage, 0).expect("head");
        writer.write_packet(opus_tags(), serial, PacketWriteEndInfo::EndPage, 0).expect("tags");
        let count = 900 * 25 / 3 + 2;
        for index in 0..count {
            let last = index + 1 == count;
            let info = if last { PacketWriteEndInfo::EndStream } else { PacketWriteEndInfo::NormalPacket };
            writer.write_packet(one.clone(), serial, info, (index as u64 + 1) * 5_760).expect("packet");
        }
        let bytes = writer.into_inner().into_inner();
        assert!(bytes.len() < 512 * 1024, "hostile stream should stay small: {}", bytes.len());
        let error = parse_ogg_opus(&bytes, MAX_OGG_SECONDS).expect_err("too long");
        assert_eq!(error.code, "voice_too_long");
        assert!(error.message.contains("15 minute"), "{}", error.message);
    }

    struct FakeEngine {
        calls: AtomicUsize,
        fail_on_negative: bool,
        seen: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl crate::manager::Engine for FakeEngine {
        async fn load(&self) -> Result<(), VoiceError> {
            Ok(())
        }
        async fn transcribe(&self, wav: &[u8]) -> Result<String, VoiceError> {
            let info = audio::parse_wav(wav, DEFAULT_MAX_SECONDS)
                .map_err(|error| VoiceError::new(error.code, error.message))?;
            let first = i16::from_le_bytes([info.pcm[0], info.pcm[1]]);
            if self.fail_on_negative && first < 0 {
                return Err(VoiceError::new("voice_worker_failed", "second piece failed"));
            }
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let text = format!("p{call}");
            self.seen.lock().expect("lock").push(text.clone());
            Ok(text)
        }
        async fn close(&self) {}
    }

    fn noise(frames: usize) -> Vec<u8> {
        let mut x: u32 = 0x1234_5678;
        let mut out = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let sample = ((x >> 16) as i16) / 3;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    async fn fake_manager(engine: Arc<FakeEngine>) -> VoiceManager {
        crate::manager::test_manager_with_engine(engine).await
    }

    #[tokio::test]
    async fn joins_five_minutes_in_order_without_partial_text() {
        let pcm = noise(300 * 16_000);
        let info = PcmInfo {
            sample_rate: 16_000,
            channels: 1,
            bits_per_sample: 16,
            frames: 300 * 16_000,
            duration_s: 300.0,
            pcm,
        };
        let engine = Arc::new(FakeEngine {
            calls: AtomicUsize::new(0),
            fail_on_negative: false,
            seen: Arc::new(Mutex::new(Vec::new())),
        });
        let manager = fake_manager(Arc::clone(&engine)).await;
        let text = transcribe_voice_note(&manager, &info).await.expect("transcript");
        let seen = engine.seen.lock().expect("lock").clone();
        assert!(seen.len() >= 5, "expected five-minute note split into pieces, got {seen:?}");
        assert_eq!(text, seen.join(" "));
        assert_eq!(seen, (1..=seen.len()).map(|n| format!("p{n}")).collect::<Vec<_>>());
        manager.close().await;
    }

    #[tokio::test]
    async fn failed_second_piece_fails_the_whole_request() {
        let frames = 130 * 16_000;
        let mut pcm = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            let value: i16 = if index < 115 * 16_000 {
                1000 + ((index % 1000) as i16)
            } else if index < 115 * 16_000 + 3200 {
                0
            } else {
                -1000 - ((index % 1000) as i16)
            };
            pcm.extend_from_slice(&value.to_le_bytes());
        }
        let info = PcmInfo { sample_rate: 16_000, channels: 1, bits_per_sample: 16, frames, duration_s: 130.0, pcm };
        let engine = Arc::new(FakeEngine {
            calls: AtomicUsize::new(0),
            fail_on_negative: true,
            seen: Arc::new(Mutex::new(Vec::new())),
        });
        let manager = fake_manager(Arc::clone(&engine)).await;
        let error = transcribe_voice_note(&manager, &info).await.expect_err("second piece must fail");
        assert_eq!(error.code, "voice_failed");
        manager.close().await;
    }
}
