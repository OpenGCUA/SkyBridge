//! Native Google Gemini Streaming API (`:streamGenerateContent?alt=sse`) CUA client.
//!
//! Features:
//! - Authenticates via `x-goog-api-key` header (never leaks keys in query strings).
//! - Converts OpenAI-style multimodal messages into Gemini `systemInstruction` + `contents` with
//!   `inline_data` base64 JPEG parts.
//! - Applies versioned `thinkingConfig`:
//!   - `gemini-2.*` -> `thinkingBudget: 0` (or `1024` when thinking enabled)
//!   - `gemini-3.*` -> `thinkingLevel: "MINIMAL"` (or `"LOW"` when thinking enabled)
//!   - `gemini-4.*` -> `thinkingLevel: "LOW"` (or `"MEDIUM"` when thinking enabled)
//! - Adds `+2048` thinking headroom to `maxOutputTokens` when `thinkingConfig` is active.
//! - Performs a single HTTP-400 drop-thinking retry if an endpoint/model rejects `thinkingConfig`.
//! - Maps `finishReason == "MAX_TOKENS"` to `truncated: true`.

use crate::config::{redact_secrets, AgentServerConfig, SecretApiKey};
use crate::providers::{build_gemini_native_stream_url, ProviderId};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE};
use serde_json::{json, Value};
use sky_bridge_server_kit::lanes::{
    format_actionable_http_error, CuaDeltaSink, CuaFrameInput, CuaStreamOutcome, CuaTurnTelemetry,
};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

const MAX_PRE_STREAM_ATTEMPTS: usize = 6;
const RETRY_BACKOFF_SCHEDULE_MS: [u64; 5] = [400, 900, 1600, 2600, 4000];
const GEMINI_THINKING_HEADROOM_TOKENS: u32 = 2048;

fn retry_backoff_for_attempt(attempt: usize) -> Duration {
    let ms = RETRY_BACKOFF_SCHEDULE_MS
        .get(attempt)
        .copied()
        .unwrap_or(4000);
    Duration::from_millis(ms)
}

#[derive(Clone)]
pub struct GeminiNativeCuaClient {
    http: reqwest::Client,
    endpoint_url: String,
    api_key: SecretApiKey,
    model: String,
}

impl GeminiNativeCuaClient {
    pub fn new(config: &AgentServerConfig) -> Result<Self> {
        let endpoint = build_gemini_native_stream_url(config.cua_http_url(), &config.cua_model);
        Self::with_params(endpoint, config.api_key().clone(), config.cua_model.clone())
    }

