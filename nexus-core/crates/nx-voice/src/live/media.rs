//! Core's GPT-Live WebRTC peer and PCM bridge.
//!
//! ICE is deliberately host-candidate-only: this peer does not configure STUN/TURN,
//! so connectivity through NATs or restrictive firewalls is not guaranteed.

use std::{
    collections::VecDeque,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use tokio::{
    net::UdpSocket,
    sync::{mpsc, oneshot},
    time,
};

pub const RATE: usize = 24_000;
pub const FRAME_SAMPLES: usize = RATE / 50;
pub const FRAME_BYTES: usize = FRAME_SAMPLES * 2;
pub const MAX_QUEUED_FRAMES: usize = 50;
pub const GATHER_TIMEOUT_S: f64 = 4.0;
pub const DATA_CHANNEL: &str = "oai-events";
const RTP_RATE: u32 = 48_000;
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const LOST_MESSAGE: &str = "The audio connection to GPT-Live dropped.";

pub type AudioCallback = Arc<dyn Fn(Vec<u8>) + Send + Sync + 'static>;
pub type StateCallback = Arc<dyn Fn(String) + Send + Sync + 'static>;

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("{0}")]
    WebRtc(String),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("audio codec error: {0}")]
    Codec(String),
    #[error("peer is not running")]
    NotRunning,
    #[error("peer task stopped")]
    TaskStopped,
    #[error("peer close timed out")]
    CloseTimeout,
}

/// The interface consumed by the live voice manager.
pub struct PeerCallbacks {
    pub on_audio: Option<AudioCallback>,
    pub on_lost: Option<StateCallback>,
    pub on_state: Option<StateCallback>,
}

#[async_trait]
pub trait Peer: Send + Sync {
    fn set_callbacks(&self, callbacks: PeerCallbacks);
    async fn offer(&self) -> Result<String, super::protocol::LiveError>;
    async fn accept(&self, answer_sdp: &str) -> Result<(), super::protocol::LiveError>;
    fn push(&self, pcm: &[u8]);
    fn set_muted(&self, muted: bool);
    async fn close(&self) -> Result<(), super::protocol::LiveError>;
}

pub fn silence() -> Vec<u8> {
    vec![0; FRAME_BYTES]
}

type AudioSlot = Arc<Mutex<Option<AudioCallback>>>;
type StateSlot = Arc<Mutex<Option<StateCallback>>>;
type LostSlot = Arc<Mutex<Option<StateCallback>>>;

enum Command {
    Push(Vec<u8>),
    Mute(bool),
    Accept(String, oneshot::Sender<Result<(), MediaError>>),
    Close(oneshot::Sender<()>),
}

/// Sans-I/O str0m driven by one Tokio task and one UDP socket.
pub struct WebrtcPeer {
    pub on_audio: AudioSlot,
    pub on_lost: LostSlot,
    pub on_state: StateSlot,
    tx: Mutex<Option<mpsc::UnboundedSender<Command>>>,
    closed: Mutex<bool>,
}

impl Default for WebrtcPeer {
    fn default() -> Self {
        Self::new()
    }
}

impl WebrtcPeer {
    pub fn new() -> Self {
        Self {
            on_audio: Arc::new(Mutex::new(None)),
            on_lost: Arc::new(Mutex::new(None)),
            on_state: Arc::new(Mutex::new(None)),
            tx: Mutex::new(None),
            closed: Mutex::new(false),
        }
    }
}

fn peer_error(error: MediaError) -> super::protocol::LiveError {
    super::protocol::LiveError::new("live_media", error.to_string())
}

#[async_trait]
impl Peer for WebrtcPeer {
    fn set_callbacks(&self, callbacks: PeerCallbacks) {
        if let Ok(mut slot) = self.on_audio.lock() { *slot = callbacks.on_audio; }
        if let Ok(mut slot) = self.on_lost.lock() { *slot = callbacks.on_lost; }
        if let Ok(mut slot) = self.on_state.lock() { *slot = callbacks.on_state; }
    }
    async fn offer(&self) -> Result<String, super::protocol::LiveError> { self.offer_media().await.map_err(peer_error) }
    async fn accept(&self, answer_sdp: &str) -> Result<(), super::protocol::LiveError> { self.accept_media(answer_sdp).await.map_err(peer_error) }
    fn push(&self, pcm: &[u8]) { self.push_media(pcm); }
    fn set_muted(&self, muted: bool) { self.set_muted_media(muted); }
    async fn close(&self) -> Result<(), super::protocol::LiveError> { self.close_media().await.map_err(peer_error) }
}

