//! Speech to text, text to speech and the voice models (`server.py`) over `nx-voice`.

use std::path::Path;
use std::sync::{Arc, PoisonError};

use bytes::Bytes;
use futures::StreamExt;
use nx_store::Store;
use nx_types::{CoreError, EventSink, Part, Publish};
use nx_voice::audio::{MAX_WAV_BYTES, parse_wav};
use nx_voice::manager::VoiceManager;
use nx_voice::model::VoiceError;
use nx_voice::speech::{AnswerMessage, AnswerPart, AnswerStore, SpeechError, SpeechFrames, Turn, final_answer};
use serde_json::{Map, Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, response, stream_response};
use crate::voice::{configured_repo, interpreter};

use super::config::config_values;
use super::session;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn coded(status: u16, code: &str, message: &str) -> HttpResponse {
    HttpResponse::json(status, &json!({"error": message, "code": code}))
}

fn voice_error(error: VoiceError) -> HttpResponse {
    let status = if matches!(error.code.as_str(), "voice_busy" | "voice_model_not_cached") { 409 } else { 422 };
    coded(status, &error.code, &error.message)
}

fn tts_model(values: &Value) -> String {
    values["speech"]["tts_model"].as_str().unwrap_or(nx_voice::status::TTS_REPO).to_owned()
}

fn tts_voice(values: &Value) -> String {
    values["speech"]["voice"].as_str().unwrap_or("default").to_owned()
}

async fn model_status() -> Result<Value, CoreError> {
    let tts = tts_model(&config_values()?);
    tokio::task::spawn_blocking(move || nx_voice::status::status(&interpreter(), &configured_repo(), &tts))
        .await
        .map_err(super::fs::join)
}

fn downloading(voice: &VoiceManager) -> bool {
    voice.download_status()["state"] == "downloading"
}

fn set(entry: &mut Value, state: &str, error: Value) {
    if let Some(entry) = entry.as_object_mut() {
        entry.insert("state".into(), state.into());
        entry.insert("error".into(), error);
    }
}

pub fn status(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let mut result = model_status().await?;
        let voice = app.voice();
        if downloading(voice) {
            set(&mut result["stt"], "downloading", Value::Null);
        } else if let Some(error) = voice.error() {
            set(&mut result["stt"], "error", error.into());
        } else if voice.loaded() && result["stt"]["state"] != "unsupported" {
            set(&mut result["stt"], "loaded", Value::Null);
        }
        let job = app.tts_job.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if job.running {
            set(&mut result["tts"], "downloading", Value::Null);
        } else if let Some(error) = job.error.filter(|_| result["tts"]["state"] == "absent") {
            set(&mut result["tts"], "error", error.into());
        }
        Ok(HttpResponse::json(200, &result))
    })
}

pub fn transcribe(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let too_long = || coded(413, "voice_too_long", "audio exceeds the 60 minute limit");
        let raw = match ctx.raw_body(MAX_WAV_BYTES, "audio exceeds the 60 minute limit").await {
            Ok(raw) => raw.to_vec(),
            Err(_) => return Ok(too_long()),
        };
        let partial = partial(&ctx.query)?;
        let voice = app.voice().clone();
        transcribe_raw(raw, partial, move |wav, partial| {
            let voice = voice.clone();
            async move { voice.transcribe(wav, partial).await }
        })
        .await
    })
}

async fn transcribe_raw<F, Fut>(raw: Vec<u8>, partial: bool, mut voice: F) -> Result<HttpResponse, CoreError>
where
    F: FnMut(Vec<u8>, bool) -> Fut,
    Fut: std::future::Future<Output = Result<nx_voice::model::TranscribeResult, VoiceError>>,
{
    if raw.starts_with(b"OggS") {
        if partial {
            return Ok(coded(400, "voice_bad_audio", "partial is not supported for Ogg audio"));
        }
        let decoded = match tokio::task::spawn_blocking(move || {
            nx_voice::ogg::parse_ogg_opus(&raw, nx_voice::ogg::MAX_OGG_SECONDS)
        })
        .await
        {
            Ok(Ok(info)) => info,
            Ok(Err(error)) => {
                tracing::warn!("voice note refused: {}", error.message);
                let status = if error.code == "voice_too_long" { 413 } else { 400 };
                return Ok(coded(status, error.code, error.message));
            }
            Err(_) => return Ok(coded(500, "voice_failed", "Audio decoding failed")),
        };
        return match nx_voice::ogg::transcribe_pieces(&decoded.pcm, |wav| voice(wav, false)).await {
            Ok(text) => Ok(HttpResponse::json(200, &json!({"text": text}))),
            Err(error) => Ok(voice_error(error)),
        };
    }
    if let Err(error) = parse_wav(&raw, 3600.0) {
        let status = if error.code == "voice_too_long" { 413 } else { 400 };
        return Ok(coded(status, error.code, error.message));
    }
    match voice(raw, partial).await {
        Ok(result) => Ok(HttpResponse::json(200, &json!({"text": result.text}))),
        Err(error) => Ok(voice_error(error)),
    }
}