    pub fn with_params(
        endpoint_url: String,
        api_key: SecretApiKey,
        model: String,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .context("failed to build rustls reqwest client for Gemini Native CUA")?;
        Ok(Self {
            http,
            endpoint_url,
            api_key,
            model,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }

    /// Build a native Gemini `:streamGenerateContent` JSON request body.
    pub fn build_request_body(&self, openai_messages: Vec<Value>, enable_thinking: bool) -> Value {
        let mut system_parts = Vec::new();
        let mut contents = Vec::with_capacity(openai_messages.len());

        for msg in openai_messages {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            if role == "system" {
                if let Some(text) = msg.get("content").and_then(Value::as_str) {
                    if !text.trim().is_empty() {
                        system_parts.push(text.to_owned());
                    }
                }
                continue;
            }
            let gemini_role = if role == "assistant" { "model" } else { "user" };
            let parts = convert_content_to_gemini_parts(msg.get("content"));
            contents.push(json!({
                "role": gemini_role,
                "parts": parts,
            }));
        }

        let thinking_cfg = versioned_thinking_config(&self.model, enable_thinking);
        let base_output_tokens: u32 = if enable_thinking { 1024 } else { 512 };
        let max_output_tokens = if thinking_cfg.is_some() {
            base_output_tokens + GEMINI_THINKING_HEADROOM_TOKENS
        } else {
            base_output_tokens
        };

        let mut gen_cfg = json!({
            "temperature": 0.0,
            "maxOutputTokens": max_output_tokens,
        });
        if let Some(tc) = thinking_cfg {
            gen_cfg["thinkingConfig"] = tc;
        }

        let mut body = json!({
            "contents": contents,
            "generationConfig": gen_cfg,
        });
        if !system_parts.is_empty() {
            body["systemInstruction"] = json!({
                "parts": [{ "text": system_parts.join("\n\n") }]
            });
        }
        body
    }

    pub async fn stream_turn<S>(
        &self,
        turn_index: usize,
        frame: &CuaFrameInput,
        messages: Vec<Value>,
        enable_thinking: bool,
        cancel: CancellationToken,
        sink: &mut S,
    ) -> Result<CuaStreamOutcome>
    where
        S: CuaDeltaSink + ?Sized,
    {
        let started_at = Instant::now();
        let mut telemetry = CuaTurnTelemetry {
            turn_index,
            width: frame.width,
            height: frame.height,
            capture_ntp_ms: frame.capture_ntp_ms,
            ..CuaTurnTelemetry::default()
        };

        let mut headers = HeaderMap::with_capacity(4);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        if !self.api_key.is_empty() {
            let key_val = HeaderValue::from_str(self.api_key.expose())
                .context("invalid characters in GEMINI_API_KEY header")?;
            headers.insert("x-goog-api-key", key_val);
        }

        let mut body = self.build_request_body(messages, enable_thinking);
        let mut dropped_thinking_retry = false;

        let response = 'retry: {
            let mut last_err: Option<anyhow::Error> = None;
            for attempt in 0..MAX_PRE_STREAM_ATTEMPTS {
                let send_fut = self
                    .http
                    .post(&self.endpoint_url)
                    .headers(headers.clone())
                    .json(&body)
                    .send();

                let send_res = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        telemetry.total_ms = elapsed_ms(started_at);
                        return Ok(CuaStreamOutcome::Cancelled {
                            partial_content: String::new(),
                            telemetry,
                            emitted_commands: Vec::new(),
                        });
                    }
                    res = send_fut => res,
                };

                match send_res {
                    Ok(resp) => {
                        let status = resp.status();
                        if status.is_success() {
                            break 'retry resp;
                        }
                        let err_body = resp.text().await.unwrap_or_default();
                        let scrubbed = redact_secrets(&err_body, self.api_key.expose());
                        let code = status.as_u16();

                        // Single HTTP-400 drop-thinking retry when a model/version rejects thinkingConfig.
                        if code == 400
                            && !dropped_thinking_retry
                            && body
                                .pointer("/generationConfig/thinkingConfig")
                                .is_some()
                        {
                            dropped_thinking_retry = true;
                            if let Some(gen_cfg) =
                                body.get_mut("generationConfig").and_then(Value::as_object_mut)
                            {
                                gen_cfg.remove("thinkingConfig");
                                gen_cfg.insert("maxOutputTokens".to_owned(), json!(1024));
                            }
                            warn!(
                                turn = turn_index,
                                model = %self.model,
                                error = %scrubbed,
                                "Gemini rejected thinkingConfig with HTTP 400; retrying once without thinkingConfig"
                            );
                            continue;
                        }

                        let is_retryable =
                            code == 429 || code == 408 || status.is_server_error();
                        let actionable =
                            format_actionable_http_error(ProviderId::Gemini, code, &scrubbed);
                        let err = anyhow::anyhow!(actionable);
                        if !is_retryable || attempt + 1 >= MAX_PRE_STREAM_ATTEMPTS {
                            return Err(err);
                        }
                        let backoff = retry_backoff_for_attempt(attempt);
                        warn!(
                            turn = turn_index,
                            attempt = attempt + 1,
                            http_status = code,
                            backoff_ms = backoff.as_millis() as u64,
                            error = %scrubbed,
                            "transient Gemini Native HTTP status; backing off and retrying"
                        );
                        last_err = Some(err);
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                telemetry.total_ms = elapsed_ms(started_at);
                                return Ok(CuaStreamOutcome::Cancelled {
                                    partial_content: String::new(),
                                    telemetry,
                                    emitted_commands: Vec::new(),
                                });
                            }
                            _ = tokio::time::sleep(backoff) => {}
                        }
                    }
                    Err(transport_err) => {
                        let scrubbed =
                            redact_secrets(&transport_err.to_string(), self.api_key.expose());
                        let actionable =
                            format_actionable_http_error(ProviderId::Gemini, 0, &scrubbed);
                        let err = anyhow::anyhow!(actionable);
                        if attempt + 1 >= MAX_PRE_STREAM_ATTEMPTS {
                            return Err(err);
                        }
                        let backoff = retry_backoff_for_attempt(attempt);
                        warn!(
                            turn = turn_index,
                            attempt = attempt + 1,
                            backoff_ms = backoff.as_millis() as u64,
                            error = %scrubbed,
                            "transient Gemini Native transport error; backing off and retrying"
                        );
                        last_err = Some(err);
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                telemetry.total_ms = elapsed_ms(started_at);
                                return Ok(CuaStreamOutcome::Cancelled {
                                    partial_content: String::new(),
                                    telemetry,
                                    emitted_commands: Vec::new(),
                                });
                            }
                            _ = tokio::time::sleep(backoff) => {}
                        }
                    }
                }
            }
            return Err(
                last_err.unwrap_or_else(|| anyhow::anyhow!("Gemini Native CUA retry exhausted"))
            );
        };

        let mut byte_stream = response.bytes_stream();
        let mut sse_buffer = Vec::<u8>::with_capacity(4096);
        let mut accumulated = String::with_capacity(256);
        let mut finish_reason: Option<String> = None;
        let mut truncated = false;

        loop {
            let next_chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    telemetry.total_ms = elapsed_ms(started_at);
                    let emitted = collect_lines(&accumulated);
                    return Ok(CuaStreamOutcome::Cancelled {
                        partial_content: accumulated,
                        telemetry,
                        emitted_commands: emitted,
                    });
                }
                item = byte_stream.next() => item,
            };
            let Some(chunk_res) = next_chunk else {
                break;
            };
            let chunk = chunk_res.map_err(|err| {
                let scrubbed = redact_secrets(&err.to_string(), self.api_key.expose());
                anyhow::anyhow!("Gemini Native SSE stream read error: {scrubbed}")
            })?;
            sse_buffer.extend_from_slice(&chunk);

            while let Some(newline_pos) = sse_buffer.iter().position(|&b| b == b'\n') {
                let mut line_bytes = sse_buffer.drain(..=newline_pos).collect::<Vec<u8>>();
                while matches!(line_bytes.last(), Some(b'\n' | b'\r')) {
                    line_bytes.pop();
                }
                if line_bytes.is_empty() {
                    continue;
                }
                let line = String::from_utf8_lossy(&line_bytes);
                let trimmed = line.trim();
                let Some(data_str) = trimmed.strip_prefix("data:").map(str::trim) else {
                    continue;
                };
                if data_str.is_empty() || data_str == "[DONE]" {
                    continue;
                }
                process_gemini_sse_payload(
                    data_str,
                    started_at,
                    &mut telemetry,
                    &mut accumulated,
                    &mut finish_reason,
                    &mut truncated,
                    sink,
                )
                .await?;
            }
        }

        if !sse_buffer.is_empty() {
            let line = String::from_utf8_lossy(&sse_buffer);
            if let Some(data_str) = line.trim().strip_prefix("data:").map(str::trim) {
                if !data_str.is_empty() && data_str != "[DONE]" {
                    process_gemini_sse_payload(
                        data_str,
                        started_at,
                        &mut telemetry,
                        &mut accumulated,
                        &mut finish_reason,
                        &mut truncated,
                        sink,
                    )
                    .await?;
                }
            }
        }

        telemetry.total_ms = elapsed_ms(started_at);
        if telemetry.first_line_ms.is_none() && !accumulated.trim().is_empty() {
            telemetry.first_line_ms = Some(telemetry.total_ms);
        }

        debug!(
            turn = turn_index,
            ttft_ms = ?telemetry.ttft_ms,
            total_ms = telemetry.total_ms,
            prompt_tokens = telemetry.prompt_tokens,
            cached_tokens = telemetry.cached_tokens,
            completion_tokens = telemetry.completion_tokens,
            reasoning_tokens = telemetry.reasoning_tokens,
            ?finish_reason,
            truncated,
            "Gemini Native CUA turn stream finished"
        );

        let emitted_commands = collect_lines(&accumulated);
        Ok(CuaStreamOutcome::Completed {
            raw_content: accumulated,
            telemetry,
            truncated,
            finish_reason,
            emitted_commands,
        })
    }
}

