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
    task::JoinHandle,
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
const DISCONNECT_GRACE: Duration = Duration::from_secs(5);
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
    disconnect_grace: Duration,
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
            disconnect_grace: DISCONNECT_GRACE,
        }
    }

    pub fn with_disconnect_grace(mut self, grace: Duration) -> Self {
        self.disconnect_grace = grace;
        self
    }
}

fn host_ipv4_addresses() -> Vec<Ipv4Addr> {
    let mut addresses = Vec::new();
    if let Ok(probe) = std::net::UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
        && probe.connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 80)).is_ok()
        && let Ok(SocketAddr::V4(local)) = probe.local_addr()
    {
        let address = *local.ip();
        if !address.is_unspecified() && !address.is_loopback() && !address.is_link_local() && !address.is_multicast() {
            addresses.push(address);
        }
    }
    if !addresses.contains(&Ipv4Addr::LOCALHOST) {
        addresses.push(Ipv4Addr::LOCALHOST);
    }
    addresses
}

fn peer_error(error: MediaError) -> super::protocol::LiveError {
    super::protocol::LiveError::new("live_media", error.to_string())
}

#[async_trait]
impl Peer for WebrtcPeer {
    fn set_callbacks(&self, callbacks: PeerCallbacks) {
        if let Ok(mut slot) = self.on_audio.lock() {
            *slot = callbacks.on_audio;
        }
        if let Ok(mut slot) = self.on_lost.lock() {
            *slot = callbacks.on_lost;
        }
        if let Ok(mut slot) = self.on_state.lock() {
            *slot = callbacks.on_state;
        }
    }
    async fn offer(&self) -> Result<String, super::protocol::LiveError> {
        self.offer_media().await.map_err(peer_error)
    }
    async fn accept(&self, answer_sdp: &str) -> Result<(), super::protocol::LiveError> {
        self.accept_media(answer_sdp).await.map_err(peer_error)
    }
    fn push(&self, pcm: &[u8]) {
        self.push_media(pcm);
    }
    fn set_muted(&self, muted: bool) {
        self.set_muted_media(muted);
    }
    async fn close(&self) -> Result<(), super::protocol::LiveError> {
        self.close_media().await.map_err(peer_error)
    }
}

impl WebrtcPeer {
    async fn offer_media(&self) -> Result<String, MediaError> {
        if self.tx.lock().map_err(|_| MediaError::TaskStopped)?.is_some() {
            return Err(MediaError::WebRtc("offer already created".into()));
        }

        let sockets = bind_host_sockets().await?;
        let mut rtc = str0m::RtcConfig::new().build(Instant::now());
        for (_, address) in &sockets {
            let candidate = str0m::Candidate::host(*address, "udp").map_err(|e| MediaError::WebRtc(e.to_string()))?;
            rtc.add_local_candidate(candidate);
        }
        let mut changes = rtc.sdp_api();
        let mid =
            changes.add_media(str0m::media::MediaKind::Audio, str0m::media::Direction::SendRecv, None, None, None);
        changes.add_channel(DATA_CHANNEL.to_owned());
        let (offer, pending) = changes.apply().ok_or_else(|| MediaError::WebRtc("no SDP changes".into()))?;
        let offer_sdp = offer.to_sdp_string();

        let (tx, rx) = mpsc::unbounded_channel();
        *self.tx.lock().map_err(|_| MediaError::TaskStopped)? = Some(tx);
        let audio = Arc::clone(&self.on_audio);
        let lost = Arc::clone(&self.on_lost);
        let state = Arc::clone(&self.on_state);
        let grace = self.disconnect_grace;
        tokio::spawn(async move {
            run_peer(sockets, rtc, Some(pending), Some(mid), false, grace, rx, audio, lost, state).await;
        });
        Ok(offer_sdp)
    }