impl WebrtcPeer {
    async fn offer_media(&self) -> Result<String, MediaError> {
        if self.tx.lock().map_err(|_| MediaError::TaskStopped)?.is_some() {
            return Err(MediaError::WebRtc("offer already created".into()));
        }

        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
        let local = socket.local_addr()?;
        let mut rtc = str0m::RtcConfig::new().build(Instant::now());
        let candidate = str0m::Candidate::host(local, "udp")
            .map_err(|e| MediaError::WebRtc(e.to_string()))?;
        rtc.add_local_candidate(candidate);
        let mut changes = rtc.sdp_api();
        let mid = changes.add_media(
            str0m::media::MediaKind::Audio,
            str0m::media::Direction::SendRecv,
            None,
            None,
            None,
        );
        changes.add_channel(DATA_CHANNEL.to_owned());
        let (offer, pending) = changes
            .apply()
            .ok_or_else(|| MediaError::WebRtc("no SDP changes".into()))?;
        let offer_sdp = offer.to_sdp_string();

        let (tx, rx) = mpsc::unbounded_channel();
        *self.tx.lock().map_err(|_| MediaError::TaskStopped)? = Some(tx);
        let audio = Arc::clone(&self.on_audio);
        let lost = Arc::clone(&self.on_lost);
        let state = Arc::clone(&self.on_state);
        tokio::spawn(async move {
            run_peer(socket, rtc, pending, mid, rx, audio, lost, state).await;
        });
        Ok(offer_sdp)
    }

    async fn accept_media(&self, answer_sdp: &str) -> Result<(), MediaError> {
        let tx = self
            .tx
            .lock()
            .map_err(|_| MediaError::TaskStopped)?
            .clone()
            .ok_or(MediaError::NotRunning)?;
        let (reply, result) = oneshot::channel();
        tx.send(Command::Accept(answer_sdp.to_owned(), reply))
            .map_err(|_| MediaError::TaskStopped)?;
        result.await.map_err(|_| MediaError::TaskStopped)?
    }

    fn push_media(&self, pcm: &[u8]) {
        if let Ok(tx) = self.tx.lock()
            && let Some(tx) = tx.as_ref() {
                let _ = tx.send(Command::Push(pcm.to_vec()));
            }
    }

    fn set_muted_media(&self, muted: bool) {
        if let Ok(tx) = self.tx.lock()
            && let Some(tx) = tx.as_ref() {
                let _ = tx.send(Command::Mute(muted));
            }
    }

    async fn close_media(&self) -> Result<(), MediaError> {
        {
            let mut closed = self.closed.lock().map_err(|_| MediaError::TaskStopped)?;
            if *closed {
                return Ok(());
            }
            *closed = true;
        }
        let tx = self
            .tx
            .lock()
            .map_err(|_| MediaError::TaskStopped)?
            .take();
        let Some(tx) = tx else { return Ok(()) };
        let (reply, result) = oneshot::channel();
        tx.send(Command::Close(reply)).map_err(|_| MediaError::TaskStopped)?;
        time::timeout(CLOSE_TIMEOUT, result)
            .await
            .map_err(|_| MediaError::CloseTimeout)?
            .map_err(|_| MediaError::TaskStopped)?;
        Ok(())
    }
}

fn append_bounded(buffer: &mut VecDeque<u8>, bytes: &[u8]) {
    buffer.extend(bytes.iter().copied());
    let limit = MAX_QUEUED_FRAMES * FRAME_BYTES;
    while buffer.len() > limit {
        buffer.pop_front();
    }
}

