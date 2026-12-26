//! Core-owned Cascade voice session. Runtime/Manager operations are injected through `CascadeHost` so nx-voice never
//! depends on nx-manager. The host owns session authorization and maps delegation completions back via `add_result`.

use crate::live::cascade_brain::{CascadeBrain, CascadeError, Clause, Delegated, LlmConfig, ReplyItem};
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{collections::VecDeque, sync::Arc, time::Instant};
use tokio::sync::Mutex;
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

pub const CASCADE_MAX_PAUSE_MS: u64 = 800;
pub const OUTPUT_RATE: u32 = 24_000;
pub const INPUT_RATE: u32 = 16_000;
pub const OUT_FRAME_SAMPLES: usize = 960;
pub const BARGE_IN_SPEECH_S: f32 = 0.25;
pub const MERGE_WINDOW_S: f64 = 1.5;
pub const MERGE_SPEECH_S: f32 = 0.15;
pub const TICKER_S: f64 = 0.1;
pub const MAX_RESULT_CHARS: usize = 2000;
pub const ACK_PHRASES: [&str; 4] = ["Sure, let me check on that.","Got it, one sec.","Okay, checking.","On it."];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CascadeErrorKind { Closed, InvalidAudio, Host, Speech, Brain }
#[derive(Clone, Debug)] pub struct CascadeVoiceError { pub kind: CascadeErrorKind, pub message: String }
impl std::fmt::Display for CascadeVoiceError { fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str(&self.message)} }
impl std::error::Error for CascadeVoiceError {}
impl From<CascadeError> for CascadeVoiceError { fn from(e:CascadeError)->Self{Self{kind:CascadeErrorKind::Brain,message:e.to_string()}} }

/// Adapter for the Manager and workspace services. All manager-owned behavior crosses this boundary.
#[async_trait]
pub trait CascadeHost: Send + Sync {
    fn settings(&self) -> Value;
    fn call_id(&self) -> &str;
    async fn dispatch(&self, delegation_id: &str, request: &str) -> Result<(), String>;
    async fn voice_context(&self) -> Result<(String,String), String> { Ok((String::new(),String::new())) }
    async fn record(&self, _kind: &str, _text: &str) -> Result<(), String> { Ok(()) }
    /// Reset the call's idle clock (Python `svc.note_activity`).
    fn note_activity(&self) {}
    /// Record the user caption in the Manager transcript (Python `svc.voice_transcript`).
    fn voice_transcript(&self, _text: &str) {}
    /// Mirror the Manager call's listening flag.
    fn set_listening(&self, _listening: bool) {}
    /// Mirror the Manager call's speaking flag.
    fn set_speaking(&self, _speaking: bool) {}
    /// Whether call recording is enabled for this call (Python `recording_enabled(svc.settings())`).
    fn recording_enabled(&self) -> bool { crate::live::recorder::recording_enabled(&self.settings(), None) }
}

/// Local speech and turn-recognition boundary. Implementations normally wrap the shared voice model workers.
#[async_trait]
pub trait CascadeSpeech: Send + Sync {
    /// Transcribe PCM16 mono WAV (normally 16 kHz) and return the text.
    async fn transcribe(&self, wav: &[u8]) -> Result<String,String>;
    /// Synthesize text as the speech service's WAV byte stream (header followed by PCM).
    async fn synthesize(&self, text: &str) -> Result<Vec<u8>,String>;
    /// Load/prepare the STT model if needed.
    async fn prepare(&self) -> Result<(), String> { Ok(()) }
    /// Stop any synthesis in progress (barge-in or merge); true when accepted.
    async fn stop(&self) -> bool { true }
    /// Release the owned speech service on close.
    fn unload(&self) {}
}

/// VAD/turn detector adapter. Times are seconds from the detector's monotonic clock.
#[async_trait]
pub trait CascadeDetector: Send + Sync {
    async fn feed(&mut self, samples: &[f32]) -> Result<Vec<CascadeTurnEvent>, String>;
    fn in_speech(&self) -> bool;
    fn speech_prob(&self) -> f32;
}
#[derive(Clone, Debug, PartialEq)]
pub enum CascadeTurnEvent {
    SpeechStarted { t: f64 },
    SpeechProgress { t: f64, audio: Vec<f32> },
    SpeechPaused { t: f64, audio: Vec<f32> },
    TurnEnded { t: f64, audio: Vec<f32>, p_complete: f64, reason: String },
}

