//! Core-owned, full-duplex PCM voice over one outbound WebSocket.
//!
//! The model remains in the sidecar. Core owns the call, client transport, bounded audio buffering, speech spans and
//! Manager delegation. The host boundary below deliberately keeps `nx-voice` independent of `nx-manager`.
use async_trait::async_trait;
use futures::{stream::{SplitSink, SplitStream}, SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, Mutex as AsyncMutex},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use super::protocol::LiveError;

pub const DUPLEX_URL_DEFAULT: &str = "ws://127.0.0.1:8765/voice";
pub const INPUT_RATE: u32 = 16_000;
pub const INPUT_FRAME_SAMPLES: usize = 1_280;
pub const INPUT_FRAME_MS: u64 = 80;
pub const INPUT_FRAME_BYTES: usize = INPUT_FRAME_SAMPLES * 2;
pub const OUTPUT_RATE: u32 = 24_000;
pub const READY_TIMEOUT: Duration = Duration::from_secs(45);
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
pub const STOP_TIMEOUT: Duration = Duration::from_secs(3);
pub const MAX_MESSAGE_BYTES: usize = 1_048_576;
pub const MAX_OUT_QUEUE: usize = 375;
pub const MAX_INPUT_BYTES: usize = INPUT_RATE as usize * 2 * 2;
pub const FRAME_RING_FRAMES: usize = 750;
pub const MAX_SPEECH_SPANS: usize = 256;
pub const SPEECH_GAP_SAMPLES: usize = 24_000;
pub const SPEECH_PADDING_SAMPLES: usize = 4_800;
pub const MAX_DELEGATE_SAMPLES: usize = 30 * INPUT_RATE as usize;
pub const MAX_PENDING_DELEGATIONS: usize = 4;
pub const MAX_SEEN_DELEGATIONS: usize = 256;
pub const MAX_RESULT_CHARS: usize = 2_000;
pub const NO_CATCH_TEXT: &str = "I did not catch that request. Ask the user to repeat it.";
pub const TOO_MANY_TEXT: &str = "Too many requests are waiting. Ask the user to try again in a moment.";
const VAD_NOISE_FACTOR: f64 = 3.0;
const VAD_MIN_RMS: f64 = 120.0;
const VAD_NOISE_CAP: f64 = 500.0;
const VAD_NOISE_UPDATE: f64 = 0.05;
const VAD_HANGOVER_MS: f64 = 400.0;
const VAD_MIN_SPAN_MS: f64 = 200.0;

/// The manager-facing seam. Its implementation can refer to manager types, while this crate cannot.
#[async_trait]
pub trait DuplexHost: Send + Sync {
    fn call_active(&self) -> bool;
    fn is_current(&self) -> bool;
    fn note_activity(&self);
    fn set_error(&self, code: &str, message: &str, fix: &str);
    fn live_ended(&self);
    async fn transcribe(&self, wav: Vec<u8>) -> Result<String, String>;
    /// Hand a delegated utterance to the Manager (as Python's `svc.live_utterance`). False when the call ended.
    async fn live_utterance(&self, transcript: &str, delegation_id: &str) -> bool;
}