/// Version-aware Gemini `thinkingConfig`:
/// - `gemini-2.*` -> `thinkingBudget: 0` (fast) or `1024` (when thinking requested)
/// - `gemini-3.*` -> `thinkingLevel: "MINIMAL"` (fast) or `"LOW"`
/// - `gemini-4.*` -> `thinkingLevel: "LOW"` (fast) or `"MEDIUM"`
pub fn versioned_thinking_config(model: &str, enable_thinking: bool) -> Option<Value> {
    let lower = model.trim().to_ascii_lowercase();
    let slug = lower.trim_start_matches("models/").rsplit('/').next().unwrap_or(&lower);
    if slug.starts_with("gemini-2.") || slug.starts_with("gemini-2-") {
        let budget = if enable_thinking { 1024 } else { 0 };
        Some(json!({ "thinkingBudget": budget }))
    } else if slug.starts_with("gemini-3.") || slug.starts_with("gemini-3-") {
        let level = if enable_thinking { "LOW" } else { "MINIMAL" };
        Some(json!({ "thinkingLevel": level }))
    } else if slug.starts_with("gemini-4.") || slug.starts_with("gemini-4-") {
        let level = if enable_thinking { "MEDIUM" } else { "LOW" };
        Some(json!({ "thinkingLevel": level }))
    } else {
        None
    }
}

