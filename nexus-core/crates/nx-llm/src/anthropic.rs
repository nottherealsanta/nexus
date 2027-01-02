//! Native Anthropic Messages with Nexus-owned context, tools and streaming (`llmhub/anthropic.py`).

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;

use flate2::{Compression, GzBuilder};
use nx_base::json::{PyOptions, py_dumps};
use nx_types::{
    DirectOptions, Event, EventStream, Message, Part, Phase, Provider, ProviderError, Reasoning, Request, Role, Stop,
    Text, TokenTaskBudget, ToolCall, ToolSpec, Usage,
};
use serde_json::{Map, Value, json};

use crate::anthropic_policy::{image_limit, thinking_policy};
use crate::anthropic_schema::{normalize_tool_schema, strict_schema_cost};
use crate::auth::HeaderSource;
use crate::http::*;
use crate::image_prep::{IMAGE_DIMENSION_LIMIT, MANY_IMAGE_DIMENSION_LIMIT, prepare_claude_image, prepare_wire_image};
use crate::util::*;

pub const REQUEST_BYTE_LIMIT: usize = 128_000_000;
pub const COMPATIBILITY_INSTRUCTION: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
pub const MESSAGES_URL: &str = "https://api.anthropic.com/v1/messages";

pub fn compatibility_prompt(instructions: &str) -> String {
    if instructions.is_empty() {
        COMPATIBILITY_INSTRUCTION.into()
    } else {
        format!("{COMPATIBILITY_INSTRUCTION}\n\n{instructions}")
    }
}

fn compact(body: &Value) -> String {
    py_dumps(body, &PyOptions::compact().unicode())
}

async fn http_error(mut response: reqwest::Response, origin: &str) -> Result<ProviderError, ProviderError> {
    let status = response.status().as_u16();
    let wait = retry_after(&response);
    let mut description = match status {
        400 => "invalid request",
        401 => "authentication failed; sign in to Claude Direct again",
        403 => "access denied",
        404 => "model or endpoint not available",
        413 => "request too large; no context was removed",
        429 => "rate limit reached; retry later",
        500 => "Anthropic service error",
        529 => "Anthropic service overloaded; retry later",
        _ => "request rejected",
    }
    .to_string();
    let mut raw = Vec::new();
    let mut whole = true;
    while let Some(chunk) = response.chunk().await.map_err(|e| network_error(origin, &e, Phase::Transport))? {
        if raw.len() + chunk.len() > 65536 {
            whole = false;
            break;
        }
        raw.extend_from_slice(&chunk);
    }
    if whole
        && let Ok(data) = serde_json::from_slice::<Value>(&raw)
        // Only known error types are safe: service messages can echo credentials or context.
        && let Some(kind) = obj(&data, "error").get("type").and_then(Value::as_str)
        && ["invalid_request_error", "authentication_error", "permission_error", "not_found_error",
            "request_too_large", "rate_limit_error", "api_error", "overloaded_error"]
            .contains(&kind)
    {
        description = format!("{description} ({kind})");
    }
    Ok(ProviderError {
        message: format!("{origin}: HTTP {status}; {description}"),
        status: Some(status),
        phase: Phase::Response,
        retry_after: wait,
        ..ProviderError::default()
    })
}

fn budget_wire(budget: &TokenTaskBudget) -> Result<Value, ProviderError> {
    if budget.total <= 0 {
        return Err(ProviderError::new("claude: task budget total must be a positive integer"));
    }
    let mut wire = json!({"type": "tokens", "total": budget.total});
    if let Some(remaining) = budget.remaining {
        if !(0..=budget.total).contains(&remaining) {
            return Err(ProviderError::new("claude: task budget remaining must be between zero and total"));
        }
        wire["remaining"] = remaining.into();
    }
    Ok(wire)
}

fn image_block(url: Option<&str>, dimension_limit: u32) -> Result<Value, ProviderError> {
    let url = url.ok_or_else(|| ProviderError::new("claude: images must be base64 data URLs"))?;
    let (mime, data) = prepare_claude_image(&prepare_wire_image(url), dimension_limit)?;
    Ok(json!({"type": "image", "source": {"type": "base64", "media_type": mime, "data": data}}))
}

/// The model's output limit in the cached catalog, or 64000.
pub fn output_limit(model: &str) -> i64 {
    crate::catalog::cached_entry("anthropic", model)
        .and_then(|entry| entry.get("limit")?.get("output")?.as_i64())
        .filter(|limit| *limit > 0)
        .unwrap_or(64000)
}

fn kind_of(block: &Value) -> &str {
    block.get("type").and_then(Value::as_str).unwrap_or("")
}

fn blocks(body: &Value) -> impl Iterator<Item = &Value> {
    fn list(v: Option<&Value>) -> impl Iterator<Item = &Value> {
        v.and_then(Value::as_array).into_iter().flatten()
    }
    list(body.get("tools"))
        .chain(list(body.get("system")))
        .chain(list(body.get("messages")).flat_map(move |m| list(m.get("content"))))
}