#[async_trait]
pub trait DuplexSocket: Send + Sync {
    async fn recv(&self) -> Result<Option<DuplexMessage>, String>;
    async fn send(&self, message: DuplexMessage) -> Result<(), String>;
    async fn close(&self) -> Result<(), String>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DuplexMessage { Text(String), Binary(Vec<u8>) }

type WsStream = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
struct TungsteniteSocket { sink: AsyncMutex<SplitSink<WsStream, Message>>, stream: AsyncMutex<SplitStream<WsStream>> }

// Validate without URL dependencies: only ws(s), host, optional valid port; no credentials/fragments/whitespace.
pub fn valid_duplex_url(value: &str) -> bool {
    if value.is_empty() || value.chars().count() > 2_048 || value.chars().any(char::is_whitespace) { return false; }
    let Some((scheme, rest)) = value.split_once("://") else { return false; };
    if scheme != "ws" && scheme != "wss" { return false; }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || rest.contains('#') { return false; }
    let host_port = if authority.starts_with('[') {
        let Some(end) = authority.find(']') else { return false; };
        let host = &authority[1..end];
        if host.is_empty() || !host.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') { return false; }
        let suffix = &authority[end + 1..];
        if suffix.is_empty() { return true; }
        let Some(port) = suffix.strip_prefix(':') else { return false; };
        return valid_port(port);
    } else { authority };
    let (_host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => (host, Some(port)),
        Some(_) if host_port.contains(':') => (host_port, None),
        _ => (host_port, None),
    };
    port.is_none_or(valid_port)
}
fn valid_port(port: &str) -> bool { port.parse::<u16>().is_ok_and(|p| p > 0) }
fn require_url(url: &str) -> Result<(), LiveError> {
    if valid_duplex_url(url) { Ok(()) } else { Err(LiveError::new("duplex_config", "The duplex service URL must be a ws:// or wss:// URL without credentials")) }
}

pub async fn connect_duplex(url: &str) -> Result<Arc<dyn DuplexSocket>, LiveError> {
    require_url(url)?;
    let (ws, _) = timeout(READY_TIMEOUT, connect_async(url)).await
        .map_err(|_| LiveError::new("duplex_timeout", "Timed out connecting to the duplex voice"))?
        .map_err(|e| LiveError::new("duplex_start", format!("Could not connect to the duplex voice: {}", e)))?;
    let (sink, stream) = ws.split();
    Ok(Arc::new(TungsteniteSocket { sink: AsyncMutex::new(sink), stream: AsyncMutex::new(stream) }))
}

#[async_trait]
impl DuplexSocket for TungsteniteSocket {
    async fn recv(&self) -> Result<Option<DuplexMessage>, String> {
        let mut ws = self.stream.lock().await;
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(s))) => return Ok(Some(DuplexMessage::Text(s.to_string()))),
                Some(Ok(Message::Binary(b))) => return Ok(Some(DuplexMessage::Binary(b.to_vec()))),
                Some(Ok(Message::Close(_))) | None => return Ok(None),
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e.to_string()),
            }
        }
    }
    async fn send(&self, message: DuplexMessage) -> Result<(), String> {
        let frame = match message { DuplexMessage::Text(s) => Message::Text(s.into()), DuplexMessage::Binary(b) => Message::Binary(b.into()) };
        self.sink.lock().await.send(frame).await.map_err(|e| e.to_string())
    }
    async fn close(&self) -> Result<(), String> { self.sink.lock().await.close().await.map_err(|e| e.to_string()) }
}

/// Stateful streaming linear PCM16 resampler. Partial samples and interpolation phase survive feeds.
#[derive(Clone, Debug)]
pub struct StreamResampler { step: f64, next_pos: f64, count: usize, prev: Option<i16>, tail: Option<u8> }
impl StreamResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Result<Self, &'static str> {
        if in_rate == 0 || out_rate == 0 { return Err("sample rates must be positive"); }
        Ok(Self { step: f64::from(in_rate) / f64::from(out_rate), next_pos: 0.0, count: 0, prev: None, tail: None })
    }
    pub fn feed(&mut self, pcm: &[u8]) -> Vec<u8> {
        if pcm.is_empty() { return Vec::new(); }
        let mut data = Vec::with_capacity(pcm.len() + usize::from(self.tail.is_some()));
        if let Some(b) = self.tail.take() { data.push(b); }
        data.extend_from_slice(pcm);
        if data.len() % 2 != 0 { self.tail = data.pop(); }
        let values: Vec<i16> = data.as_chunks::<2>().0.iter().map(|p| i16::from_le_bytes([p[0], p[1]])).collect();
        if values.is_empty() { return Vec::new(); }
        let n = values.len();
        let data_start = if self.prev.is_some() { self.count.saturating_sub(1) } else { self.count };
        let mut samples = Vec::with_capacity(n);
        if let Some(prev) = self.prev { samples.push(prev); }
        samples.extend_from_slice(&values);
        let last_index = self.count + n - 1;
        let mut pos = self.next_pos;
        let mut output = Vec::new();
        while pos < last_index as f64 {
            let index = pos as usize;
            let Some(&a) = index.checked_sub(data_start).and_then(|i| samples.get(i)) else { break; };
            let Some(&b) = index.checked_add(1).and_then(|i| i.checked_sub(data_start)).and_then(|i| samples.get(i)) else { break; };
            let frac = pos - index as f64;
            let x = if frac == 0.0 { f64::from(a) } else { f64::from(a) * (1.0-frac) + f64::from(b) * frac };
            output.extend_from_slice(&(x.round().clamp(-32768.0, 32767.0) as i16).to_le_bytes());
            pos += self.step;
        }
        self.next_pos = pos;
        self.count += n;
        self.prev = values.last().copied();
        output
    }
}
impl Default for StreamResampler { fn default() -> Self { Self::new(OUTPUT_RATE, INPUT_RATE).unwrap_or(Self {step:1.5,next_pos:0.0,count:0,prev:None,tail:None}) } }