fn resample_24_to_48(input: &[i16]) -> Vec<i16> {
    input.iter().flat_map(|sample| [*sample, *sample]).collect()
}

fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

fn callback<T: Clone>(slot: &Arc<Mutex<Option<Arc<dyn Fn(T) + Send + Sync>>>>) -> Option<Arc<dyn Fn(T) + Send + Sync>> {
    slot.lock().ok().and_then(|guard| guard.clone())
}

async fn run_peer(
    socket: UdpSocket,
    mut rtc: str0m::Rtc,
    pending: str0m::change::SdpPendingOffer,
    send_mid: str0m::media::Mid,
    mut commands: mpsc::UnboundedReceiver<Command>,
    on_audio: AudioSlot,
    on_lost: LostSlot,
    on_state: StateSlot,
) {
    use str0m::{net::{Protocol, Receive}, Input};

    let mut pending = Some(pending);
    let mut opened = false;
    let mut muted = false;
    let mut queue = VecDeque::new();
    let encoder = match audiopus::coder::Encoder::new(audiopus::SampleRate::Hz48000, audiopus::Channels::Mono, audiopus::Application::Voip) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!("cannot create Opus encoder: {error}");
            return;
        }
    };
    let mut decoder = match audiopus::coder::Decoder::new(audiopus::SampleRate::Hz48000, audiopus::Channels::Mono) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!("cannot create Opus decoder: {error}");
            return;
        }
    };
    let mut recv_buf = vec![0u8; 65_536];
    let mut tick = time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut pts: u64 = 0;
    let mut media_mid = None;

    loop {
        tokio::select! {
            biased;
            command = commands.recv() => {
                match command {
                    Some(Command::Push(bytes)) => append_bounded(&mut queue, &bytes),
                    Some(Command::Mute(value)) => muted = value,
                    Some(Command::Accept(sdp, reply)) => {
                        let result = str0m::change::SdpAnswer::from_sdp_string(&sdp)
                            .map_err(|e| MediaError::WebRtc(e.to_string()))
                            .and_then(|answer| {
                                let Some(pending_offer) = pending.take() else {
                                    return Err(MediaError::WebRtc("answer already accepted".into()));
                                };
                                rtc.sdp_api().accept_answer(pending_offer, answer)
                                    .map_err(|e| MediaError::WebRtc(e.to_string()))
                            });
                        if result.is_ok() { opened = true; }
                        let _ = reply.send(result);
                        if drain(&mut rtc, &socket, &on_audio, &on_state, &on_lost, &mut decoder, &mut media_mid, &mut opened).await.is_err() { break; }
                    }
                    Some(Command::Close(reply)) => {
                        rtc.disconnect();
                        let _ = drain(&mut rtc, &socket, &on_audio, &on_state, &on_lost, &mut decoder, &mut media_mid, &mut opened).await;
                        let _ = reply.send(());
                        break;
                    }
                    None => break,
                }
            }
            received = socket.recv_from(&mut recv_buf) => {
                match received {
                    Ok((length, source)) => {
                        let input = Input::Receive(Instant::now(), Receive {
                            proto: Protocol::Udp,
                            source,
                            destination: match socket.local_addr() { Ok(addr) => addr, Err(_) => break },
                            contents: match recv_buf[..length].try_into() { Ok(bytes) => bytes, Err(_) => continue },
                        });
                        if rtc.accepts(&input) {
                            if rtc.handle_input(input).is_err() { break; }
                            if drain(&mut rtc, &socket, &on_audio, &on_state, &on_lost, &mut decoder, &mut media_mid, &mut opened).await.is_err() { break; }
                        }
                    }
                    Err(error) => { tracing::debug!("WebRTC UDP receive ended: {error}"); break; }
                }
            }
            _ = tick.tick() => {
                if rtc.handle_input(Input::Timeout(Instant::now())).is_err() { break; }
                if opened {
                    let mut frame = vec![0i16; FRAME_SAMPLES];
                    if !muted {
                        let mut raw = vec![0u8; FRAME_BYTES];
                        for byte in &mut raw {
                            if let Some(value) = queue.pop_front() { *byte = value; }
                        }
                        for (index, pair) in raw.as_chunks::<2>().0.iter().enumerate() {
                            frame[index] = i16::from_le_bytes([pair[0], pair[1]]);
                        }
                    }
                    let upsampled = resample_24_to_48(&frame);
                    let mut encoded = vec![0u8; 4_000];
                    match encoder.encode(&upsampled, &mut encoded) {
                        Ok(length) => {
                            encoded.truncate(length);
                            let mid = media_mid.unwrap_or(send_mid);
                            if let Some(writer) = rtc.writer(mid) {
                                let target = writer.payload_params().find(|p| p.spec().clock_rate == str0m::media::Frequency::new(RTP_RATE).unwrap_or(str0m::media::Frequency::FORTY_EIGHT_KHZ)).map(|p| (p.pt(), p.spec().clock_rate));
                                if let Some((pt, frequency)) = target {
                                    let _ = writer.write(pt, Instant::now(), str0m::media::MediaTime::new(pts, frequency), encoded.clone());
                                }
                            }
                        }
                        Err(error) => tracing::debug!("Opus encode failed: {error}"),
                    }
                    pts = pts.saturating_add(FRAME_SAMPLES as u64 * 2);
                }
                if drain(&mut rtc, &socket, &on_audio, &on_state, &on_lost, &mut decoder, &mut media_mid, &mut opened).await.is_err() { break; }
            }
        }
    }
}