pub fn apply_prompt_cache(
    body: &mut Value,
    retention: &str,
    system_anchor: Option<isize>,
) -> Result<(), ProviderError> {
    if !matches!(retention, "short" | "long") {
        return Err(ProviderError::new("claude: cache retention must be short or long"));
    }
    let mut control = json!({"type": "ephemeral"});
    if retention == "long" {
        control["ttl"] = "1h".into();
    }
    let mut remaining = 4;
    for (key, anchor) in [("tools", Some(-1)), ("system", system_anchor)] {
        let Some(list) = body.get_mut(key).and_then(Value::as_array_mut) else { continue };
        let Some(anchor) = anchor.filter(|_| !list.is_empty()) else { continue };
        let at = if anchor < 0 { list.len().saturating_sub(anchor.unsigned_abs()) } else { anchor as usize };
        if let Some(block) = list.get_mut(at) {
            block["cache_control"] = control.clone();
            remaining -= 1;
        }
    }
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else { return Ok(()) };
    let users: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m["role"] == "user"
                && m["content"].as_array().into_iter().flatten().any(|b| matches!(kind_of(b), "text" | "image"))
        })
        .map(|(i, _)| i)
        .collect();
    let count = messages.len() as isize;
    let mut candidates = vec![count - 1];
    candidates.extend(users.iter().skip(14).step_by(15).rev().map(|&i| i as isize));
    candidates.push(count - 2);
    let mut seen = HashSet::new();
    for index in candidates {
        if !seen.insert(index) {
            continue;
        }
        if remaining <= 0 {
            break;
        }
        let Some(message) = usize::try_from(index).ok().and_then(|i| messages.get_mut(i)) else { continue };
        let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else { continue };
        if let Some(block) = content.iter_mut().rev().find(|b| !matches!(kind_of(b), "thinking" | "redacted_thinking"))
        {
            block["cache_control"] = control.clone();
            remaining -= 1;
        }
    }
    Ok(())
}

fn wire_tool(tool: &ToolSpec) -> Value {
    json!({"name": tool.name, "description": tool.description,
           "input_schema": normalize_tool_schema(&tool.parameters)})
}

fn thinking_type(body: &Value) -> &str {
    body.get("thinking").map_or("", kind_of)
}

#[derive(Clone, Debug)]
pub struct MessagesOptions {
    pub max_tokens: Option<i64>,
    pub cache: bool,
    pub cache_retention: String,
    pub eager_tools: Vec<String>,
    pub strict_tools: Vec<String>,
    pub api_version: String,
    /// `gzip` or none.
    pub request_encoding: Option<String>,
}

impl Default for MessagesOptions {
    fn default() -> Self {
        Self {
            max_tokens: None,
            cache: true,
            cache_retention: "long".into(),
            eager_tools: Vec::new(),
            strict_tools: Vec::new(),
            api_version: "2023-06-01".into(),
            request_encoding: None,
        }
    }
}