    async fn answer_media(&self, offer_sdp: &str) -> Result<String, MediaError> {
        if self.tx.lock().map_err(|_| MediaError::TaskStopped)?.is_some() {
            return Err(MediaError::WebRtc("offer already created".into()));
        }
        let offer =
            str0m::change::SdpOffer::from_sdp_string(offer_sdp).map_err(|e| MediaError::WebRtc(e.to_string()))?;
        let sockets = bind_host_sockets().await?;
        let mut rtc = str0m::RtcConfig::new().build(Instant::now());
        for (_, address) in &sockets {
            let candidate = str0m::Candidate::host(*address, "udp").map_err(|e| MediaError::WebRtc(e.to_string()))?;
            rtc.add_local_candidate(candidate);
        }
        let answer = rtc.sdp_api().accept_offer(offer).map_err(|e| MediaError::WebRtc(e.to_string()))?;
        let answer_sdp = answer.to_sdp_string();
        let (tx, rx) = mpsc::unbounded_channel();
        *self.tx.lock().map_err(|_| MediaError::TaskStopped)? = Some(tx);
        let audio = Arc::clone(&self.on_audio);
        let lost = Arc::clone(&self.on_lost);
        let state = Arc::clone(&self.on_state);
        let grace = self.disconnect_grace;
        tokio::spawn(async move {
            run_peer(sockets, rtc, None, None, false, grace, rx, audio, lost, state).await;
        });
        Ok(answer_sdp)
    }

    /// Answer an offer as the remote test peer; Core itself always creates the offer in production.
    pub async fn answer(&self, offer_sdp: &str) -> Result<String, super::protocol::LiveError> {
        self.answer_media(offer_sdp).await.map_err(peer_error)
    }

    async fn accept_media(&self, answer_sdp: &str) -> Result<(), MediaError> {
        let tx = self.tx.lock().map_err(|_| MediaError::TaskStopped)?.clone().ok_or(MediaError::NotRunning)?;
        let (reply, result) = oneshot::channel();
        tx.send(Command::Accept(answer_sdp.to_owned(), reply)).map_err(|_| MediaError::TaskStopped)?;
        result.await.map_err(|_| MediaError::TaskStopped)?
    }

    fn push_media(&self, pcm: &[u8]) {
        if let Ok(tx) = self.tx.lock()
            && let Some(tx) = tx.as_ref()
        {
            let _ = tx.send(Command::Push(pcm.to_vec()));
        }
    }

