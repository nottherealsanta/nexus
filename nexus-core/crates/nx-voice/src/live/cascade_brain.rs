//! Cascade's remote OpenAI-compatible conversation engine.
//!
//! The audio adapter consumes clauses and delegates from this module; Manager itself is deliberately not a
//! dependency of nx-voice. Manager requests are dispatched through the injected callback.

use crate::live::cascade_prompt::{self, STARTED_NOTE, SYSTEM_PROMPT};
use nx_base::json::dumps;
use nx_config::config::{CASCADE_BACKEND_DEFAULT, CASCADE_EXTRA_BODY_DEFAULT, CASCADE_MODEL_DEFAULT,
    CASCADE_REASONING_EFFORT_DEFAULT, CASCADE_URL_DEFAULT};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::{HashMap, VecDeque}, sync::{Arc, LazyLock}, time::{Duration, Instant}};

pub const RESULT_TEXT_LIMIT: usize = 2000;
pub const DEDUPE_WINDOW_S: f64 = 120.0;
pub const DEDUPE_RATIO: f64 = 0.8;
pub const INLINE_RESULT_DELAY_S: f64 = 4.0;
pub const MAX_ANNOUNCE_ATTEMPTS: u8 = 2;
pub const ANNOUNCE_SPEECH_THRESHOLD: f32 = 0.5;
pub const CTX_BUDGET_TOKENS: usize = 16_384;
pub const PREFILL_WAIT_CEILING_S: f64 = 1.5;
pub const WARM_TIMEOUT_S: f64 = 10.0;
pub const WARM_PLACEHOLDER: &str = "__nexus_cascade_warm_placeholder__";