fn base_body(
    request: &Request,
    history: impl AsRef<[Message]> + IntoIterator<Item = impl Borrow<Message>>,
    origin: &str,
    options: &MessagesOptions,
) -> Result<Value, ProviderError> {
    let fail = |message: String| Err(ProviderError::new(message));
    let none = DirectOptions::default();
    let direct = request.direct.as_ref().unwrap_or(&none);
    let (mut cache, mut retention) = (options.cache, options.cache_retention.as_str());
    if let Some(chosen) = direct.cache_retention.as_deref() {
        if !matches!(chosen, "none" | "short" | "long") {
            return fail("claude: cache retention must be none, short or long".into());
        }
        cache = chosen != "none";
        retention = chosen;
    }
    let limit = output_limit(&request.model);
    if options.max_tokens.is_some_and(|m| m <= 0) {
        return fail("claude: max_tokens must be positive".into());
    }
    let cap = options.max_tokens.map_or(limit, |m| m.min(limit));
    let images: usize = history
        .as_ref()
        .iter()
        .flat_map(|m| &m.parts)
        .map(|p| match p {
            Part::Image(_) => 1,
            Part::ToolResult(r) => r.images().count(),
            _ => 0,
        })
        .sum();
    if images > image_limit(&request.model) {
        return fail(format!("claude: request exceeds {} images; no context was removed", image_limit(&request.model)));
    }
    let dimension = if images > 20 { MANY_IMAGE_DIMENSION_LIMIT } else { IMAGE_DIMENSION_LIMIT };
    let mut messages: Vec<(&str, Vec<Value>)> = Vec::new();
    for message in history {
        let message = message.borrow();
        let mut content = Vec::new();
        for part in &message.parts {
            match part {
                Part::Text(t) => {
                    if !t.text.is_empty() {
                        content.push(json!({"type": "text", "text": t.text}));
                    }
                }
                Part::Image(i) => content.push(image_block(i.data_url.as_deref(), dimension)?),
                Part::Reasoning(r) => {
                    let from = r.origin.as_deref();
                    let own = from == Some(origin) || (origin == "claude" && from == Some("claude-direct"));
                    if own
                        && let Some(raw) = r.raw.as_ref().and_then(Value::as_object)
                        && matches!(raw.get("type").and_then(Value::as_str), Some("thinking" | "redacted_thinking"))
                        && raw.get("_model").is_none_or(|m| m.as_str() == Some(request.model.as_str()))
                    {
                        let block: Map<String, Value> = raw
                            .iter()
                            .filter(|(k, _)| !k.starts_with('_'))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        content.push(block.into());
                    }
                }
                Part::ToolCall(c) => {
                    let text = if c.arguments.is_empty() { "{}" } else { &c.arguments };
                    let arguments: Value = crate::util::py_loads(text)
                        .map_err(|e| ProviderError::new(format!("claude: tool input is not valid JSON: {e}")))?;
                    if !arguments.is_object() {
                        return fail("claude: tool input must be an object".into());
                    }
                    let mut block = json!({"type": "tool_use", "id": c.id, "name": c.name});
                    block["input"] = arguments;
                    content.push(block);
                }
                Part::ToolResult(result) => {
                    let value = if result.images().next().is_some() {
                        let mut list = vec![json!({"type": "text", "text": result.output})];
                        for media in result.images() {
                            list.push(image_block(media.data_url.as_deref(), dimension)?);
                        }
                        Value::Array(list)
                    } else {
                        Value::from(result.output.as_str())
                    };
                    let mut block = json!({"type": "tool_result", "tool_use_id": result.call_id,
                                           "content": null, "is_error": result.is_error});
                    block["content"] = value;
                    content.push(block);
                }
            }
        }
        if content.is_empty() {
            continue;
        }
        let role = if message.role == Role::Tool { "user" } else { message.role.as_str() };
        match messages.last_mut() {
            Some((last, list)) if *last == role => list.extend(content),
            _ => messages.push((role, content)),
        }
    }
    let messages = messages
        .into_iter()
        .map(|(role, content)| {
            let mut message = json!({"role": role});
            message["content"] = Value::Array(content);
            message
        })
        .collect();
    let mut body = json!({"model": request.model, "messages": null, "max_tokens": cap, "stream": true});
    body["messages"] = Value::Array(messages);
    let text_block = |text: &str| json!({"type": "text", "text": text});
    let mut system = Vec::new();
    let mut anchor: Option<isize> = Some(-1);
    if let Some(boundary) = direct.stable_system_chars {
        let instructions = &request.instructions;
        if boundary > instructions.chars().count() {
            return fail("claude: stable_system_chars must be an instruction character boundary".into());
        }
        let at = head(instructions, boundary).len();
        system.extend([&instructions[..at], &instructions[at..]].into_iter().filter(|t| !t.is_empty()).map(text_block));
        anchor = Some(isize::from(boundary != 0));
    } else if !request.instructions.is_empty() {
        system.push(text_block(&request.instructions));
    }
    system.insert(0, text_block(COMPATIBILITY_INSTRUCTION));
    body["system"] = system.into();
    if !request.tools.is_empty() {
        if request.tools.iter().any(|t| t.parameters.get("type").and_then(Value::as_str) != Some("object")) {
            return fail("claude: tool schemas must have an object root".into());
        }
        body["tools"] = request.tools.iter().map(wire_tool).collect::<Vec<_>>().into();
    }
    let policy = thinking_policy(&request.model);
    let effort = request.reasoning_effort.as_deref().filter(|e| !e.is_empty());
    match effort {
        Some("none" | "off") => {
            if policy.mode != "none" {
                if policy.off == "low" {
                    body["output_config"] = json!({"effort": "low"});
                } else {
                    body["thinking"] = json!({"type": policy.off});
                }
            }
        }
        Some(effort) => {
            if !policy.efforts.contains(&effort) {
                return fail(format!(
                    "claude: unsupported effort {} for {}",
                    nx_base::compat::py_repr(effort),
                    request.model
                ));
            }
            let mut thinking;
            if policy.mode == "adaptive" {
                thinking = json!({"type": "adaptive"});
                body["output_config"] = json!({"effort": effort});
            } else {
                let budget: i64 = match effort {
                    "minimal" => 1024,
                    "low" => 2048,
                    "medium" => 8192,
                    "high" => 16384,
                    "xhigh" => 24576,
                    _ => 32768,
                };
                let budget = budget.min(cap - 4000);
                if budget < 1024 {
                    return fail("claude: thinking requires at least 5024 output tokens".into());
                }
                thinking = json!({"type": "enabled", "budget_tokens": budget});
                if policy.mode == "budget-effort" {
                    body["output_config"] = json!({"effort": effort});
                }
            }
            if policy.display {
                thinking["display"] = "summarized".into();
            }
            if policy.prefix_binding {
                thinking["block_binding"] = json!({"prefix_mismatch_behavior": "error"});
            }
            // Python keeps `output_config` where it was first set and adds `thinking` in this order.
            let output = body.as_object_mut().and_then(|b| b.shift_remove("output_config"));
            body["thinking"] = thinking;
            if let Some(output) = output {
                body["output_config"] = output;
            }
            body["context_management"] = json!({"edits": [{"type": "clear_thinking_20251015", "keep": "all"}]});
        }
        None => {}
    }
    if request.direct.is_some() {
        let mut choice = direct.tool_choice.as_deref();
        if direct.forced_tool.is_some() {
            if !matches!(choice, None | Some("tool")) {
                return fail("claude: forced_tool conflicts with tool_choice".into());
            }
            choice = Some("tool");
        }
        if let Some(choice) = choice {
            if !matches!(choice, "auto" | "any" | "none" | "tool") {
                return fail("claude: unsupported tool_choice".into());
            }
            let forced = direct.forced_tool.as_deref();
            if choice == "tool" && !request.tools.iter().any(|t| Some(t.name.as_str()) == forced) {
                return fail("claude: forced_tool must name an offered tool".into());
            }
            if matches!(choice, "any" | "tool") {
                if request.tools.is_empty() {
                    return fail("claude: forced tool choice requires tools".into());
                }
                if matches!(thinking_type(&body), "enabled" | "adaptive" | "between_tools") {
                    return fail("claude: forced tool choice is incompatible with thinking".into());
                }
                if request.model.starts_with("claude-fable-") || request.model.starts_with("claude-mythos-") {
                    return fail("claude: this model does not support forced tool choice".into());
                }
                if direct.prewarm {
                    return fail("claude: prompt-cache prewarm is incompatible with forced tool choice".into());
                }
            }
            body["tool_choice"] = json!({"type": choice});
            if choice == "tool" {
                body["tool_choice"]["name"] = forced.into();
            }
        }
        if let Some(task) = &direct.task_budget {
            let wire = budget_wire(task)?;
            if policy.mode != "adaptive" {
                return fail("claude: task budgets are restricted to known adaptive-thinking models".into());
            }
            let signed = body["messages"].as_array().into_iter().flatten().any(|m| {
                m["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|b| matches!(kind_of(b), "thinking" | "redacted_thinking"))
            });
            if task.remaining.is_some() && signed {
                return fail("claude: task budget remaining is incompatible with signed thinking replay".into());
            }
            body["output_config"]["task_budget"] = wire;
        }
    }
    if cache {
        apply_prompt_cache(&mut body, retention, anchor)?;
    }
    Ok(body)
}

/// The body the adapter sends for `request`.
pub fn build_body(request: &Request, origin: &str, options: &MessagesOptions) -> Result<Value, ProviderError> {
    let body = base_body(request, &request.messages, origin, options)?;
    finish_body(request, body, options)
}

fn finish_body(request: &Request, mut body: Value, options: &MessagesOptions) -> Result<Value, ProviderError> {
    let (mut strict, mut optional, mut unions) = (0, 0, 0);
    if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
        for (spec, tool) in request.tools.iter().zip(tools) {
            let eager = options.eager_tools.contains(&spec.name);
            if eager {
                tool["eager_input_streaming"] = true.into();
            }
            if eager || !options.strict_tools.contains(&spec.name) {
                continue;
            }
            let Some(cost) = strict_schema_cost(&spec.parameters) else { continue };
            if strict_schema_cost(&tool["input_schema"]).is_none()
                || strict >= 20
                || optional + cost.0 > 24
                || unions + cost.1 > 16
            {
                continue;
            }
            tool["strict"] = true.into();
            strict += 1;
            optional += cost.0;
            unions += cost.1;
        }
    }
    if nx_base::json::py_compact_size(&body) > REQUEST_BYTE_LIMIT {
        return Err(ProviderError::new("claude: request exceeds 128 MB; no context was removed"));
    }
    if request.direct.as_ref().is_some_and(|d| d.prewarm) {
        if thinking_type(&body) == "enabled" {
            return Err(ProviderError::new("claude: prompt-cache prewarm is incompatible with budget thinking"));
        }
        if !blocks(&body).any(|b| b.get("cache_control").is_some()) {
            return Err(ProviderError::new("claude: prompt-cache prewarm requires a cache breakpoint"));
        }
        body["max_tokens"] = 0.into();
        body["stream"] = false.into();
    }
    Ok(body)
}