fn partial(query: &crate::http::Query) -> Result<bool, CoreError> {
    match query.get("partial") {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => Err(CoreError::Invalid("partial must be 0 or 1".into())),
    }
}

pub fn stt_prepare(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        match app.voice().prepare().await {
            Ok(()) => Ok(HttpResponse::json(200, &json!({"state": "loaded"}))),
            Err(error) => Ok(voice_error(error)),
        }
    })
}

fn progress(app: &App, data: Value) {
    if let Err(error) = app.runtime.bus.publish("voice.progress", data, Publish::default()) {
        tracing::warn!("publishing voice.progress failed: {}", error.message());
    }
}

pub fn stt_download(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let bus = app.runtime.bus.clone();
        let publish = Arc::new(move |data: Value| {
            if let Err(error) = bus.publish("voice.progress", data, Publish::default()) {
                tracing::warn!("publishing voice.progress failed: {}", error.message());
            }
        });
        match app.voice().start_download(publish) {
            Ok(state) => Ok(HttpResponse::json(202, &state)),
            Err(error) => Ok(voice_error(error)),
        }
    })
}

pub fn tts_download(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let downloading = || Ok(HttpResponse::json(202, &json!({"state": "downloading"})));
        let repo = tts_model(&config_values()?);
        {
            let mut job = app.tts_job.lock().unwrap_or_else(PoisonError::into_inner);
            if job.running {
                return downloading();
            }
            job.running = true;
        }
        let task = app.clone();
        tokio::spawn(async move {
            let app = task;
            progress(&app, json!({"target": "tts", "state": "downloading", "repo": repo}));
            let (name, revision, files) = nx_voice::status::tts_download(&repo);
            let endpoint = std::env::var("HF_ENDPOINT").unwrap_or_else(|_| "https://huggingface.co".into());
            let cache = nx_voice::hf_cache::cache_dir();
            let result = tokio::select! {
                result = nx_voice::download::download_tts(&endpoint, &name, &revision, files, Path::new(&cache)) => result,
                () = app.shutdown.cancelled() => return,
            };
            let error = result.err().map(|error| error.message.chars().take(300).collect::<String>());
            {
                let mut job = app.tts_job.lock().unwrap_or_else(PoisonError::into_inner);
                job.running = false;
                job.error = error.clone();
            }
            match error {
                None => progress(&app, json!({"target": "tts", "state": "ready", "repo": repo})),
                Some(error) => progress(&app, json!({"target": "tts", "state": "error", "repo": repo, "error": error})),
            }
        });
        downloading()
    })
}

pub fn remove(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let target = ctx.param("target").to_owned();
        if target != "stt" && target != "tts" {
            return Err(CoreError::NotFound(format!("no voice model {target}")));
        }
        let fetching = app.tts_job.lock().unwrap_or_else(PoisonError::into_inner).running;
        if downloading(app.voice()) || (target == "tts" && fetching) {
            return Err(CoreError::Busy("a download is running".into()));
        }
        let repo = if target == "tts" {
            if app.speech().busy() {
                return Err(CoreError::Busy("speech is playing".into()));
            }
            app.speech().unload();
            tts_model(&config_values()?)
        } else {
            app.voice().unload().await;
            configured_repo()
        };
        let freed = nx_voice::download::remove(&repo).await.map_err(|error| CoreError::Invalid(error.message))?;
        let mut body = Map::new();
        body.insert("repo".into(), repo.into());
        body.insert("freed".into(), freed.into());
        if let Some(entry) = model_status().await?[&target].as_object() {
            body.extend(entry.clone());
        }
        Ok(HttpResponse::json(200, &Value::Object(body)))
    })
}

struct Answers<'a>(&'a Store);