/// RMS amplitude of little-endian PCM16 audio, ignoring an odd final byte.
pub fn frame_rms(frame: &[u8]) -> f64 {
    let samples = frame.chunks_exact(2);
    let count = samples.len();
    if count == 0 { return 0.0; }
    let sum: f64 = samples.map(|p| { let n = f64::from(i16::from_le_bytes([p[0],p[1]])); n*n }).sum();
    (sum / count as f64).sqrt()
}
/// Adaptive-energy VAD. Returned spans are inclusive-start/exclusive-end, offset by `start_frame`.
pub fn detect_speech_spans(frames: &[Vec<u8>], start_frame: usize, frame_ms: f64, noise_factor: f64,
    min_rms: f64, hangover_ms: f64, min_span_ms: f64) -> Vec<(usize, usize)> {
    if frames.is_empty() || frame_ms <= 0.0 { return Vec::new(); }
    let energies: Vec<f64> = frames.iter().map(|f| frame_rms(f)).collect();
    let mut noise = energies[0].min(VAD_NOISE_CAP);
    let mut active = Vec::new();
    for (i, energy) in energies.iter().copied().enumerate() {
        if energy > min_rms.max(noise * noise_factor) { active.push(i); }
        else { noise = (noise + (energy.min(VAD_NOISE_CAP * 1.5) - noise) * VAD_NOISE_UPDATE).max(0.0); }
    }
    if active.is_empty() { return Vec::new(); }
    let hang = (hangover_ms / frame_ms).round().max(0.0) as usize;
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in active {
        if let Some(group) = groups.last_mut().filter(|g| i.saturating_sub(*g.last().unwrap_or(&i)) <= hang + 1) { group.push(i); }
        else { groups.push(vec![i]); }
    }
    groups.into_iter().filter_map(|g| {
        let first = *g.first()?; let last = *g.last()?;
        if (last-first+1) as f64 * frame_ms < min_span_ms { return None; }
        Some((start_frame + first, start_frame + frames.len().min(last + 1 + hang)))
    }).collect()
}

#[derive(Clone, Debug, Default)]
pub struct DuplexStats { counts: BTreeMap<String, u64> }
impl DuplexStats { fn inc(&mut self,k:&str) { *self.counts.entry(k.into()).or_default() += 1; } pub fn counts(&self)->&BTreeMap<String,u64>{&self.counts} }
struct State {
    ending: bool, muted: bool, accept_input: bool, frames: VecDeque<(usize,Vec<u8>)>, next_frame: usize,
    spans: VecDeque<(usize,usize)>, last_delegate_frame: isize, seen: VecDeque<String>, seen_set: HashSet<String>,
    pending: HashSet<String>, answers: BTreeMap<String,Vec<String>>, result_state: BTreeMap<String,String>,
    pcm: Vec<u8>, noise: Option<f64>, stats: DuplexStats, farewell_pending: bool,
}