static MECHANISM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b(?:delegat(?:e|es|ed|ing)|manager|tools?|functions?)\b|\b(?:can['’]?t|cannot|can\s+not|unable\s+to)\s+(?:search|browse|access)\b|\b(?:search|browse)(?:ing)?\s+the\s+web\s+directly\b"
).expect("constant mechanism regex"));
static REFUSAL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)(?:(?:don['’]?t|do\s+not|doesn['’]?t|does\s+not)\s+have\s+(?:any\s+)?(?:access|way|ability|info|information|visibility)|(?:can['’]?t|cannot|can\s+not|unable\s+to)\s+(?:see|access|view|read|check|reach)|no\s+access(?:\s+to)?).{0,80}?\b(?:computer|projects?|sessions?|files?|system|machine)\b|\b(?:computer|projects?|sessions?|files?|system|machine)\b.{0,80}?(?:(?:don['’]?t|do\s+not|doesn['’]?t|does\s+not)\s+have\s+(?:any\s+)?(?:access|way|ability|info|information|visibility)|(?:can['’]?t|cannot|can\s+not|unable\s+to)\s+(?:see|access|view|read|check|reach)|no\s+access(?:\s+to)?)"
).expect("constant refusal regex"));
static WORD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9]+(?:['’][A-Za-z]+)?").expect("constant word regex"));

#[derive(Clone, Debug, PartialEq)]
pub struct LlmConfig {
    pub url: String, pub model: String, pub backend: String, pub reasoning_effort: String,
    pub extra_body: Value, pub timeout_s: f64, pub max_tokens: u32, pub temperature: f32,
    pub top_p: f32, pub top_k: u32, pub min_p: f32, pub presence_penalty: f32,
    pub enable_thinking: bool, pub cache_prompt: bool,
}
impl Default for LlmConfig {
    fn default() -> Self { Self { url: CASCADE_URL_DEFAULT.into(), model: CASCADE_MODEL_DEFAULT.into(),
        backend: CASCADE_BACKEND_DEFAULT.into(), reasoning_effort: CASCADE_REASONING_EFFORT_DEFAULT.into(),
        extra_body: CASCADE_EXTRA_BODY_DEFAULT.clone(), timeout_s: 30.0, max_tokens: 400,
        temperature: 1.0, top_p: 0.95, top_k: 20, min_p: 0.0, presence_penalty: 1.5,
        enable_thinking: false, cache_prompt: true } }
}
impl LlmConfig {
    pub fn from_settings(settings: &Value) -> Self {
        let mut c = Self::default();
        let s = settings.get("cascade_url").and_then(Value::as_str).filter(|v| !v.is_empty()); if let Some(v)=s { c.url=v.into(); }
        if let Some(v)=settings.get("cascade_model").and_then(Value::as_str).filter(|v| !v.is_empty()) { c.model=v.into(); }
        if let Some(v)=settings.get("cascade_backend").and_then(Value::as_str).filter(|v| !v.is_empty()) { c.backend=v.into(); }
        if let Some(v)=settings.get("cascade_reasoning_effort").and_then(Value::as_str) { c.reasoning_effort=v.into(); }
        if settings.get("cascade_extra_body").is_some_and(Value::is_object) { c.extra_body=settings["cascade_extra_body"].clone(); }
        c
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CascadeError { pub code: String, pub message: String }
impl CascadeError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self { Self { code: code.into(), message: message.into() } }
    fn network(e: impl std::fmt::Display) -> Self { Self::new("cascade_llm_error", e.to_string()) }
}
impl std::fmt::Display for CascadeError { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.message) } }
impl std::error::Error for CascadeError {}

#[derive(Clone, Debug, Eq, PartialEq)] pub struct Clause { pub text: String }
#[derive(Clone, Debug, Eq, PartialEq)] pub struct Delegated { pub id: String, pub text: String, pub ack: bool }
#[derive(Clone, Debug, Eq, PartialEq)] pub enum ReplyItem { Clause(Clause), Delegated(Delegated) }
#[derive(Clone, Debug)] struct Pending { id: String, request: String, text: String, arrived: Instant, attempts: u8 }
#[derive(Clone, Debug)] struct Delegation { id: String, text: String, norm: String, created: Instant, result: Option<String> }

/// Stream splitter shared by live TTS consumers; decimal points and numeric commas do not split.
#[derive(Clone, Debug, Default)]
pub struct ClauseSplitter { buf: String, split_count: usize }
impl ClauseSplitter {
    pub fn feed(&mut self, text: &str) -> Vec<String> { self.buf.push_str(text); self.drain(false) }
    pub fn flush(&mut self) -> Vec<String> { self.drain(true) }
    fn drain(&mut self, flush: bool) -> Vec<String> {
        let mut out=Vec::new();
        loop {
            let chars: Vec<(usize,char)> = self.buf.char_indices().collect();
            let mut sentence=None; let mut comma=None;
            for (i,(byte,ch)) in chars.iter().enumerate() {
                let next=chars.get(i+1).map(|(_,c)| *c);
                if matches!(ch,'.'|'!'|'?') && next.is_some_and(char::is_whitespace) { sentence=Some(byte+ch.len_utf8()); break; }
                if *ch=='\n' { sentence=Some(byte+1); break; }
                if self.split_count==0 && comma.is_none() && *ch==',' && next.is_some_and(char::is_whitespace) && WORD_RE.find_iter(&self.buf[..*byte]).count()>=4 { comma=Some(byte+1); }
            }
            let boundary=match (sentence,comma) { (Some(a),Some(b))=>Some(a.min(b)), (a,None)=>a, (None,b)=>b };
            let Some(end)=boundary else { break; };
            if !self.buf.is_char_boundary(end) { break; }
            let piece=self.buf[..end].trim().to_owned(); let rest=self.buf[end..].trim_start().to_owned(); self.buf=rest;
            if !piece.is_empty() { out.push(piece); self.split_count+=1; }
        }
        if flush { let tail=self.buf.trim().to_owned(); self.buf.clear(); if !tail.is_empty(){out.push(tail);self.split_count+=1;} }
        out
    }
}

pub fn is_access_refusal(text: &str) -> bool { REFUSAL_RE.is_match(text) }
fn split_sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (i, (byte, ch)) in chars.iter().enumerate() {
        if matches!(ch, '.' | '!' | '?') {
            if let Some((next_byte, next)) = chars.get(i + 1) {
                if next.is_whitespace() {
                    out.push(&text[start..*byte + ch.len_utf8()]);
                    start = next_byte + next.len_utf8();
                }
            }
        } else if *ch == '\n' {
            out.push(&text[start..*byte]);
            start = byte + 1;
        }
    }
    if start < text.len() { out.push(&text[start..]); }
    out.into_iter().map(str::trim).filter(|s| !s.is_empty()).collect()
}
pub fn sanitize_assistant_text(text: &str) -> String {
    split_sentences(text).into_iter().filter(|s| !MECHANISM_RE.is_match(s)).collect::<Vec<_>>().join(" ")
}
fn normalize(text: &str) -> String { WORD_RE.find_iter(&text.to_lowercase()).map(|m|m.as_str()).collect::<Vec<_>>().join(" ") }
fn result_content(request:&str,text:&str)->String { format!("[Result for \"{request}\"]: {text}") }