/// The `anthropic-beta` value: the credential's betas plus what this body uses, without repeats.
fn betas(body: &Value, base: &str) -> String {
    let mut betas = vec![base];
    if matches!(thinking_type(body), "enabled" | "adaptive") {
        betas.extend(["interleaved-thinking-2025-05-14", "context-management-2025-06-27"]);
    }
    let output = |key: &str| body.get("output_config").is_some_and(|o| o.get(key).is_some());
    if output("effort") {
        betas.push("effort-2025-11-24");
    }
    if output("task_budget") {
        betas.push("task-budgets-2026-03-13");
    }
    if body.get("thinking").is_some_and(|t| t.get("block_binding").is_some()) {
        betas.push("thinking-binding-controls-2026-08-01");
    }
    if body.get("tools").and_then(Value::as_array).into_iter().flatten().any(|t| t.get("strict") == Some(&true.into()))
    {
        betas.push("structured-outputs-2025-12-15");
    }
    if blocks(body).any(|b| b.get("cache_control").and_then(|c| c.get("ttl")) == Some(&"1h".into())) {
        betas.push("extended-cache-ttl-2025-04-11");
    }
    let mut seen = HashSet::new();
    let tokens: Vec<&str> = betas
        .iter()
        .flat_map(|group| group.split(','))
        .map(nx_base::compat::py_strip)
        .filter(|t| !t.is_empty() && seen.insert(t.to_lowercase()))
        .collect();
    tokens.join(",")
}