/// A ready full-duplex voice session. Client-specific websocket bindings implement `DuplexClient`.
pub struct DuplexVoice {
    host: Arc<dyn DuplexHost>, url: String, socket: Arc<dyn DuplexSocket>, state: Arc<Mutex<State>>,
    resampler: Mutex<StreamResampler>, send_lock: AsyncMutex<()>, reader: Mutex<Option<JoinHandle<()>>>,
    out: mpsc::Sender<DuplexMessage>, out_rx: Mutex<Option<mpsc::Receiver<DuplexMessage>>>,
}
#[async_trait]
pub trait DuplexClient: Send + Sync {
    async fn receive(&self) -> Result<Option<DuplexMessage>, String>;
    async fn send(&self, message: DuplexMessage) -> Result<(), String>;
    async fn close(&self, code: u16) -> Result<(), String>;
}
impl DuplexVoice {
    pub async fn open(host: Arc<dyn DuplexHost>, url: impl Into<String>) -> Result<Arc<Self>, LiveError> {
        let url=url.into(); require_url(&url)?;
        let socket=connect_duplex(&url).await?;
        let ready = timeout(READY_TIMEOUT, socket.recv()).await;
        match ready {
            Err(_) => { let _=socket.close().await; return Err(LiveError::new("duplex_timeout","Timed out waiting for the duplex voice to become ready")); }
            Ok(Err(_)) | Ok(Ok(None)) => { let _=socket.close().await; return Err(LiveError::new("duplex_closed","The duplex voice ended before it was ready")); }
            Ok(Ok(Some(DuplexMessage::Text(t)))) if parse_text(&t).ok().and_then(|v|v.get("ready").and_then(Value::as_bool))==Some(true) => {},
            _ => { let _=socket.close().await; return Err(LiveError::new("duplex_protocol","The duplex voice did not send a readiness event")); }
        }
        let (out, rx)=mpsc::channel(MAX_OUT_QUEUE);
        let voice=Arc::new(Self {host,url,socket:socket.clone(),state:Arc::new(Mutex::new(State{ending:false,muted:false,accept_input:true,frames:VecDeque::new(),next_frame:0,spans:VecDeque::new(),last_delegate_frame:-1,seen:VecDeque::new(),seen_set:HashSet::new(),pending:HashSet::new(),answers:BTreeMap::new(),result_state:BTreeMap::new(),pcm:Vec::new(),noise:None,stats:DuplexStats::default(),farewell_pending:false})),resampler:Mutex::new(StreamResampler::default()),send_lock:AsyncMutex::new(()),reader:Mutex::new(None),out,out_rx:Mutex::new(Some(rx))});
        { let mut s=lock(&voice.state); s.stats.inc("open");s.stats.inc("ready"); }
        let weak=Arc::downgrade(&voice);
        let task=tokio::spawn(async move {
            loop {
                let Some(v)=weak.upgrade() else { break; };
                if lock(&v.state).ending { break; }
                drop(v);
                let Some(v)=weak.upgrade() else { break; };
                match v.socket.recv().await {
                    Ok(Some(DuplexMessage::Binary(b))) => { if b.len()%2!=0 {v.lost("The duplex voice sent malformed audio","duplex_protocol");break;} v.enqueue_client(DuplexMessage::Binary(b));v.host.note_activity(); }
                    Ok(Some(DuplexMessage::Text(t))) => if let Err(e)=v.handle_event(&t).await {v.lost(&e.message,&e.code);break;},
                    Ok(None) => {v.lost("The duplex voice ended the call.","duplex_eof");break;}
                    Err(_) => {v.lost("The duplex voice connection failed.","duplex_failed");break;}
                }
            }
        });
        *lock(&voice.reader)=Some(task);
        Ok(voice)
    }
    pub fn url(&self)->&str { &self.url }
    pub fn stats(&self)->DuplexStats { lock(&self.state).stats.clone() }
    pub fn info(&self)->Value { let s=lock(&self.state);json!({"style":"duplex","client_attached":false,"counts":s.stats.counts}) }
    pub async fn close(&self, reason:&str) {
        { let mut s=lock(&self.state); if s.ending{return;} s.ending=true;s.stats.inc(&format!("close.{reason}")); }
        let task=lock(&self.reader).take(); if let Some(task)=task { task.abort(); let _=task.await; }
        let _=timeout(STOP_TIMEOUT,self.socket.close()).await;
    }
    fn lost(&self,message:&str,code:&str) {
        {let mut s=lock(&self.state);if s.ending{return;}s.ending=true;s.stats.inc(&format!("lost.{code}"));}
        if self.host.call_active(){self.host.set_error(code,message,"Start the call again.");}
        self.host.live_ended();
    }
    async fn handle_event(&self, raw:&str)->Result<(),LiveError> {
        let event=parse_text(raw)?;
        if event.get("clear").is_some_and(|v|v.as_bool().unwrap_or(false)){lock(&self.state).stats.inc("event.clear");}
        if let Some(p)=event.get("speech") && let (Some(a),Some(b))=(p.get("start").and_then(Value::as_u64),p.get("end").and_then(Value::as_u64))&& b>a {let mut s=lock(&self.state);if s.spans.len()==MAX_SPEECH_SPANS{s.spans.pop_front();}s.spans.push_back((a as usize,b as usize));s.stats.inc("speech.spans");drop(s);self.host.note_activity();}
        if let Some(p)=event.get("delegate") {self.handle_delegate(p).await;}
        Ok(())
    }
    pub async fn feed_client_audio(&self, bytes:&[u8])->Result<(),LiveError> {
        {
            let mut s = lock(&self.state);
            if !s.accept_input || s.muted || s.ending { return Ok(()); }
            s.stats.inc("audio.from_client");
        }
        let converted = lock(&self.resampler).feed(bytes);
        let mut outgoing: Vec<(Vec<u8>, bool)> = Vec::new();
        {
            let mut s = lock(&self.state);
            s.pcm.extend(converted);
            if s.pcm.len() > MAX_INPUT_BYTES {
                let mut excess = s.pcm.len() - MAX_INPUT_BYTES;
                if !excess.is_multiple_of(2) { excess += 1; }
                let n = excess.min(s.pcm.len());
                s.pcm.drain(..n);
                s.stats.inc("audio.dropped_oldest");
            }
            while s.pcm.len() >= INPUT_FRAME_BYTES && !s.ending && s.accept_input && !s.muted {
                let frame: Vec<u8> = s.pcm.drain(..INPUT_FRAME_BYTES).collect();
                let rms = frame_rms(&frame);
                let noise = s.noise.unwrap_or(rms.min(VAD_NOISE_CAP));
                let loud = rms > VAD_MIN_RMS.max(noise * VAD_NOISE_FACTOR);
                if !loud {
                    s.noise = Some((noise + (rms.min(VAD_NOISE_CAP * 1.5) - noise) * VAD_NOISE_UPDATE).max(0.0));
                }
                let idx = s.next_frame;
                s.next_frame += 1;
                if s.frames.len() == FRAME_RING_FRAMES { s.frames.pop_front(); }
                s.frames.push_back((idx, frame.clone()));
                outgoing.push((frame, loud));
            }
        }
        for (frame, loud) in outgoing {
            if loud { self.host.note_activity(); }
            let _g = self.send_lock.lock().await;
            if timeout(WRITE_TIMEOUT, self.socket.send(DuplexMessage::Binary(frame))).await.is_err() {
                self.lost("The duplex voice stopped accepting audio.", "duplex_write_timeout");
                return Ok(());
            }
        }
        Ok(())
    }
    pub fn set_muted(&self,muted:bool){let mut s=lock(&self.state);s.muted=muted;s.stats.inc(if muted{"client.mute"}else{"client.unmute"});}
    pub fn stop_input(&self){let mut s=lock(&self.state);s.accept_input=false;s.farewell_pending=true;}
    pub fn attach_client(self: &Arc<Self>, client:Arc<dyn DuplexClient>)->JoinHandle<()> {
        let Some(mut rx)=lock(&self.out_rx).take() else { return tokio::spawn(async {}); };
        let sender_client=client.clone();
        let sender=tokio::spawn(async move{while let Some(m)=rx.recv().await{if sender_client.send(m).await.is_err(){break;}}});
        let this=Arc::clone(self);
        tokio::spawn(async move {
            loop { match client.receive().await {Ok(Some(DuplexMessage::Binary(b)))=>{let _=this.feed_client_audio(&b).await;},Ok(Some(DuplexMessage::Text(t))) if t=="mute"=>this.set_muted(true),Ok(Some(DuplexMessage::Text(t))) if t=="unmute"=>this.set_muted(false),Ok(Some(_))=>{},Ok(None)|Err(_)=>break} }
            sender.abort(); let _=sender.await;
        })
    }
    fn enqueue_client(&self,msg:DuplexMessage){let mut s=lock(&self.state);s.stats.inc("audio.to_client");let _=self.out.try_send(msg);}
    async fn handle_delegate(&self,p:&Value){
        if !self.host.is_current(){return;}let Some(id)=p.get("id").and_then(Value::as_str).filter(|x|!x.is_empty()&&x.chars().count()<=200) else{return;};let Some(frame)=p.get("frame").and_then(Value::as_u64).map(|n|n as usize) else{return;};
        let full = {let mut s=lock(&self.state);if !s.seen_set.insert(id.to_owned()){return;}if s.seen.len()==MAX_SEEN_DELEGATIONS&& let Some(old)=s.seen.pop_front(){s.seen_set.remove(&old);s.result_state.remove(&old);}s.seen.push_back(id.to_owned());s.stats.inc("delegate.received");s.pending.len()>=MAX_PENDING_DELEGATIONS };
        if full { self.send_result(id,"failed",TOO_MANY_TEXT).await; return; }
        self.host.note_activity();let text=p.get("text").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        if !text.is_empty(){lock(&self.state).pending.insert(id.to_owned());let v=self.clone_for_task();let owned_id=id.to_owned();tokio::spawn(async move{v.run_delegate(owned_id,Vec::new(),text).await;});return;}
        let (spans,lower,frames,next)={let mut s=lock(&self.state);let previous=s.last_delegate_frame;s.last_delegate_frame=s.last_delegate_frame.max(frame as isize);let lower=previous.max(0) as usize;let spans:Vec<_>=if !s.spans.is_empty(){s.spans.iter().copied().filter(|(a,b)|a<b&&*b>lower&&*b<=frame).collect()}else{let window:Vec<_>=s.frames.iter().filter(|(i,_)|*i>=lower&&*i<frame).cloned().collect();detect_speech_spans(&window.iter().map(|(_,b)|b.clone()).collect::<Vec<_>>(),window.first().map_or(0,|(i,_)|*i),INPUT_FRAME_MS as f64,VAD_NOISE_FACTOR,VAD_MIN_RMS,VAD_HANGOVER_MS,VAD_MIN_SPAN_MS)};(spans,lower,s.frames.clone(),s.next_frame)};
        let wav=delegate_wav(&frames,&spans,lower,INPUT_RATE as usize);let _=next;
        if spans.is_empty()||wav.is_empty(){lock(&self.state).stats.inc("delegate.empty");self.send_result(id,"failed",NO_CATCH_TEXT).await;return;}
        lock(&self.state).pending.insert(id.to_owned());let v=self.clone_for_task();let owned_id=id.to_owned();tokio::spawn(async move{v.run_delegate(owned_id,wav,String::new()).await;});
    }
    fn clone_for_task(&self)->Self { Self {host:self.host.clone(),url:self.url.clone(),socket:self.socket.clone(),state:self.state.clone(),resampler:Mutex::new(StreamResampler::default()),send_lock:AsyncMutex::new(()),reader:Mutex::new(None),out:self.out.clone(),out_rx:Mutex::new(None)} }
    pub fn speak(&self,id:&str,text:&str){let mut s=lock(&self.state);if !s.ending&&s.pending.contains(id){let t=text.trim();if !t.is_empty(){s.answers.entry(id.into()).or_default().push(t.into());}}}
    pub fn progress(&self,id:&str,text:&str)->bool{let s=lock(&self.state);if s.ending||!s.pending.contains(id)||s.result_state.get(id).is_some_and(|x|x=="terminal"){return false;}drop(s);let t: String=text.chars().take(MAX_RESULT_CHARS).collect();if t.trim().is_empty(){return false;}let v=self.clone_for_task();let id=id.to_owned();tokio::spawn(async move{v.send_result(&id,"working",t.trim()).await;});true}
    pub fn turn_done(&self,id:&str,error:Option<&str>){let mut s=lock(&self.state);if !s.pending.remove(id){return;}let parts=s.answers.remove(id).unwrap_or_default();let mut text=parts.join(" ");if text.is_empty()&& let Some(e)=error{text=e.to_owned();}drop(s);let v=self.clone_for_task();let id=id.to_owned();let status=if error.is_some(){"failed"}else{"done"};tokio::spawn(async move{v.send_result(&id,status,&text).await;});}
    async fn send_result(&self,id:&str,status:&str,text:&str){
        {
            let mut s = lock(&self.state);
            if status == "working" && s.result_state.get(id).is_some_and(|x| x == "terminal") { return; }
            if status != "working" { s.result_state.insert(id.into(), "terminal".into()); }
            if s.ending { return; }
            s.stats.inc(if status == "working" { "result.working" } else { "result.failed" });
        }
        let value = json!({"result":{"id":id,"status":status,"text":text.chars().take(MAX_RESULT_CHARS).collect::<String>()}}).to_string();
        let _g = self.send_lock.lock().await;
        if timeout(WRITE_TIMEOUT, self.socket.send(DuplexMessage::Text(value))).await.is_err() {
            self.lost("The duplex voice stopped accepting audio.", "duplex_write_timeout");
        }
    }
    async fn run_delegate(&self, id: String, wav: Vec<u8>, text: String) {
        let mut succeeded = false;
        if self.host.is_current() {
            let transcript = if !text.is_empty() {
                text
            } else {
                match self.host.transcribe(wav).await {
                    Ok(raw) => raw.trim().to_owned(),
                    Err(_) => String::new(),
                }
            };
            let live = {
                let s = lock(&self.state);
                !s.ending && !transcript.is_empty()
            };
            if live {
                if self.host.live_utterance(&transcript, &id).await {
                    succeeded = true;
                    lock(&self.state).stats.inc("delegate.transcribed");
                }
            } else if transcript.is_empty() {
                lock(&self.state).stats.inc("delegate.no_transcript");
            }
        }
        if !succeeded {
            let ending = {
                let mut s = lock(&self.state);
                s.pending.remove(&id);
                s.answers.remove(&id);
                s.ending
            };
            if !ending { self.send_result(&id, "failed", NO_CATCH_TEXT).await; }
        }
    }
}
fn lock<T>(m:&Mutex<T>)->std::sync::MutexGuard<'_,T>{m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)}
fn parse_text(raw:&str)->Result<Value,LiveError>{if raw.len()>MAX_MESSAGE_BYTES{return Err(LiveError::new("duplex_protocol","The duplex voice sent a malformed event"));}let v:Value=serde_json::from_str(raw).map_err(|_|LiveError::new("duplex_protocol","The duplex voice sent a malformed event"))?;if !v.is_object(){return Err(LiveError::new("duplex_protocol","The duplex voice sent a malformed event"));}Ok(v)}