/// Streaming backchannel detector (Python `BackchannelModel`).
#[async_trait]
pub trait CascadeBackchannel: Send + Sync {
    async fn feed(&mut self, samples: &[f32], bot_state: [f32; 8])
        -> Result<Option<crate::live::backchannel::BackchannelDecision>, String>;
    async fn reset(&mut self) -> Result<(), String> { Ok(()) }
}

/// Snapshot of the brain counters a reply timing needs.
#[derive(Clone, Debug, Default)]
pub struct BrainSnapshot {
    pub last_prefill_ms: Option<f64>,
    pub last_waited_for_prefill_ms: f64,
    pub last_prompt_n: Option<i64>,
}

/// Streaming reply/announcement used by the adapter (implemented by `cascade_brain::Reply`).
#[async_trait]
pub trait CascadeReplyStream: Send {
    async fn next(&mut self) -> Result<Option<ReplyItem>, String>;
}

/// Dropping a reply closes it (Python `agen.aclose()`).
#[async_trait]
impl CascadeReplyStream for crate::live::cascade_brain::Reply {
    async fn next(&mut self) -> Result<Option<ReplyItem>, String> {
        crate::live::cascade_brain::Reply::next(self).await.map_err(|e| e.to_string())
    }
}

/// The CascadeBrain surface the voice adapter drives; tests can inject a fake.
pub trait CascadeBrainDriver: Send + Sync {
    async fn warm(&self) -> Result<(), String> { Ok(()) }
    fn prefill(&self, text: &str);
    fn reply(&self, user_text: &str) -> Box<dyn CascadeReplyStream>;
    fn announce(&self) -> Box<dyn CascadeReplyStream>;
    fn add_result(&self, delegation_id: &str, text: &str);
    fn retract_last_turn(&self);
    fn should_announce(&self, user_speech_prob: f32, bot_speaking: bool) -> bool;
    fn spoken(&self, text: &str, interrupted: bool);
    fn brain_stats(&self) -> BrainSnapshot;
}