fn convert_content_to_gemini_parts(content: Option<&Value>) -> Value {
    let Some(val) = content else {
        return json!([]);
    };
    if let Some(text) = val.as_str() {
        return json!([{ "text": text }]);
    }
    if let Some(parts) = val.as_array() {
        let mut out = Vec::with_capacity(parts.len());
        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = part.get("text").and_then(Value::as_str) {
                        out.push(json!({ "text": t }));
                    }
                }
                Some("image_url") => {
                    if let Some(url) = part.pointer("/image_url/url").and_then(Value::as_str) {
                        if let Some((mime_type, b64)) = parse_data_url(url) {
                            out.push(json!({
                                "inline_data": {
                                    "mime_type": mime_type,
                                    "data": b64,
                                }
                            }));
                        }
                    }
                }
                _ => {}
            }
        }
        return Value::Array(out);
    }
    json!([])
}

fn parse_data_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("data:")?;
    let (header, data) = rest.split_once(',')?;
    let media_type = header.strip_suffix(";base64")?;
    Some((media_type, data))
}

async fn process_gemini_sse_payload<S>(
    data_str: &str,
    started_at: Instant,
    telemetry: &mut CuaTurnTelemetry,
    accumulated: &mut String,
    finish_reason: &mut Option<String>,
    truncated: &mut bool,
    sink: &mut S,
) -> Result<()>
where
    S: CuaDeltaSink + ?Sized,
{
    let payload: Value = serde_json::from_str(data_str)
        .with_context(|| "invalid JSON chunk in Gemini Native SSE stream")?;

    if let Some(err_msg) = payload.pointer("/error/message").and_then(Value::as_str) {
        anyhow::bail!("Gemini Native SSE error: {err_msg}");
    }

    if let Some(usage) = payload.get("usageMetadata") {
        if let Some(pt) = usage.get("promptTokenCount").and_then(Value::as_u64) {
            telemetry.prompt_tokens = pt as u32;
        }
        if let Some(ct) = usage.get("candidatesTokenCount").and_then(Value::as_u64) {
            telemetry.completion_tokens = ct as u32;
        }
        if let Some(cached) = usage.get("cachedContentTokenCount").and_then(Value::as_u64) {
            telemetry.cached_tokens = cached as u32;
        }
        if let Some(thoughts) = usage.get("thoughtsTokenCount").and_then(Value::as_u64) {
            telemetry.reasoning_tokens = thoughts as u32;
        }
    }

    if let Some(candidate) = payload.pointer("/candidates/0") {
        if let Some(parts) = candidate.pointer("/content/parts").and_then(Value::as_array) {
            for part in parts {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        let now_ms = elapsed_ms(started_at);
                        if telemetry.ttft_ms.is_none() {
                            telemetry.ttft_ms = Some(now_ms);
                        }
                        telemetry.chunk_count += 1;
                        accumulated.push_str(text);
                        if telemetry.first_line_ms.is_none() && accumulated.contains('\n') {
                            telemetry.first_line_ms = Some(now_ms);
                        }
                        sink.on_delta(text).await?;
                    }
                }
            }
        }
        if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
            if !reason.is_empty() {
                *finish_reason = Some(reason.to_owned());
                if reason.eq_ignore_ascii_case("MAX_TOKENS") {
                    *truncated = true;
                }
            }
        }
    }

    Ok(())
}