/// Build mono PCM16 little-endian RIFF/WAVE from speech spans, merging adjacent utterances and applying the Python limits.
pub fn delegate_wav(frames:&VecDeque<(usize,Vec<u8>)>,spans:&[(usize,usize)],lower_frame:usize,sample_rate:usize)->Vec<u8>{
    if sample_rate==0{return Vec::new();}let lower=lower_frame.saturating_mul(INPUT_FRAME_SAMPLES);let gap=(1.5*sample_rate as f64) as usize;
    let mut spans=spans.iter().map(|(a,b)|(a.saturating_mul(INPUT_FRAME_SAMPLES).max(lower),b.saturating_mul(INPUT_FRAME_SAMPLES))).filter(|(a,b)|b>a).collect::<Vec<_>>();spans.sort_unstable();let mut merged:Vec<(usize,usize)>=Vec::new();for (a,b) in spans{if let Some(last)=merged.last_mut().filter(|x|a.saturating_sub(x.1)<gap){last.1=last.1.max(b);}else{merged.push((a,b));}}
    let Some((mut start,mut end))=merged.last().copied() else{return Vec::new();};start=start.saturating_sub(SPEECH_PADDING_SAMPLES).max(lower);end=end.saturating_add(SPEECH_PADDING_SAMPLES);if end.saturating_sub(start)>MAX_DELEGATE_SAMPLES{start=end.saturating_sub(MAX_DELEGATE_SAMPLES).max(lower);}
    let available_start=frames.front().map_or(0,|(i,_)|i.saturating_mul(INPUT_FRAME_SAMPLES));let available_end=frames.back().map_or(0,|(i,_)|(i+1).saturating_mul(INPUT_FRAME_SAMPLES));start=start.max(available_start);end=end.min(available_end);if end<=start{return Vec::new();}
    let mut pcm=Vec::new();for sample in start..end{let idx=sample/INPUT_FRAME_SAMPLES;let Some((_,f))=frames.iter().find(|(i,_)|*i==idx) else{continue;};let off=(sample%INPUT_FRAME_SAMPLES)*2;if let Some(part)=f.get(off..off+2){pcm.extend_from_slice(part);}}
    if pcm.is_empty(){return Vec::new();}let data_len=pcm.len() as u32;let mut wav=Vec::with_capacity(44+pcm.len());wav.extend_from_slice(b"RIFF");wav.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());wav.extend_from_slice(b"WAVEfmt ");wav.extend_from_slice(&16u32.to_le_bytes());wav.extend_from_slice(&1u16.to_le_bytes());wav.extend_from_slice(&1u16.to_le_bytes());wav.extend_from_slice(&(sample_rate as u32).to_le_bytes());wav.extend_from_slice(&((sample_rate*2) as u32).to_le_bytes());wav.extend_from_slice(&2u16.to_le_bytes());wav.extend_from_slice(&16u16.to_le_bytes());wav.extend_from_slice(b"data");wav.extend_from_slice(&data_len.to_le_bytes());wav.extend_from_slice(&pcm);wav
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn url_rules_match_python_contract(){for x in ["ws://host/voice","wss://127.0.0.1:65535/x","ws://[::1]:8"]{assert!(valid_duplex_url(x),"{x}");}for x in ["http://host","ws://user@host","ws://host:0","ws://host#frag","ws://bad host"]{assert!(!valid_duplex_url(x),"{x}");}}
    #[test] fn rms_and_vad_are_little_endian_and_bounded(){let loud=std::iter::repeat_n([0x40,0x1f], INPUT_FRAME_SAMPLES).flatten().collect::<Vec<_>>();let silence=vec![0;INPUT_FRAME_BYTES];assert!(frame_rms(&loud)>7_000.0);let spans=detect_speech_spans(&[silence.clone(),loud.clone(),loud.clone(),loud.clone(),loud,silence],0,80.0,VAD_NOISE_FACTOR,VAD_MIN_RMS,VAD_HANGOVER_MS,VAD_MIN_SPAN_MS);assert_eq!(spans,vec![(1,6)]);}
    #[test] fn wav_is_standard_pcm_and_clips_to_available_audio(){let f=std::iter::repeat_n([0x01,0], INPUT_FRAME_SAMPLES).flatten().collect::<Vec<_>>();let q=VecDeque::from([(0,f)]);let wav=delegate_wav(&q,&[(0,1)],0,16_000);assert!(wav.starts_with(b"RIFF"));assert_eq!(&wav[8..12],b"WAVE");assert_eq!(&wav[20..22],&1u16.to_le_bytes());}
}