/// The state of one Messages stream.
pub struct MessagesState {
    origin: String,
    model: Option<String>,
    blocks: HashMap<u64, Map<String, Value>>,
    arguments: HashMap<u64, String>,
    usage: HashMap<&'static str, i64>,
    pub response_id: Option<String>,
    stop: Option<String>,
    pub ended: bool,
    /// Why the provider refused, from the `stop_details` of a `refusal` stop.
    refusal: Option<String>,
    started: bool,
    seen: HashSet<u64>,
}

const USAGE_KEYS: [&str; 4] =
    ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens"];

fn count(value: &Value) -> Option<i64> {
    value.as_i64().filter(|v| *v >= 0)
}

/// The category and explanation a `refusal` names, as the end of an error message.
fn refusal_reason(details: Option<&Value>) -> String {
    let text = |key: &str| {
        let value = details.and_then(|d| d.get(key)).and_then(Value::as_str).unwrap_or_default().trim();
        value.chars().take(1000).collect::<String>()
    };
    let (category, explanation) = (text("category"), text("explanation"));
    let mut out = String::new();
    if !category.is_empty() {
        out.push_str(&format!(" ({category})"));
    }
    if !explanation.is_empty() {
        out.push_str(&format!(": {explanation}"));
    }
    out
}

impl MessagesState {
    pub fn new(origin: &str, model: Option<&str>) -> Self {
        Self {
            origin: origin.into(),
            model: model.map(str::to_owned),
            blocks: HashMap::new(),
            arguments: HashMap::new(),
            usage: HashMap::new(),
            response_id: None,
            stop: None,
            ended: false,
            refusal: None,
            started: false,
            seen: HashSet::new(),
        }
    }

    fn fail<T>(&self, message: &str) -> Result<T, ProviderError> {
        Err(ProviderError::new(format!("{}: {message}", self.origin)))
    }

    /// A missing or mistyped field.
    fn malformed(&self) -> ProviderError {
        ProviderError::new(format!("{}: malformed Messages stream", self.origin))
    }

    fn update_usage(&mut self, usage: Option<&Value>) -> Result<(), ProviderError> {
        let Some(usage) = usage.filter(|u| !u.is_null()) else { return Ok(()) };
        if !usage.is_object() {
            return self.fail("malformed Messages usage");
        }
        for key in USAGE_KEYS {
            if let Some(value) = usage.get(key) {
                match count(value) {
                    Some(value) => self.usage.insert(key, value),
                    None => return self.fail("malformed Messages usage"),
                };
            }
        }
        Ok(())
    }