fn collect_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn elapsed_ms(started_at: Instant) -> f64 {
    started_at.elapsed().as_secs_f64() * 1_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use sky_bridge_server_kit::lanes::FnDeltaSink;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn versioned_thinking_config_and_headroom_match_gemini_generations() {
        let g2 = GeminiNativeCuaClient::with_params(
            "http://127.0.0.1:9/models/gemini-2.5-flash:streamGenerateContent?alt=sse".into(),
            SecretApiKey::new("test_key"),
            "gemini-2.5-flash".into(),
        )
        .unwrap();
        let b2 = g2.build_request_body(
            vec![
                json!({"role": "system", "content": "Output og"}),
                json!({
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "Click"},
                        {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,/9j/4AAQ"}}
                    ]
                }),
            ],
            false,
        );
        assert_eq!(
            b2.pointer("/generationConfig/thinkingConfig/thinkingBudget"),
            Some(&json!(0))
        );
        assert_eq!(b2.pointer("/generationConfig/maxOutputTokens"), Some(&json!(512 + 2048)));
        assert_eq!(
            b2.pointer("/systemInstruction/parts/0/text"),
            Some(&json!("Output og"))
        );
        assert_eq!(
            b2.pointer("/contents/0/parts/1/inline_data/mime_type"),
            Some(&json!("image/jpeg"))
        );
        assert_eq!(
            b2.pointer("/contents/0/parts/1/inline_data/data"),
            Some(&json!("/9j/4AAQ"))
        );

        let g3 = GeminiNativeCuaClient::with_params(
            "http://127.0.0.1:9/models/gemini-3.5-flash-lite:streamGenerateContent?alt=sse".into(),
            SecretApiKey::new("test_key"),
            "gemini-3.5-flash-lite".into(),
        )
        .unwrap();
        let b3 = g3.build_request_body(vec![json!({"role": "user", "content": "hi"})], false);
        assert_eq!(
            b3.pointer("/generationConfig/thinkingConfig/thinkingLevel"),
            Some(&json!("MINIMAL"))
        );
        assert_eq!(b3.pointer("/generationConfig/maxOutputTokens"), Some(&json!(2560)));

        let g4 = GeminiNativeCuaClient::with_params(
            "http://127.0.0.1:9/models/gemini-4.0-flash:streamGenerateContent?alt=sse".into(),
            SecretApiKey::new("test_key"),
            "gemini-4.0-flash".into(),
        )
        .unwrap();
        let b4 = g4.build_request_body(vec![json!({"role": "user", "content": "hi"})], false);
        assert_eq!(
            b4.pointer("/generationConfig/thinkingConfig/thinkingLevel"),
            Some(&json!("LOW"))
        );
        assert_eq!(b4.pointer("/generationConfig/maxOutputTokens"), Some(&json!(2560)));
    }

    #[tokio::test]
    async fn gemini_retries_http_400_by_dropping_thinking_and_flags_max_tokens() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_srv = attempts.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let n = attempts_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let bytes_read = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..bytes_read]);
                    assert!(req.to_ascii_lowercase().contains("x-goog-api-key: test_gem_key"));

                    if n == 1 {
                        assert!(req.contains("thinkingConfig"));
                        let body = "{\"error\":{\"message\":\"Unknown name thinkingConfig\"}}";
                        let resp = format!(
                            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = socket.write_all(resp.as_bytes()).await;
                    } else {
                        assert!(
                            !req.contains("thinkingConfig"),
                            "retry must drop thinkingConfig"
                        );
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                        let _ = socket.write_all(head.as_bytes()).await;
                        let events = [
                            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"internal thought\",\"thought\":true},{\"text\":\"move500,500\\nclick\"}]}}]}\n\n",
                            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" left\\nmove99\"}]},\"finishReason\":\"MAX_TOKENS\"}],\"usageMetadata\":{\"promptTokenCount\":900,\"candidatesTokenCount\":512,\"cachedContentTokenCount\":300,\"thoughtsTokenCount\":120}}\n\n",
                        ];
                        for ev in events {
                            let _ = socket.write_all(ev.as_bytes()).await;
                            let _ = socket.flush().await;
                        }
                    }
                    let _ = socket.flush().await;
                });
            }
        });

        let client = GeminiNativeCuaClient::with_params(
            format!("http://{addr}/v1beta/models/gemini-3.5-flash-lite:streamGenerateContent?alt=sse"),
            SecretApiKey::new("test_gem_key"),
            "gemini-3.5-flash-lite".into(),
        )
        .unwrap();
        let frame = CuaFrameInput {
            width: 1000,
            height: 600,
            capture_ntp_ms: 2000,
            jpeg_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
        };

        let mut received = Vec::new();
        let mut sink = FnDeltaSink(|d: &str| {
            received.push(d.to_owned());
            Ok(())
        });
        let outcome = client
            .stream_turn(
                1,
                &frame,
                vec![json!({"role": "user", "content": "click"})],
                false,
                CancellationToken::new(),
                &mut sink,
            )
            .await
            .unwrap();

        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        match outcome {
            CuaStreamOutcome::Completed {
                raw_content,
                telemetry,
                truncated,
                finish_reason,
                ..
            } => {
                assert_eq!(raw_content, "move500,500\nclick left\nmove99");
                assert!(truncated);
                assert_eq!(finish_reason.as_deref(), Some("MAX_TOKENS"));
                assert_eq!(telemetry.prompt_tokens, 900);
                assert_eq!(telemetry.completion_tokens, 512);
                assert_eq!(telemetry.cached_tokens, 300);
                assert_eq!(telemetry.reasoning_tokens, 120);
            }
            CuaStreamOutcome::Cancelled { .. } => panic!("unexpected cancel"),
        }
    }
}