async fn drain(
    rtc: &mut str0m::Rtc,
    socket: &UdpSocket,
    on_audio: &AudioSlot,
    on_state: &StateSlot,
    on_lost: &LostSlot,
    decoder: &mut audiopus::coder::Decoder,
    media_mid: &mut Option<str0m::media::Mid>,
    opened: &mut bool,
) -> Result<(), MediaError> {
    use str0m::{Event, IceConnectionState, Output};
    loop {
        match rtc.poll_output().map_err(|e| MediaError::WebRtc(e.to_string()))? {
            Output::Timeout(_) => return Ok(()),
            Output::Transmit(packet) => {
                socket.send_to(&packet.contents, packet.destination).await?;
            }
            Output::Event(event) => match event {
                Event::Connected => {
                    *opened = true;
                    if let Some(cb) = callback(on_state) { cb("connected".into()); }
                }
                Event::IceConnectionStateChange(state) => {
                    let text = format!("{state:?}").to_lowercase();
                    if let Some(cb) = callback(on_state) { cb(text); }
                    if matches!(state, IceConnectionState::Disconnected) && *opened
                        && let Some(cb) = callback(on_lost) { cb(LOST_MESSAGE.into()); }
                }
                Event::MediaAdded(added) => *media_mid = Some(added.mid),
                Event::MediaData(data) => {
                    let mut pcm48 = vec![0i16; 5_760];
                    match decoder.decode(audiopus::packet::Packet::try_from(&data.data[..]).ok(), audiopus::MutSignals::try_from(&mut pcm48[..]).map_err(|e| MediaError::Codec(format!("{e:?}")))?, false) {
                        Ok(count) => {
                            let pcm24 = pcm_bytes(&pcm48[..count].iter().step_by(2).copied().collect::<Vec<_>>());
                            if !pcm24.is_empty()
                                && let Some(cb) = callback(on_audio) { cb(pcm24); }
                        }
                        Err(error) => tracing::debug!("Opus decode failed: {error}"),
                    }
                }
                _ => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_queue_is_bounded_and_resampling_is_two_to_one() {
        let mut queue = VecDeque::new();
        append_bounded(&mut queue, &vec![1; (MAX_QUEUED_FRAMES + 1) * FRAME_BYTES]);
        assert_eq!(queue.len(), MAX_QUEUED_FRAMES * FRAME_BYTES);
        assert_eq!(queue.front(), Some(&1));
        assert_eq!(resample_24_to_48(&[7, -3]), vec![7, 7, -3, -3]);
        assert_eq!(silence().len(), FRAME_BYTES);
        assert!(silence().iter().all(|sample| *sample == 0));
    }
}