    fn str_field<'a>(&self, value: &'a Value, key: &str) -> Result<&'a str, ProviderError> {
        value.get(key).and_then(Value::as_str).ok_or_else(|| self.malformed())
    }

    fn append(block: &mut Map<String, Value>, key: &str, delta: &str) {
        match block.get_mut(key) {
            Some(Value::String(text)) => text.push_str(delta),
            _ => {
                block.insert(key.into(), delta.into());
            }
        }
    }

    pub fn consume(&mut self, data: &Value) -> Result<Vec<Event>, ProviderError> {
        if !data.is_object() {
            return self.fail("invalid Messages event");
        }
        let kind = data.get("type").and_then(Value::as_str).unwrap_or("");
        let mut out = Vec::new();
        if self.ended {
            return self.fail("event after message_stop");
        }
        match kind {
            "error" => {
                let error = data.get("error").unwrap_or(&Value::Null);
                let status = error.get("status").and_then(Value::as_u64).and_then(|status| u16::try_from(status).ok());
                if crate::retry::classify_stream_error(error) == crate::retry::StreamErrorClass::Client {
                    let message = match crate::retry::safe_stream_error_type(error) {
                        Some(kind) => format!("{}: Messages stream error ({kind})", self.origin),
                        None => format!("{}: Messages stream error", self.origin),
                    };
                    return Err(crate::retry::client_stream_error(message));
                }
                return Err(crate::retry::stream_error(format!("{}: Messages stream error", self.origin), status));
            }
            "message_start" => {
                if self.started {
                    return self.fail("duplicate message_start");
                }
                let message = data.get("message").ok_or_else(|| self.malformed())?;
                let Some(id) = message.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
                    return self.fail("malformed message_start");
                };
                if message.get("content").is_some_and(truthy) {
                    return self.fail("unexpected initial message content; no context was discarded");
                }
                self.started = true;
                self.response_id = Some(id.into());
                self.update_usage(message.get("usage"))?;
            }
            "content_block_start" => {
                let index = data.get("index").ok_or_else(|| self.malformed())?;
                let Some(index) = index.as_u64() else { return self.fail("invalid content block index") };
                if !self.seen.insert(index) {
                    return self.fail("duplicate content block");
                }
                let block = data.get("content_block").and_then(Value::as_object).ok_or_else(|| self.malformed())?;
                let block = block.clone();
                let text = |key: &str| block.get(key).and_then(Value::as_str).filter(|t| !t.is_empty());
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => {
                        if block.get("input").is_some_and(|i| !i.is_object()) {
                            return self.fail("tool input must be an object");
                        }
                        let (Some(id), Some(name)) = (text("id"), text("name")) else { return Err(self.malformed()) };
                        self.arguments.insert(index, String::new());
                        out.push(Event::ToolCallStarted { id: id.into(), name: name.into() });
                    }
                    Some("text") => out.extend(text("text").map(|t| Event::TextDelta { text: t.into() })),
                    Some("thinking") => {
                        out.extend(text("thinking").map(|t| Event::ReasoningDelta { text: t.into() }));
                    }
                    Some("redacted_thinking") => {}
                    _ => return self.fail("unsupported content block; no context was silently discarded"),
                }
                self.blocks.insert(index, block);
            }
            "content_block_delta" => {
                let index = data.get("index").ok_or_else(|| self.malformed())?;
                let Some(index) = index.as_u64().filter(|i| self.blocks.contains_key(i)) else {
                    return self.fail("delta for unknown content block");
                };
                let delta = data.get("delta").ok_or_else(|| self.malformed())?;
                let delta_type = self.str_field(delta, "type")?;
                let expected = match delta_type {
                    "text_delta" => Some("text"),
                    "thinking_delta" | "signature_delta" => Some("thinking"),
                    "input_json_delta" => Some("tool_use"),
                    _ => None,
                };
                let actual = self.blocks.get(&index).and_then(|b| b.get("type")).and_then(Value::as_str);
                if expected.is_some() && actual != expected {
                    return self.fail("content delta does not match its block");
                }
                let field = match delta_type {
                    "text_delta" => "text",
                    "thinking_delta" => "thinking",
                    "signature_delta" => "signature",
                    "input_json_delta" => "partial_json",
                    _ => return self.fail("unsupported content delta; no context was silently discarded"),
                };
                let value = self.str_field(delta, field)?;
                let malformed = self.malformed();
                let Some(block) = self.blocks.get_mut(&index) else { return Err(malformed) };
                if delta_type == "input_json_delta" {
                    if block.get("input").is_some_and(truthy) {
                        return self.fail("conflicting initial and streamed tool input");
                    }
                    let id = block.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                    self.arguments.entry(index).or_default().push_str(value);
                    out.push(Event::ToolArgsDelta { id, delta: value.into() });
                } else {
                    Self::append(block, field, value);
                    match delta_type {
                        "text_delta" => out.push(Event::TextDelta { text: value.into() }),
                        "thinking_delta" => out.push(Event::ReasoningDelta { text: value.into() }),
                        _ => {}
                    }
                }
            }
            "content_block_stop" => {
                let index = data.get("index").ok_or_else(|| self.malformed())?;
                let found = index.as_u64().and_then(|i| Some((i, self.blocks.remove(&i)?)));
                let Some((index, mut block)) = found else { return self.fail("stop for unknown content block") };
                let origin = Some(self.origin.clone());
                let text = |key: &str, block: &Map<String, Value>| {
                    block.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
                };
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => out.push(Event::PartDone(Part::Text(Text {
                        text: text("text", &block),
                        origin,
                        raw: Some(block.into()),
                        ..Text::default()
                    }))),
                    Some("thinking" | "redacted_thinking") => {
                        if let Some(model) = self.model.as_deref().filter(|m| !m.is_empty()) {
                            block.insert("_model".into(), model.into());
                        }
                        out.push(Event::PartDone(Part::Reasoning(Reasoning {
                            summary: text("thinking", &block),
                            origin,
                            raw: Some(block.into()),
                        })));
                    }
                    _ => {
                        let mut arguments = self.arguments.remove(&index).unwrap_or_default();
                        if arguments.is_empty() {
                            let input = block.get("input").filter(|i| truthy(i)).cloned().unwrap_or_else(|| json!({}));
                            arguments = py_dumps(&input, &PyOptions::default());
                        }
                        let value: Value = crate::util::py_loads(&arguments).map_err(|_| self.malformed())?;
                        if !value.is_object() {
                            return self.fail("tool input must be an object");
                        }
                        block.insert("input".into(), value);
                        out.push(Event::PartDone(Part::ToolCall(ToolCall {
                            id: text("id", &block),
                            name: text("name", &block),
                            arguments,
                            origin,
                            raw: Some(block.into()),
                        })));
                    }
                }
            }
            "message_delta" => {
                let stop = data.get("delta").and_then(|d| d.get("stop_reason")).filter(|s| !s.is_null());
                if let Some(stop) = stop {
                    let Some(stop) = stop.as_str().filter(|s| !s.is_empty()) else {
                        return self.fail("malformed stop reason");
                    };
                    if self.stop.as_deref().is_some_and(|old| old != stop) {
                        return self.fail("conflicting stop reasons");
                    }
                    self.stop = Some(stop.into());
                    if stop == "refusal" {
                        self.refusal = Some(refusal_reason(data.get("delta").and_then(|d| d.get("stop_details"))));
                    }
                }
                self.update_usage(data.get("usage"))?;
            }
            "message_stop" => {
                // A refusal can cut a content block off. It stays an error, so that tool calls completed
                // before it do not run.
                if let Some(reason) = self.refusal.as_ref().filter(|_| self.started && !self.blocks.is_empty()) {
                    return self.fail(&format!("the provider refused this request{reason}"));
                }
                let Some(reason) = self.stop.clone().filter(|_| self.started && self.blocks.is_empty()) else {
                    return self.fail("incomplete Messages response");
                };
                self.ended = true;
                let used = |key| self.usage.get(key).copied().unwrap_or(0);
                let cached = used("cache_read_input_tokens");
                out.push(Event::Usage(Usage {
                    input_tokens: used("input_tokens")
                        .saturating_add(cached)
                        .saturating_add(used("cache_creation_input_tokens")),
                    cached_input_tokens: cached,
                    output_tokens: used("output_tokens"),
                    reasoning_tokens: 0,
                }));
                let stop = match reason.as_str() {
                    "end_turn" | "stop_sequence" => Stop::EndTurn,
                    "tool_use" => Stop::ToolCalls,
                    "max_tokens" | "model_context_window_exceeded" => Stop::MaxTokens,
                    _ => Stop::Other,
                };
                let detail = (stop == Stop::Other).then_some(reason);
                out.push(Event::Done { stop, response_id: self.response_id.clone(), detail });
            }
            "ping" => {}
            _ => return self.fail("unsupported Messages event; no context was silently discarded"),
        }
        Ok(out)
    }
}