impl CascadeBrainDriver for CascadeBrain {
    async fn warm(&self) -> Result<(), String> { CascadeBrain::warm(self).await; Ok(()) }
    fn prefill(&self, text: &str) { CascadeBrain::prefill(self, text); }
    fn reply(&self, user_text: &str) -> Box<dyn CascadeReplyStream> { Box::new(CascadeBrain::reply(self, user_text)) }
    fn announce(&self) -> Box<dyn CascadeReplyStream> { Box::new(CascadeBrain::announce(self)) }
    fn add_result(&self, delegation_id: &str, text: &str) { CascadeBrain::add_result(self, delegation_id, text); }
    fn retract_last_turn(&self) { CascadeBrain::retract_last_turn(self); }
    fn should_announce(&self, user_speech_prob: f32, bot_speaking: bool) -> bool {
        CascadeBrain::should_announce(self, user_speech_prob, bot_speaking)
    }
    fn spoken(&self, text: &str, interrupted: bool) { CascadeBrain::spoken(self, text, interrupted); }
    fn brain_stats(&self) -> BrainSnapshot {
        let stats = CascadeBrain::stats(self);
        BrainSnapshot { last_prefill_ms: stats.last_prefill_ms,
            last_waited_for_prefill_ms: stats.last_waited_for_prefill_ms, last_prompt_n: stats.last_prompt_n }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CascadeStats { pub input_frames:u64, pub turns:u64, pub transcriptions:u64, pub replies:u64, pub errors:u64 }

/// One live Cascade session. Methods are serialized by a Tokio mutex; no synchronous lock crosses an await.
pub struct CascadeVoice {
    host: Arc<dyn CascadeHost>, speech: Arc<dyn CascadeSpeech>, detector: Mutex<Box<dyn CascadeDetector>>,
    brain: Mutex<CascadeBrain>, input: Mutex<VecDeque<Vec<u8>>>, accepting: Mutex<bool>,
    user_audio: Mutex<Vec<u8>>, started: Instant, pub stats: Mutex<CascadeStats>,
}
impl CascadeVoice {
    pub async fn new(host:Arc<dyn CascadeHost>, speech:Arc<dyn CascadeSpeech>, detector:Box<dyn CascadeDetector>, config:LlmConfig)->Result<Self,CascadeVoiceError>{
        let (memory,soul)=host.voice_context().await.unwrap_or_default();
        let mut prompt=crate::live::cascade_prompt::SYSTEM_PROMPT.to_owned();
        if !memory.trim().is_empty(){prompt.push_str("\n\nUser memory:\n");prompt.push_str(memory.trim());}
        if !soul.trim().is_empty(){prompt.push_str("\n\nAssistant style:\n");prompt.push_str(soul.trim());}
        let weak=host.clone();
        let brain=CascadeBrain::with_prompt(config,Arc::new(move|id:&str,text:&str|{let h=weak.clone();let i=id.to_owned();let t=text.to_owned();tokio::spawn(async move{let _=h.dispatch(&i,&t).await;});}),&prompt,16_384,Vec::new())?;
        Ok(Self{host,speech,detector:Mutex::new(detector),brain:Mutex::new(brain),input:Mutex::new(VecDeque::new()),accepting:Mutex::new(true),user_audio:Mutex::new(Vec::new()),started:Instant::now(),stats:Mutex::new(CascadeStats::default())})
    }
    pub fn call_id(&self)->&str{self.host.call_id()}
    pub async fn open(&self)->Result<(),CascadeVoiceError>{self.brain.lock().await.warm().await;Ok(())}
    pub async fn stop_input(&self){*self.accepting.lock().await=false;}
    pub async fn add_result(&self,id:&str,text:&str){self.brain.lock().await.add_result(id,text);}
    pub async fn feed_pcm24(&self,pcm:&[u8])->Result<Vec<CascadeOutput>,CascadeVoiceError>{
        if !*self.accepting.lock().await{return Err(CascadeVoiceError{kind:CascadeErrorKind::Closed,message:"cascade input is stopped".into()});}
        if !pcm.len().is_multiple_of(2){return Err(CascadeVoiceError{kind:CascadeErrorKind::InvalidAudio,message:"PCM16 audio has an odd byte length".into()});}
        let down=resample_pcm16(pcm,OUTPUT_RATE,INPUT_RATE);
        self.user_audio.lock().await.extend_from_slice(&down);
        self.stats.lock().await.input_frames+=1;
        let samples:Vec<f32>=down.as_chunks::<2>().0.iter().map(|b|f32::from(i16::from_le_bytes(*b))/32768.0).collect();
        let events=self.detector.lock().await.feed(&samples).await.map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::Host,message:e})?;
        let mut output=Vec::new();
        for event in events {match event {
            CascadeTurnEvent::SpeechStarted{..}=>output.push(CascadeOutput::Control(json!({"type":"speech_started"}))),
            CascadeTurnEvent::SpeechProgress{..}=>output.push(CascadeOutput::Control(json!({"type":"speech_progress"}))),
            CascadeTurnEvent::SpeechPaused{..}=>output.push(CascadeOutput::Control(json!({"type":"speech_paused"}))),
            CascadeTurnEvent::TurnEnded{audio,..}=>{
                self.stats.lock().await.turns+=1;
                if audio.len() as f32 / (INPUT_RATE as f32) < BARGE_IN_SPEECH_S {continue;}
                let audio=std::mem::take(&mut *self.user_audio.lock().await);
                let text=self.speech.transcribe(&audio).await.map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::Speech,message:e})?;
                self.stats.lock().await.transcriptions+=1;
                let clean=text.trim();if clean.is_empty(){continue;}
                self.host.record("user",clean).await.map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::Host,message:e})?;
                let brain=self.brain.lock().await.clone();
                let mut reply=brain.reply(clean);
                let mut items=Vec::new();
                while let Some(item)=reply.next().await?{items.push(item);}
                self.stats.lock().await.replies+=1;
                output.extend(self.render_items(items).await?);
            }
        }}
        Ok(output)
    }
    async fn render_items(&self,items:Vec<ReplyItem>)->Result<Vec<CascadeOutput>,CascadeVoiceError>{
        let mut out=Vec::new();
        for item in items {match item {
            ReplyItem::Clause(Clause{text})=>{self.host.record("assistant",&text).await.map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::Host,message:e})?;let audio=self.speech.synthesize(&text).await.map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::Speech,message:e})?;for frame in audio.chunks(OUT_FRAME_SAMPLES*2){out.push(CascadeOutput::Audio(frame.to_vec()));}},
            ReplyItem::Delegated(Delegated{id,text,ack})=>{if ack {let audio=self.speech.synthesize(ACK_PHRASES[0]).await.map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::Speech,message:e})?;out.push(CascadeOutput::Audio(audio));}out.push(CascadeOutput::Control(json!({"type":"delegated","id":id,"text":text,"ack":ack})));}
        }} Ok(out)
    }
    pub async fn announce(&self)->Result<Vec<CascadeOutput>,CascadeVoiceError>{let brain=self.brain.lock().await.clone();let mut reply=brain.announce();let mut clauses=Vec::new();while let Some(c)=reply.next().await?{clauses.push(c);}self.render_items(clauses).await}
    /// Serve one PCM16 websocket connection; text controls use JSON and binary messages carry 24 kHz mono PCM.
    pub async fn attach_client<S>(&self,mut socket:WebSocketStream<S>)->Result<(),CascadeVoiceError>
    where S:tokio::io::AsyncRead+tokio::io::AsyncWrite+Unpin+Send+'static {
        while let Some(message)=socket.next().await {let message=message.map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::Host,message:e.to_string()})?;
            let outputs=match message {Message::Binary(bytes)=>self.feed_pcm24(&bytes).await?,Message::Text(text)=>{let v:Value=serde_json::from_str(&text).map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::InvalidAudio,message:e.to_string()})?;match v.get("type").and_then(Value::as_str){Some("stop_input")=>{self.stop_input().await;vec![CascadeOutput::Control(json!({"type":"input_stopped"}))]},Some("ping")=>vec![CascadeOutput::Control(json!({"type":"pong"}))],_=>continue}},Message::Close(_)=>break,_=>continue};
            for output in outputs {match output {CascadeOutput::Audio(bytes)=>socket.send(Message::Binary(bytes.into())).await.map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::Host,message:e.to_string()})?,CascadeOutput::Control(value)=>socket.send(Message::Text(value.to_string().into())).await.map_err(|e|CascadeVoiceError{kind:CascadeErrorKind::Host,message:e.to_string()})?}}
        } Ok(())
    }
    pub async fn stats(&self)->CascadeStats{self.stats.lock().await.clone()}
    pub fn elapsed_s(&self)->f64{self.started.elapsed().as_secs_f64()}
}
#[derive(Clone,Debug,PartialEq)] pub enum CascadeOutput { Audio(Vec<u8>), Control(Value) }