impl AnswerStore for Answers<'_> {
    type Error = nx_store::Error;

    fn turns_for_session(&self, session_id: &str) -> Result<Vec<Turn>, Self::Error> {
        Ok(self
            .0
            .peek(|db| db.turns_for_session(session_id))?
            .iter()
            .map(|turn| Turn {
                status: turn["status"].as_str().unwrap_or_default().to_owned(),
                start_seq: turn["start_seq"].as_i64(),
            })
            .collect())
    }

    fn messages_after_seq(&self, session_id: &str, seq: i64) -> Result<Vec<AnswerMessage>, Self::Error> {
        Ok(self
            .0
            .peek(|db| db.messages_after_seq(session_id, seq))?
            .into_iter()
            .map(|stored| AnswerMessage {
                role: stored.message.role.as_str().to_owned(),
                parts: stored
                    .message
                    .parts
                    .into_iter()
                    .map(|part| match part {
                        Part::Text(text) => AnswerPart::Text(text.text),
                        Part::ToolCall(_) => AnswerPart::ToolCall,
                        _ => AnswerPart::Other,
                    })
                    .collect(),
            })
            .collect())
    }
}

fn speech_error(error: &SpeechError) -> HttpResponse {
    let status = match error.code.as_str() {
        "speech_busy" | "speech_turn_active" => 409,
        "speech_no_answer" => 404,
        _ => 422,
    };
    coded(status, &error.code, &error.message)
}

fn wav(frames: SpeechFrames, headers: Vec<(&str, String)>) -> HttpResponse {
    let body = futures::stream::unfold(frames, |mut frames| async move {
        frames.next().await.map(|frame| (Ok(Bytes::from(frame)), frames))
    });
    stream_response(200, body.boxed(), Some("audio/wav"), headers)
}

pub fn speak(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let preview = body.get("preview") == Some(&Value::Bool(true));
        let session_id = body.get("session_id").map(|id| id.as_str().map_or_else(|| id.to_string(), str::to_owned));
        let manager_text = !preview && !body.contains_key("session_id") && body.contains_key("text");
        let text = if preview {
            Ok(nx_voice::voices::preview_sentence().to_owned())
        } else if manager_text {
            let stream_id = super::manager::view_text(&body, "stream_id", false)?.unwrap_or("").to_owned();
            let manager = crate::manager::service(&app.runtime)?;
            manager.require_holder(&stream_id).map_err(|error| CoreError::Forbidden(error.0))?;
            let raw = match body.get("text") {
                Some(Value::String(text)) => text,
                _ => return Err(CoreError::Invalid("text must be a non-empty string".into())),
            };
            if nx_base::compat::py_strip(raw).is_empty() {
                return Err(CoreError::Invalid("text must be a non-empty string".into()));
            }
            let cleaned = nx_manager::redact::redact(raw);
            let cleaned = nx_base::compat::py_strip(&cleaned).to_owned();
            let count = cleaned.chars().count();
            if count > 1200 {
                return Ok(HttpResponse::json(
                    422,
                    &json!({"error": format!("text is {count} characters; the limit is 1200"),
                            "code": "speech_text_too_long"}),
                ));
            }
            for _ in 0..200 {
                if !app.speech().busy() {
                    break;
                }
                manager.require_holder(&stream_id).map_err(|error| CoreError::Forbidden(error.0))?;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Ok(cleaned)
        } else {
            let session_id = session_id.unwrap_or_default();
            session(&app, &session_id)?;
            final_answer(&Answers(&app.runtime.store), &session_id)
        };
        let values = config_values()?;
        let frames = match text {
            Ok(text) => app.speech().speak(&text, Some(&tts_model(&values)), Some(&tts_voice(&values))).await,
            Err(error) => Err(error),
        };
        match frames {
            Ok(frames) => Ok(wav(frames, vec![("cache-control", "no-store".into())])),
            Err(error) => Ok(speech_error(&error)),
        }
    })
}

pub fn speak_stop(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { Ok(HttpResponse::json(200, &json!({"stopped": app.speech().stop().await}))) })
}