#[derive(Clone)]
pub struct AnthropicProvider {
    name: String,
    auth: Arc<dyn HeaderSource>,
    options: MessagesOptions,
    url: String,
}

impl AnthropicProvider {
    pub fn new(name: &str, auth: Arc<dyn HeaderSource>, options: MessagesOptions) -> Result<Self, ProviderError> {
        if !matches!(options.api_version.as_str(), "2023-06-01" | "2026-10-21") {
            return Err(ProviderError::new("claude: unsupported API version"));
        }
        if options.request_encoding.as_deref().is_some_and(|e| e != "gzip") {
            return Err(ProviderError::new("claude: request encoding must be gzip or None"));
        }
        Ok(Self { name: name.into(), auth, options, url: MESSAGES_URL.into() })
    }

    /// Send to another Messages endpoint (development and tests only).
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }

    async fn run(self, request: Request, sink: Sink) -> Result<(), ProviderError> {
        let name = self.name.clone();
        let model = request.model.clone();
        let provider = self.clone();
        let body = blocking(move || provider.body_owned(request)).await?;
        let streaming = body["stream"] == true;
        let accept = if streaming { "text/event-stream" } else { "application/json" };
        let mut headers: Headers = vec![
            ("content-type".into(), "application/json".into()),
            ("accept".into(), accept.into()),
            ("anthropic-version".into(), self.options.api_version.clone()),
        ];
        for (key, value) in self.auth.headers().await? {
            set_header(&mut headers, &key, value);
        }
        let beta = betas(&body, header(&headers, "anthropic-beta").unwrap_or("oauth-2025-04-20"));
        set_header(&mut headers, "anthropic-beta", beta);
        let mut payload = compact(&body).into_bytes();
        if self.options.request_encoding.as_deref() == Some("gzip") {
            payload = blocking(move || gzip(&payload))
                .await
                .map_err(|_| ProviderError::new("claude: could not compress the request"))?;
            set_header(&mut headers, "content-encoding", "gzip");
        }
        sink.put(Event::WireRequest {
            method: "POST".into(),
            url: self.url.clone(),
            headers: redacted(&headers),
            body,
        })
        .await;

        let mut state = MessagesState::new(&name, Some(&model));
        let network = |e: &reqwest::Error, started: bool| {
            network_error(&name, e, if started { Phase::Stream } else { Phase::Transport })
        };
        let mut post = stream_client()?.post(&self.url);
        for (key, value) in &headers {
            post = post.header(key, value);
        }
        let mut response = post.body(payload).send().await.map_err(|e| network(&e, false))?;
        let status = response.status().as_u16();
        sink.put(Event::WireResponse { status, headers: response_headers(&response) }).await;
        if status != 200 {
            return Err(http_error(response, &name).await?);
        }
        if !streaming {
            let mut raw = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| network(&e, false))? {
                raw.extend_from_slice(&chunk);
                if raw.len() > 65536 {
                    return Err(ProviderError::new("claude: prompt-cache prewarm response too large"));
                }
            }
            let data: Value = serde_json::from_slice(&raw)
                .map_err(|_| ProviderError::new("claude: malformed prompt-cache prewarm response"))?;
            sink.put(Event::WireEvent { name: "message".into(), data: data.clone() }).await;
            for event in prewarm_events(&data)? {
                sink.put(event).await;
            }
            return Ok(());
        }
        let mut events = SseBody::new(response);
        loop {
            let (event, text) = match events.next().await {
                Ok(Some(next)) => next,
                Ok(None) => break,
                Err(SseError::Network(e)) => return Err(network(&e, state.response_id.is_some())),
                Err(SseError::TooLarge(m)) => return Err(ProviderError::new(m)),
            };
            let data: Value = crate::util::py_loads(&text).map_err(|_| state.malformed())?;
            sink.put(Event::WireEvent { name: event, data: data.clone() }).await;
            for event in state.consume(&data)? {
                sink.put(event).await;
            }
            if state.ended {
                break;
            }
        }
        if !state.ended {
            return Err(crate::retry::incomplete_stream(format!("{name}: stream ended before message_stop")));
        }
        Ok(())
    }
}