fn resample_pcm16(input:&[u8],from:u32,to:u32)->Vec<u8>{
    if from==to{return input.to_vec();}let samples:Vec<i16>=input.as_chunks::<2>().0.iter().filter_map(|b|Some(i16::from_le_bytes([*b.first()?,*b.get(1)?]))).collect();if samples.len()<2{return input.to_vec();}
    let n=(samples.len() as u64*to as u64/from as u64) as usize;let mut out=Vec::with_capacity(n*2);
    for i in 0..n{let pos=i as f64*from as f64/to as f64;let lo=(pos.floor() as usize).min(samples.len()-1);let hi=(lo+1).min(samples.len()-1);let frac=(pos-lo as f64) as f32;let v=(samples[lo] as f32*(1.0-frac)+samples[hi] as f32*frac).round().clamp(i16::MIN as f32,i16::MAX as f32) as i16;out.extend_from_slice(&v.to_le_bytes());}out
}

#[cfg(test)] mod tests { use super::*; #[test] fn resampler_converts_mono_pcm16(){let a=[0i16,1000,2000,3000].into_iter().flat_map(i16::to_le_bytes).collect::<Vec<_>>();let b=resample_pcm16(&a,24_000,16_000);assert_eq!(b.len(),4);assert_eq!(i16::from_le_bytes([b[0],b[1]]),0);assert_eq!(i16::from_le_bytes([b[2],b[3]]),1500);} }