/// The spoken acknowledgement of a wake word; 204 when there is none or speech cannot run.
pub(super) async fn acknowledge(app: &App) -> Result<HttpResponse, CoreError> {
    let nothing = || Ok(response(204, Vec::new(), None, Vec::new()));
    let values = config_values()?;
    let phrases: Vec<String> = values["wake"]["acknowledgements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if phrases.is_empty() {
        return nothing();
    }
    let Some(phrase) = app.wake.pick_acknowledgement(&phrases)? else { return nothing() };
    let spoken = app.speech().speak(&phrase, Some(&tts_model(&values)), Some(&tts_voice(&values))).await;
    let Ok(frames) = spoken else { return nothing() };
    let ascii = phrase.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { '?' }).collect();
    Ok(wav(frames, vec![("cache-control", "no-store".into()), ("x-nexus-ack-text", ascii)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nx_voice::model::TranscribeResult;

    fn text(response: &HttpResponse) -> Value {
        serde_json::from_slice(response.body_bytes().expect("body")).expect("json")
    }

    #[tokio::test]
    async fn route_accepts_ogg_voice_notes_and_leaves_wav_unchanged() {
        let ogg = include_bytes!("../../tests/fixtures/voice_note.ogg").to_vec();
        let calls = Arc::new(std::sync::Mutex::new(Vec::<(Vec<u8>, bool)>::new()));
        let seen = Arc::clone(&calls);
        let response = transcribe_raw(ogg, false, move |wav, partial| {
            let seen = Arc::clone(&seen);
            async move {
                let info = parse_wav(&wav, 3600.0).map_err(|error| VoiceError::new(error.code, error.message))?;
                assert_eq!((info.sample_rate, info.channels), (16_000, 1));
                assert!(info.duration_s > 0.45 && info.duration_s < 0.55, "{}", info.duration_s);
                seen.lock().expect("lock").push((wav, partial));
                Ok(TranscribeResult {
                    text: "hello".into(),
                    duration_s: info.duration_s,
                    elapsed_s: 0.0,
                    language: String::new(),
                })
            }
        })
        .await
        .expect("route");
        assert_eq!(response.status, 200);
        assert_eq!(text(&response)["text"], "hello");
        {
            let calls = calls.lock().expect("lock");
            assert_eq!(calls.len(), 1);
            assert!(!calls[0].1);
            assert!(calls[0].0.starts_with(b"RIFF"));
        }

        let wav = nx_voice::audio::silence(0.5).expect("wav");
        let calls = Arc::new(std::sync::Mutex::new(Vec::<(Vec<u8>, bool)>::new()));
        let seen = Arc::clone(&calls);
        let response = transcribe_raw(wav.clone(), true, move |received, partial| {
            let seen = Arc::clone(&seen);
            async move {
                let duration_s = parse_wav(&received, 3600.0).expect("wav").duration_s;
                seen.lock().expect("lock").push((received, partial));
                Ok(TranscribeResult { text: "world".into(), duration_s, elapsed_s: 0.5, language: String::new() })
            }
        })
        .await
        .expect("route");
        assert_eq!(response.status, 200);
        assert_eq!(text(&response)["text"], "world");
        let calls = calls.lock().expect("lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, wav);
        assert!(calls[0].1);
    }

    #[tokio::test]
    async fn route_rejects_bad_or_partial_ogg_without_calling_voice() {
        let never = |_: Vec<u8>, _: bool| async { panic!("voice must not run") };
        let ogg = include_bytes!("../../tests/fixtures/voice_note.ogg").to_vec();
        let partial = transcribe_raw(ogg.clone(), true, never).await.expect("route");
        assert_eq!(partial.status, 400);
        assert_eq!(text(&partial)["code"], "voice_bad_audio");

        let mut truncated = ogg;
        truncated.truncate(truncated.len() - 20);
        let bad = transcribe_raw(truncated, false, never).await.expect("route");
        assert_eq!(bad.status, 400);
        assert_eq!(text(&bad)["code"], "voice_bad_audio");

        let garbage = transcribe_raw(b"OggS nope".to_vec(), false, never).await.expect("route");
        assert_eq!(garbage.status, 400);
        assert_eq!(text(&garbage)["code"], "voice_bad_audio");
    }

    #[tokio::test]
    async fn route_voice_error_from_second_piece_fails_whole_request() {
        let ogg = include_bytes!("../../tests/fixtures/voice_note.ogg").to_vec();
        let response = transcribe_raw(ogg, false, |_, _| async {
            Err(VoiceError::new("voice_failed", "Voice transcription failed"))
        })
        .await
        .expect("route");
        assert_eq!(response.status, 422);
        assert_eq!(text(&response)["code"], "voice_failed");
    }
}