fn gzip(data: &[u8]) -> std::io::Result<Vec<u8>> {
    // `gzip.compress(data, mtime=0)`: level 9, no name.
    let mut encoder = GzBuilder::new().mtime(0).write(Vec::new(), Compression::best());
    encoder.write_all(data)?;
    encoder.finish()
}

fn prewarm_events(data: &Value) -> Result<[Event; 2], ProviderError> {
    let usage = data.get("usage").filter(|u| u.is_object());
    let expected = data.get("type") == Some(&"message".into())
        && data.get("content") == Some(&json!([]))
        && data.get("stop_reason") == Some(&"max_tokens".into())
        && usage.is_some_and(|u| u.get("output_tokens").and_then(Value::as_f64) == Some(0.0));
    let Some(usage) = usage.filter(|_| expected) else {
        return Err(ProviderError::new("claude: unexpected prompt-cache prewarm response; no content was discarded"));
    };
    if USAGE_KEYS.iter().any(|k| usage.get(k).is_some_and(|v| count(v).is_none())) {
        return Err(ProviderError::new("claude: malformed prompt-cache prewarm usage"));
    }
    let used = |key| usage.get(key).and_then(Value::as_i64).unwrap_or(0);
    let cached = used("cache_read_input_tokens");
    let input = used("input_tokens").saturating_add(cached).saturating_add(used("cache_creation_input_tokens"));
    Ok([
        Event::Usage(Usage { input_tokens: input, cached_input_tokens: cached, ..Usage::default() }),
        Event::Done {
            stop: Stop::MaxTokens,
            response_id: data.get("id").and_then(Value::as_str).map(str::to_owned),
            detail: None,
        },
    ])
}

impl Provider for AnthropicProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn body(&self, request: &Request) -> Result<Value, ProviderError> {
        build_body(request, &self.name, &self.options)
    }

    fn body_owned(&self, mut request: Request) -> Result<Value, ProviderError> {
        let history = std::mem::take(&mut request.messages);
        let body = base_body(&request, history, &self.name, &self.options)?;
        finish_body(&request, body, &self.options)
    }

    fn stream(&self, request: Request) -> EventStream {
        let provider = self.clone();
        generate(|sink| provider.run(request, sink))
    }

    /// The same request as a zero-output refresh, and the retention to schedule it with.
    ///
    /// `None` when a prewarm would be impossible or pointless: this adapter has no cache breakpoint,
    /// retention is off, or the real request uses budget thinking or a forced tool choice. The caller must
    /// not replay the real request instead.
    fn cache_refresh(&self, request: &Request) -> Option<(Request, String)> {
        let retention = request
            .direct
            .as_ref()
            .and_then(|d| d.cache_retention.clone())
            .unwrap_or_else(|| self.options.cache_retention.clone());
        if !self.options.cache || !matches!(retention.as_str(), "short" | "long") {
            return None;
        }
        let body = self.body(request).ok()?;
        if thinking_type(&body) == "enabled"
            || matches!(body.get("tool_choice").map_or("", kind_of), "any" | "tool")
            || !blocks(&body).any(|b| b.get("cache_control").is_some())
        {
            return None;
        }
        let mut refresh = request.clone();
        refresh.direct.get_or_insert_default().prewarm = true;
        Some((refresh, retention))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut_off(delta: Value) -> ProviderError {
        let mut state = MessagesState::new("claude", None);
        for event in [
            json!({"type": "message_start", "message": {"id": "msg", "content": []}}),
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "tool_use", "id": "t0", "name": "bash", "input": {}}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1,
                   "content_block": {"type": "tool_use", "id": "t1", "name": "bash", "input": {}}}),
            json!({"type": "message_delta", "delta": delta}),
        ] {
            state.consume(&event).unwrap();
        }
        state.consume(&json!({"type": "message_stop"})).unwrap_err()
    }

    #[test]
    fn a_refusal_that_cuts_a_block_off_says_why_and_is_not_redone() {
        let error = cut_off(json!({"stop_reason": "refusal", "stop_details":
            {"type": "refusal", "category": "cyber", "explanation": "Safeguards flagged this message."}}));
        assert_eq!(
            error.message,
            "claude: the provider refused this request (cyber): Safeguards flagged this message."
        );
        assert!(!crate::retry::broken_after_output(&error));
        let bare = cut_off(json!({"stop_reason": "refusal", "stop_details": null}));
        assert_eq!(bare.message, "claude: the provider refused this request");
        let other = cut_off(json!({"stop_reason": "tool_use"}));
        assert_eq!(other.message, "claude: incomplete Messages response");
    }
}