/// Pure conversation state plus its explicitly injected remote LLM and Manager callback.
pub struct CascadeBrain {
    pub config: LlmConfig,
    client: reqwest::Client,
    delegate: Arc<dyn Fn(&str,&str) + Send + Sync>,
    messages: Vec<Value>, pending: HashMap<String,Delegation>, recent: Vec<Delegation>,
    announce: VecDeque<Pending>, next_id: u64, system_prompt: String, stream_active: bool,
    last_assistants: Vec<usize>, current_announcement: Option<Pending>,
    context_tokens: usize, pub last_prompt_n: Option<usize>, pub closed_before_token_count: u64,
}
impl CascadeBrain {
    pub fn new(config:LlmConfig, delegate:impl Fn(&str,&str)+Send+Sync+'static)->Result<Self,CascadeError>{ Self::with_prompt(config,delegate,SYSTEM_PROMPT,CTX_BUDGET_TOKENS,Vec::new()) }
    pub fn with_prompt(config:LlmConfig, delegate:impl Fn(&str,&str)+Send+Sync+'static, system_prompt:&str, context_tokens:usize, initial:Vec<Value>)->Result<Self,CascadeError>{
        let client=reqwest::Client::builder().timeout(Duration::from_secs_f64(config.timeout_s.max(0.1))).build().map_err(CascadeError::network)?;
        let mut messages=vec![json!({"role":"system","content":system_prompt})];
        for m in initial { messages.push(json!({"role":m.get("role").and_then(Value::as_str).unwrap_or("user"),"content":m.get("content").map(Value::to_string).unwrap_or_default()})); }
        Ok(Self{config,client,delegate:Arc::new(delegate),messages,pending:HashMap::new(),recent:Vec::new(),announce:VecDeque::new(),next_id:0,system_prompt:system_prompt.into(),stream_active:false,last_assistants:Vec::new(),current_announcement:None,context_tokens:context_tokens.max(1024),last_prompt_n:None,closed_before_token_count:0})
    }
    pub fn messages(&self)->&[Value]{&self.messages}
    pub fn pending(&self)->Vec<String>{let mut p:Vec<_>=self.pending.keys().cloned().collect();p.sort_by_key(|s|s.trim_start_matches('d').parse::<u64>().unwrap_or(u64::MAX));p}
    pub fn should_announce(&self,user_speech_prob:f32,bot_speaking:bool)->bool{!self.announce.is_empty()&&!bot_speaking&&!self.stream_active&&user_speech_prob<ANNOUNCE_SPEECH_THRESHOLD}
    pub fn add_result(&mut self,id:&str,text:&str){
        let Some(mut rec)=self.pending.remove(id) else{return};
        let body: String=text.chars().take(RESULT_TEXT_LIMIT).collect(); rec.result=Some(body.clone());
        self.messages.push(json!({"role":"user","content":result_content(&rec.text,&body)}));
        self.announce.push_back(Pending{id:rec.id.clone(),request:rec.text.clone(),text:body,arrived:Instant::now(),attempts:0});
        self.recent.push(rec);
    }
    pub fn spoken(&mut self,text:&str,interrupted:bool){
        let spoken=sanitize_assistant_text(text);
        if let Some(item)=self.current_announcement.take(){ if let Some(i)=self.last_assistants.last().copied()&& let Some(m)=self.messages.get_mut(i){m["content"]=json!(spoken);} if spoken.is_empty() && item.attempts<MAX_ANNOUNCE_ATTEMPTS {self.announce.push_front(item);} return; }
        if let Some(i)=self.last_assistants.last().copied()&& let Some(m)=self.messages.get_mut(i){m["content"]=json!(spoken);}
        if interrupted { self.last_assistants.clear(); }
    }
    pub fn retract_last_turn(&mut self){ while self.messages.len()>1 && self.messages.last().and_then(|v|v.get("role")).and_then(Value::as_str)!=Some("assistant") {self.messages.pop();} if self.messages.last().and_then(|v|v.get("role")).and_then(Value::as_str)==Some("assistant"){self.messages.pop();} }
    pub async fn warm(&self)->Result<(),CascadeError>{
        if self.config.backend!="mlx" { return Ok(()); }
        let body=json!({"model":self.config.model,"messages":[{"role":"system","content":self.system_prompt},{"role":"user","content":WARM_PLACEHOLDER}],"tools":cascade_prompt::tools(),"tool_choice":"auto","max_tokens":1,"stream":false});
        let _=self.client.post(format!("{}/chat/completions",self.config.url.trim_end_matches('/'))).body(dumps(&body)).header("content-type","application/json").timeout(Duration::from_secs_f64(WARM_TIMEOUT_S)).send().await;
        Ok(())
    }
    /// Resolve one user turn. The returned items preserve clause/delegation ordering from the model stream.
    pub async fn reply(&mut self,user_text:&str)->Result<Vec<ReplyItem>,CascadeError>{
        self.messages.push(json!({"role":"user","content":user_text})); self.stream_active=true;
        let result=self.run_completion(true,"auto").await;
        self.stream_active=false;
        let (text,calls)=result?;
        let cleaned=sanitize_assistant_text(&text);
        let assistant_index=self.messages.len();
        let mut valid=Vec::new();
        for (name,args) in calls { if name=="delegate" {let text=args.get("text").and_then(Value::as_str).unwrap_or("").trim(); if !text.is_empty(){valid.push(text.to_owned());}} }
        let mut result_items=Vec::new();
        let mut assistant=json!({"role":"assistant","content":cleaned});
        if !valid.is_empty(){
            let duplicate=self.find_duplicate(&valid[0]);
            if let Some(old)=duplicate {
                if old.result.is_some(){self.messages.push(assistant);self.messages.push(json!({"role":"user","content":format!("{} (already retrieved moments ago; answer the user directly from this result and do not call the helper again.)",result_content(&valid[0],old.result.as_deref().unwrap_or("")))}));return self.reply_retry().await;}
                if cleaned.is_empty(){return Ok(Vec::new());}
            }
            let mut calls_json=Vec::new();
            for request in valid {
                self.next_id+=1; let id=format!("d{}",self.next_id);
                calls_json.push(json!({"id":id,"type":"function","function":{"name":"delegate","arguments":nx_base::json::dumps_string(&json!({"text":request}))}}));
                self.pending.insert(id.clone(),Delegation{id:id.clone(),text:request.clone(),norm:normalize(&request),created:Instant::now(),result:None});
                self.recent.push(self.pending[&id].clone());
                result_items.push(ReplyItem::Delegated(Delegated{id,text:request,ack:cleaned.is_empty()}));
            }
            assistant["tool_calls"]=json!(calls_json);
            self.messages.push(assistant);
            for item in &result_items {if let ReplyItem::Delegated(d)=item {self.messages.push(json!({"role":"tool","tool_call_id":d.id,"content":STARTED_NOTE}));(self.delegate)(&d.id,&d.text);}}
            if !cleaned.is_empty(){result_items.insert(0,ReplyItem::Clause(Clause{text:cleaned}));}
            Ok(result_items)
        }else{
            if !cleaned.is_empty(){self.messages.push(assistant);result_items.extend(ClauseSplitter::default().feed(&cleaned).into_iter().map(|text|ReplyItem::Clause(Clause{text})));}
            let _=assistant_index;
            Ok(result_items)
        }
    }
    async fn reply_retry(&mut self)->Result<Vec<ReplyItem>,CascadeError>{let (text,_)=self.run_completion(false,"auto").await?;let clean=sanitize_assistant_text(&text);if clean.is_empty(){Ok(Vec::new())}else{self.messages.push(json!({"role":"assistant","content":clean}));Ok(vec![ReplyItem::Clause(Clause{text:clean})])}}
    async fn run_completion(&mut self,allow_tools:bool,choice:&str)->Result<(String,Vec<(String,Value)>),CascadeError>{
        let mut body=json!({"model":self.config.model,"messages":self.messages,"tools":cascade_prompt::tools(),"tool_choice":choice,"temperature":self.config.temperature,"top_p":self.config.top_p,"top_k":self.config.top_k,"min_p":self.config.min_p,"presence_penalty":self.config.presence_penalty,"max_tokens":self.config.max_tokens,"stream":true});
        if self.config.backend=="mlx" && !self.config.reasoning_effort.is_empty(){body["reasoning_effort"]=json!(self.config.reasoning_effort);}
        if self.config.backend!="mlx" {body["cache_prompt"]=json!(self.config.cache_prompt);body["chat_template_kwargs"]=json!({"enable_thinking":self.config.enable_thinking});}
        if let Some(extra)=self.config.extra_body.as_object(){for(k,v)in extra{body[k]=v.clone();}}
        let bytes=dumps(&body);
        let response=self.client.post(format!("{}/chat/completions",self.config.url.trim_end_matches('/'))).header("content-type","application/json").body(bytes).send().await.map_err(CascadeError::network)?;
        if !response.status().is_success(){return Err(CascadeError::new("cascade_llm_error",format!("cascade LLM returned HTTP {}",response.status())));}
        use futures::TryStreamExt;
        let mut stream=response.bytes_stream(); let mut buf=String::new(); let mut text=String::new(); let mut calls:HashMap<usize,(String,String)>=HashMap::new();
        while let Some(chunk)=stream.try_next().await.map_err(CascadeError::network)? {buf.push_str(&String::from_utf8_lossy(&chunk)); while let Some(pos)=buf.find('\n'){let line=buf[..pos].trim_end_matches('\r').to_owned();buf.drain(..=pos);if let Some(data)=line.strip_prefix("data: "){if data=="[DONE]"{continue;}let v:Value=serde_json::from_str(data).map_err(CascadeError::network)?;if let Some(d)=v.pointer("/choices/0/delta"){if let Some(s)=d.get("content").and_then(Value::as_str){text.push_str(s);}if let Some(list)=d.get("tool_calls").and_then(Value::as_array){for t in list{let i=t.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;let entry=calls.entry(i).or_default();if let Some(n)=t.pointer("/function/name").and_then(Value::as_str){entry.0.push_str(n);}if let Some(a)=t.pointer("/function/arguments").and_then(Value::as_str){entry.1.push_str(a);}}}}}}}
        if !allow_tools {calls.clear();}
        let calls=calls.into_values().map(|(n,a)|{let val=serde_json::from_str(&a).unwrap_or(Value::Null);(n,val)}).collect();
        Ok((text,calls))
    }
    fn find_duplicate(&mut self,text:&str)->Option<Delegation>{
        let now=Instant::now();self.recent.retain(|r|now.duration_since(r.created).as_secs_f64()<=DEDUPE_WINDOW_S);let norm=normalize(text);if norm.is_empty(){return None;}
        self.recent.iter().find(|r|r.norm==norm || similarity(&norm,&r.norm)>=DEDUPE_RATIO).cloned()
    }
    /// Speak the oldest queued completed result. Model failures are returned rather than hidden.
    pub async fn announce(&mut self)->Result<Vec<Clause>,CascadeError>{
        let Some(item)=self.announce.pop_front() else{return Ok(Vec::new())};self.current_announcement=Some(item);
        let body=result_content(self.current_announcement.as_ref().map(|x|x.request.as_str()).unwrap_or(""),self.current_announcement.as_ref().map(|x|x.text.as_str()).unwrap_or(""));
        self.messages.push(json!({"role":"user","content":body}));let (text,_)=self.run_completion(false,"auto").await?;let clean=sanitize_assistant_text(&text);
        if clean.is_empty(){return Ok(Vec::new());}self.messages.push(json!({"role":"assistant","content":clean.clone()}));self.last_assistants=vec![self.messages.len()-1];
        Ok(ClauseSplitter::default().feed(&clean).into_iter().map(|text|Clause{text}).collect())
    }
}

fn similarity(a:&str,b:&str)->f64 { if a==b{return 1.0;} if a.is_empty()||b.is_empty(){return 0.0;} let ac:Vec<char>=a.chars().collect();let bc:Vec<char>=b.chars().collect();let mut prev=vec![0usize;bc.len()+1];for x in &ac{let mut cur=vec![0;bc.len()+1];for(j,y)in bc.iter().enumerate(){cur[j+1]=if x==y{prev[j]+1}else{cur[j].max(prev[j+1])};}prev=cur;}2.0*prev[bc.len()] as f64/(ac.len()+bc.len()) as f64 }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn clause_splitting_keeps_decimals_and_comma_policy(){let mut s=ClauseSplitter::default();assert_eq!(s.feed("It's 3.14 and 1,000 dollars, which seems quite fair, actually. Next."),vec!["It's 3.14 and 1,000 dollars,".to_owned(),"which seems quite fair, actually.".to_owned()]);}
    #[test] fn mechanism_talk_is_removed(){assert_eq!(sanitize_assistant_text("I'll delegate that. The answer is 42."),"The answer is 42.");}
    #[test] fn refusal_pattern_matches_computer_denial(){assert!(is_access_refusal("I cannot access your computer."));}
}