    fn set_muted_media(&self, muted: bool) {
        if let Ok(tx) = self.tx.lock()
            && let Some(tx) = tx.as_ref()
        {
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
        let tx = self.tx.lock().map_err(|_| MediaError::TaskStopped)?.take();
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

type BoundSocket = (Arc<UdpSocket>, SocketAddr);

async fn bind_host_sockets() -> Result<Vec<BoundSocket>, MediaError> {
    let mut bound = Vec::new();
    for address in host_ipv4_addresses() {
        if let Ok(socket) = UdpSocket::bind(SocketAddr::new(IpAddr::V4(address), 0)).await {
            let local = socket.local_addr()?;
            bound.push((Arc::new(socket), local));
        }
    }
    if bound.is_empty() {
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
        let local = socket.local_addr()?;
        bound.push((Arc::new(socket), local));
    }
    Ok(bound)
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

struct IncomingPacket {
    data: Vec<u8>,
    source: SocketAddr,
    destination: SocketAddr,
}

async fn run_peer(
    sockets: Vec<BoundSocket>,
    mut rtc: str0m::Rtc,
    pending: Option<str0m::change::SdpPendingOffer>,
    send_mid: Option<str0m::media::Mid>,
    initial_opened: bool,
    disconnect_grace: Duration,
    mut commands: mpsc::UnboundedReceiver<Command>,
    on_audio: AudioSlot,
    on_lost: LostSlot,
    on_state: StateSlot,
) {
    use str0m::{
        Input,
        net::{Protocol, Receive},
    };

    let (incoming_tx, mut incoming_rx) = mpsc::unbounded_channel::<IncomingPacket>();
    let mut readers: Vec<JoinHandle<()>> = Vec::new();
    for (socket, destination) in &sockets {
        let socket = Arc::clone(socket);
        let destination = *destination;
        let tx = incoming_tx.clone();
        readers.push(tokio::spawn(async move {
            let mut buffer = vec![0u8; 65_536];
            while let Ok((length, source)) = socket.recv_from(&mut buffer).await {
                let packet = IncomingPacket { data: buffer[..length].to_vec(), source, destination };
                if tx.send(packet).is_err() {
                    break;
                }
            }
        }));
    }
    drop(incoming_tx);

    let mut pending = pending;
    let mut opened = initial_opened;
    let mut muted = false;
    let mut queue = VecDeque::new();
    let mut disconnect = DisconnectWatch::default();
    let encoder = match audiopus::coder::Encoder::new(
        audiopus::SampleRate::Hz48000,
        audiopus::Channels::Mono,
        audiopus::Application::Voip,
    ) {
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
                        if drain(&mut rtc, &sockets, &on_audio, &on_state, &mut decoder, &mut media_mid, &mut opened, &mut disconnect).await.is_err() { break; }
                    }
                    Some(Command::Close(reply)) => {
                        rtc.disconnect();
                        let _ = drain(&mut rtc, &sockets, &on_audio, &on_state, &mut decoder, &mut media_mid, &mut opened, &mut disconnect).await;
                        let _ = reply.send(());
                        break;
                    }
                    None => break,
                }
            }
            packet = incoming_rx.recv() => {
                let Some(packet) = packet else { break; };
                let input = Input::Receive(Instant::now(), Receive {
                    proto: Protocol::Udp,
                    source: packet.source,
                    destination: packet.destination,
                    contents: match packet.data[..].try_into() { Ok(bytes) => bytes, Err(_) => continue },
                });
                if rtc.accepts(&input) {
                    if rtc.handle_input(input).is_err() { break; }
                    if drain(&mut rtc, &sockets, &on_audio, &on_state, &mut decoder, &mut media_mid, &mut opened, &mut disconnect).await.is_err() { break; }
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
                            let mid = media_mid.as_ref().copied().or(send_mid);
                            if let Some(mid) = mid && let Some(writer) = rtc.writer(mid) {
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
                if drain(&mut rtc, &sockets, &on_audio, &on_state, &mut decoder, &mut media_mid, &mut opened, &mut disconnect).await.is_err() { break; }
                if opened && disconnect.lapsed(Instant::now(), disconnect_grace)
                    && let Some(cb) = callback(&on_lost) { cb(LOST_MESSAGE.into()); }
            }
        }
    }
    for reader in readers {
        reader.abort();
    }
}

#[derive(Default)]
struct DisconnectWatch {
    since: Option<Instant>,
    lost: bool,
}
impl DisconnectWatch {
    fn on_state(&mut self, state: str0m::IceConnectionState, opened: bool, now: Instant) {
        use str0m::IceConnectionState;
        match state {
            IceConnectionState::Connected | IceConnectionState::Completed => self.since = None,
            IceConnectionState::Disconnected if opened && self.since.is_none() => self.since = Some(now),
            _ => {}
        }
    }
    fn lapsed(&mut self, now: Instant, grace: Duration) -> bool {
        if self.lost {
            return false;
        }
        if self.since.is_some_and(|since| now.saturating_duration_since(since) >= grace) {
            self.lost = true;
            return true;
        }
        false
    }
}

async fn drain(
    rtc: &mut str0m::Rtc,
    sockets: &[BoundSocket],
    on_audio: &AudioSlot,
    on_state: &StateSlot,
    decoder: &mut audiopus::coder::Decoder,
    media_mid: &mut Option<str0m::media::Mid>,
    opened: &mut bool,
    disconnect: &mut DisconnectWatch,
) -> Result<(), MediaError> {
    use str0m::{Event, Output};
    loop {
        match rtc.poll_output().map_err(|e| MediaError::WebRtc(e.to_string()))? {
            Output::Timeout(_) => return Ok(()),
            Output::Transmit(packet) => {
                let target = sockets
                    .iter()
                    .find(|(_, address)| *address == packet.source)
                    .or_else(|| sockets.first())
                    .map(|(socket, _)| socket.as_ref());
                if let Some(socket) = target
                    && let Err(error) = socket.send_to(&packet.contents, packet.destination).await
                {
                    tracing::debug!(%error, "WebRTC UDP send failed");
                }
            }
            Output::Event(event) => match event {
                Event::Connected => {
                    *opened = true;
                    disconnect.on_state(str0m::IceConnectionState::Connected, true, Instant::now());
                    if let Some(cb) = callback(on_state) {
                        cb("connected".into());
                    }
                }
                Event::IceConnectionStateChange(state) => {
                    let text = format!("{state:?}").to_lowercase();
                    if let Some(cb) = callback(on_state) {
                        cb(text);
                    }
                    disconnect.on_state(state, *opened, Instant::now());
                }
                Event::MediaAdded(added) => *media_mid = Some(added.mid),
                Event::MediaData(data) => {
                    let mut pcm48 = vec![0i16; 5_760];
                    match decoder.decode(
                        audiopus::packet::Packet::try_from(&data.data[..]).ok(),
                        audiopus::MutSignals::try_from(&mut pcm48[..])
                            .map_err(|e| MediaError::Codec(format!("{e:?}")))?,
                        false,
                    ) {
                        Ok(count) => {
                            let pcm24 = pcm_bytes(&pcm48[..count].iter().step_by(2).copied().collect::<Vec<_>>());
                            if !pcm24.is_empty()
                                && let Some(cb) = callback(on_audio)
                            {
                                cb(pcm24);
                            }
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
    use std::sync::atomic::{AtomicBool, Ordering};

    async fn until(mut condition: impl FnMut() -> bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !condition() {
            if Instant::now() > deadline {
                panic!("timed out waiting for {what}");
            }
            time::sleep(Duration::from_millis(10)).await;
        }
    }
    fn pcm16(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|sample| sample.to_le_bytes()).collect()
    }
    fn peak(pcm: &[u8]) -> u16 {
        pcm.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs()).max().unwrap_or(0)
    }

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

    #[test]
    fn host_candidates_include_loopback_interface_addresses() {
        let addresses = host_ipv4_addresses();
        assert!(addresses.contains(&Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn disconnected_only_reports_lost_after_the_grace_period() {
        use str0m::IceConnectionState;
        let now = Instant::now();
        let grace = Duration::from_millis(100);
        let mut watch = DisconnectWatch::default();
        watch.on_state(IceConnectionState::Disconnected, true, now);
        assert!(!watch.lapsed(now + Duration::from_millis(99), grace));
        assert!(watch.lapsed(now + grace, grace));
        assert!(!watch.lapsed(now + grace + grace, grace));

        let mut reconnecting = DisconnectWatch::default();
        reconnecting.on_state(IceConnectionState::Disconnected, true, now);
        assert!(!reconnecting.lapsed(now + Duration::from_millis(50), grace));
        reconnecting.on_state(IceConnectionState::Connected, true, now + Duration::from_millis(50));
        assert!(!reconnecting.lapsed(now + grace + grace, grace));

        let mut closed = DisconnectWatch::default();
        closed.on_state(IceConnectionState::Disconnected, false, now);
        assert!(!closed.lapsed(now + grace + grace, grace));
    }

    #[tokio::test]
    async fn two_peers_exchange_opus_audio_over_loopback() {
        let a = WebrtcPeer::new();
        let b = WebrtcPeer::new();
        let heard_a = Arc::new(Mutex::new(Vec::<u8>::new()));
        let heard_b = Arc::new(Mutex::new(Vec::<u8>::new()));
        let connected_a = Arc::new(AtomicBool::new(false));
        let connected_b = Arc::new(AtomicBool::new(false));
        let callbacks = |heard: &Arc<Mutex<Vec<u8>>>, connected: &Arc<AtomicBool>| {
            let heard = Arc::clone(heard);
            let connected = Arc::clone(connected);
            PeerCallbacks {
                on_audio: Some(Arc::new(move |pcm| lock_slot(&heard).extend(pcm))),
                on_lost: None,
                on_state: Some(Arc::new(move |state| {
                    if state == "connected" {
                        connected.store(true, Ordering::SeqCst);
                    }
                })),
            }
        };
        a.set_callbacks(callbacks(&heard_a, &connected_a));
        b.set_callbacks(callbacks(&heard_b, &connected_b));
        let offer = a.offer().await.expect("offer");
        assert!(offer.lines().any(|line| line.starts_with("a=candidate:")), "{offer}");
        assert!(offer.contains("127.0.0.1"), "{offer}");
        let answer = b.answer(&offer).await.expect("answer");
        assert!(answer.lines().any(|line| line.starts_with("a=candidate:")), "{answer}");
        a.accept(&answer).await.expect("accept");
        until(
            || connected_a.load(Ordering::SeqCst) && connected_b.load(Ordering::SeqCst),
            "both loopback peers to connect",
        )
        .await;
        let tone_a: Vec<i16> = (0..FRAME_SAMPLES).map(|i| if (i / 12) % 2 == 0 { 8000 } else { -8000 }).collect();
        let tone_a = pcm16(&tone_a);
        for _ in 0..30 {
            a.push(&tone_a);
        }
        until(|| peak(&lock_slot(&heard_b)) > 1000, "B to hear A's Opus tone").await;
        let tone_b: Vec<i16> = (0..FRAME_SAMPLES).map(|i| if (i / 12) % 2 == 0 { -7000 } else { 7000 }).collect();
        let tone_b = pcm16(&tone_b);
        for _ in 0..30 {
            b.push(&tone_b);
        }
        until(|| peak(&lock_slot(&heard_a)) > 1000, "A to hear B's Opus tone").await;
        a.close().await.expect("close a");
        b.close().await.expect("close b");
    }

    fn lock_slot<T>(slot: &Arc<Mutex<T>>) -> std::sync::MutexGuard<'_, T> {
        slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
