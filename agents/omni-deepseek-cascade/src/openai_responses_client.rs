//! Native OpenAI Responses API (`POST https://api.openai.com/v1/responses`) streaming CUA client.
//!
//! Sends stateless (`store: false`) multimodal `input` items with `input_image` data URLs,
//! `max_output_tokens`, and `stream: true`, streaming `response.output_text.delta` chunks directly
//! into `CuaDeltaSink` and flagging `response.incomplete` as `truncated: true`.

use crate::config::{redact_secrets, AgentServerConfig, SecretApiKey};
use crate::providers::{normalize_openai_responses_url, ProviderId};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};
use sky_bridge_server_kit::lanes::{
    format_actionable_http_error, CuaDeltaSink, CuaFrameInput, CuaStreamOutcome, CuaTurnTelemetry,
};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

const MAX_PRE_STREAM_ATTEMPTS: usize = 6;
const RETRY_BACKOFF_SCHEDULE_MS: [u64; 5] = [400, 900, 1600, 2600, 4000];

fn retry_backoff_for_attempt(attempt: usize) -> Duration {
    let ms = RETRY_BACKOFF_SCHEDULE_MS
        .get(attempt)
        .copied()
        .unwrap_or(4000);
    Duration::from_millis(ms)
}

#[derive(Clone)]
pub struct OpenAiResponsesCuaClient {
    http: reqwest::Client,
    endpoint_url: String,
    api_key: SecretApiKey,
    model: String,
}

impl OpenAiResponsesCuaClient {
    pub fn new(config: &AgentServerConfig) -> Result<Self> {
        let endpoint = normalize_openai_responses_url(config.cua_http_url());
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
            .context("failed to build rustls reqwest client for OpenAI Responses CUA")?;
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

    /// Convert OpenAI chat-completions `messages` into a native `/v1/responses` streaming body.
    pub fn build_request_body(&self, openai_messages: Vec<Value>, enable_thinking: bool) -> Value {
        let mut instructions_parts = Vec::new();
        let mut input_items = Vec::with_capacity(openai_messages.len());

        for msg in openai_messages {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            if role == "system" {
                if let Some(text) = msg.get("content").and_then(Value::as_str) {
                    if !text.trim().is_empty() {
                        instructions_parts.push(text.to_owned());
                    }
                }
                continue;
            }
            if role == "assistant" {
                let text = extract_plain_text(msg.get("content"));
                input_items.push(json!({
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": text }]
                }));
                continue;
            }
            let content_parts = convert_user_content_to_responses_parts(msg.get("content"));
            input_items.push(json!({
                "role": "user",
                "content": content_parts,
            }));
        }

        let max_output_tokens = if enable_thinking { 2048 } else { 512 };
        let mut body = json!({
            "model": self.model,
            "input": input_items,
            "stream": true,
            "store": false,
            "max_output_tokens": max_output_tokens,
        });
        if !instructions_parts.is_empty() {
            body["instructions"] = json!(instructions_parts.join("\n\n"));
        }

        if is_openai_reasoning_model(&self.model) {
            if enable_thinking {
                body["reasoning"] = json!({ "effort": "low" });
            } else {
                body["reasoning"] = json!({ "effort": "none" });
                body["temperature"] = json!(0.0);
            }
        } else {
            body["temperature"] = json!(0.0);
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
            let auth_val = HeaderValue::from_str(&format!("Bearer {}", self.api_key.expose()))
                .context("invalid characters in OPENAI_API_KEY header")?;
            headers.insert(AUTHORIZATION, auth_val);
        }

        let body = self.build_request_body(messages, enable_thinking);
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
                        let is_retryable =
                            code == 429 || code == 408 || status.is_server_error();
                        let actionable =
                            format_actionable_http_error(ProviderId::OpenAi, code, &scrubbed);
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
                            "transient OpenAI Responses HTTP status; backing off and retrying"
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
                            format_actionable_http_error(ProviderId::OpenAi, 0, &scrubbed);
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
                            "transient OpenAI Responses transport error; backing off and retrying"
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
            return Err(last_err
                .unwrap_or_else(|| anyhow::anyhow!("OpenAI Responses CUA retry exhausted")));
        };

        let mut byte_stream = response.bytes_stream();
        let mut sse_buffer = Vec::<u8>::with_capacity(4096);
        let mut accumulated = String::with_capacity(256);
        let mut finish_reason: Option<String> = None;
        let mut truncated = false;
        let mut saw_done = false;

        while !saw_done {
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
                anyhow::anyhow!("OpenAI Responses SSE stream read error: {scrubbed}")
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
                if data_str.is_empty() {
                    continue;
                }
                if data_str == "[DONE]" {
                    saw_done = true;
                    break;
                }
                if process_responses_sse_payload(
                    data_str,
                    started_at,
                    &mut telemetry,
                    &mut accumulated,
                    &mut finish_reason,
                    &mut truncated,
                    sink,
                )
                .await?
                {
                    saw_done = true;
                    break;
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
            "OpenAI Responses CUA turn stream finished"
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

fn extract_plain_text(content: Option<&Value>) -> String {
    let Some(val) = content else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = val.as_array() {
        return arr
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

fn convert_user_content_to_responses_parts(content: Option<&Value>) -> Value {
    let Some(val) = content else {
        return json!([]);
    };
    if let Some(text) = val.as_str() {
        return json!([{ "type": "input_text", "text": text }]);
    }
    if let Some(parts) = val.as_array() {
        let mut out = Vec::with_capacity(parts.len());
        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = part.get("text").and_then(Value::as_str) {
                        out.push(json!({ "type": "input_text", "text": t }));
                    }
                }
                Some("image_url") => {
                    if let Some(url) = part.pointer("/image_url/url").and_then(Value::as_str) {
                        out.push(json!({
                            "type": "input_image",
                            "image_url": url,
                        }));
                    }
                }
                _ => {}
            }
        }
        return Value::Array(out);
    }
    json!([])
}

/// Returns `Ok(true)` when a terminal event (`response.completed` or `response.incomplete`) arrives.
async fn process_responses_sse_payload<S>(
    data_str: &str,
    started_at: Instant,
    telemetry: &mut CuaTurnTelemetry,
    accumulated: &mut String,
    finish_reason: &mut Option<String>,
    truncated: &mut bool,
    sink: &mut S,
) -> Result<bool>
where
    S: CuaDeltaSink + ?Sized,
{
    let payload: Value = serde_json::from_str(data_str)
        .with_context(|| "invalid JSON chunk in OpenAI Responses SSE stream")?;
    let event_type = payload.get("type").and_then(Value::as_str).unwrap_or("");

    match event_type {
        "response.output_text.delta" => {
            if let Some(delta) = payload.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    let now_ms = elapsed_ms(started_at);
                    if telemetry.ttft_ms.is_none() {
                        telemetry.ttft_ms = Some(now_ms);
                    }
                    telemetry.chunk_count += 1;
                    accumulated.push_str(delta);
                    if telemetry.first_line_ms.is_none() && accumulated.contains('\n') {
                        telemetry.first_line_ms = Some(now_ms);
                    }
                    sink.on_delta(delta).await?;
                }
            }
        }
        "response.completed" => {
            extract_responses_usage(&payload, telemetry);
            *finish_reason = Some("completed".to_owned());
            *truncated = false;
            return Ok(true);
        }
        "response.incomplete" => {
            extract_responses_usage(&payload, telemetry);
            let reason = payload
                .pointer("/response/incomplete_details/reason")
                .and_then(Value::as_str)
                .unwrap_or("max_output_tokens");
            *finish_reason = Some(reason.to_owned());
            *truncated = true;
            return Ok(true);
        }
        "response.failed" | "error" => {
            let msg = payload
                .pointer("/response/error/message")
                .or_else(|| payload.pointer("/error/message"))
                .or_else(|| payload.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown OpenAI Responses SSE error");
            anyhow::bail!("OpenAI Responses SSE error: {msg}");
        }
        _ => {}
    }

    Ok(false)
}

fn extract_responses_usage(payload: &Value, telemetry: &mut CuaTurnTelemetry) {
    let Some(usage) = payload
        .pointer("/response/usage")
        .or_else(|| payload.get("usage"))
    else {
        return;
    };
    if let Some(it) = usage.get("input_tokens").and_then(Value::as_u64) {
        telemetry.prompt_tokens = it as u32;
    }
    if let Some(ot) = usage.get("output_tokens").and_then(Value::as_u64) {
        telemetry.completion_tokens = ot as u32;
    }
    if let Some(ct) = usage
        .pointer("/input_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
    {
        telemetry.cached_tokens = ct as u32;
    }
    if let Some(rt) = usage
        .pointer("/output_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
    {
        telemetry.reasoning_tokens = rt as u32;
    }
}

fn is_openai_reasoning_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let slug = lower.rsplit('/').next().unwrap_or(&lower);
    slug.starts_with("gpt-5")
        || slug.starts_with("gpt-6")
        || slug.starts_with("o1")
        || slug.starts_with("o3")
        || slug.starts_with("o4")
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
    fn builds_stateless_openai_responses_request_with_input_image() {
        let client = OpenAiResponsesCuaClient::with_params(
            "https://api.openai.com/v1/responses".into(),
            SecretApiKey::new("sk-test"),
            "gpt-6-luna".into(),
        )
        .unwrap();

        let body = client.build_request_body(
            vec![
                json!({"role": "system", "content": "Output og commands"}),
                json!({
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "Click center"},
                        {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,/9j/4AAQ"}}
                    ]
                }),
                json!({"role": "assistant", "content": "move500,300\nclick left"}),
            ],
            false,
        );

        assert_eq!(body["model"], "gpt-6-luna");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_output_tokens"], 512);
        assert_eq!(body["instructions"], "Output og commands");
        assert_eq!(body["reasoning"]["effort"], "none");
        assert_eq!(body["input"][0]["role"], "user");
        assert_eq!(body["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(body["input"][0]["content"][1]["type"], "input_image");
        assert_eq!(
            body["input"][0]["content"][1]["image_url"],
            "data:image/jpeg;base64,/9j/4AAQ"
        );
        assert_eq!(body["input"][1]["role"], "assistant");
        assert_eq!(body["input"][1]["content"][0]["type"], "output_text");
    }

    #[tokio::test]
    async fn streams_openai_responses_completed_and_incomplete_truncation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let turn_num = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let turn_srv = turn_num.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let n = turn_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = socket.read(&mut buf).await;
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                    let _ = socket.write_all(head.as_bytes()).await;
                    let events: &[&str] = if n == 1 {
                        &[
                            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"move420,210\\n\"}\n\n",
                            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"click left\\n\"}\n\n",
                            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1400,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":1100},\"output_tokens_details\":{\"reasoning_tokens\":0}}}}\n\n",
                        ]
                    } else {
                        &[
                            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"move100,200\\nmove30\"}\n\n",
                            "event: response.incomplete\ndata: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":1500,\"output_tokens\":512}}}\n\n",
                        ]
                    };
                    for ev in events {
                        let _ = socket.write_all(ev.as_bytes()).await;
                        let _ = socket.flush().await;
                    }
                });
            }
        });

        let client = OpenAiResponsesCuaClient::with_params(
            format!("http://{addr}/v1/responses"),
            SecretApiKey::new("sk-test-key"),
            "gpt-6-luna".into(),
        )
        .unwrap();
        let frame = CuaFrameInput {
            width: 1024,
            height: 640,
            capture_ntp_ms: 1000,
            jpeg_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
        };

        let mut deltas = Vec::new();
        let mut sink = FnDeltaSink(|d: &str| {
            deltas.push(d.to_owned());
            Ok(())
        });
        let out1 = client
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
        match out1 {
            CuaStreamOutcome::Completed {
                raw_content,
                telemetry,
                truncated,
                finish_reason,
                ..
            } => {
                assert_eq!(raw_content, "move420,210\nclick left\n");
                assert!(!truncated);
                assert_eq!(finish_reason.as_deref(), Some("completed"));
                assert_eq!(telemetry.prompt_tokens, 1400);
                assert_eq!(telemetry.cached_tokens, 1100);
                assert_eq!(telemetry.completion_tokens, 10);
            }
            CuaStreamOutcome::Cancelled { .. } => panic!("unexpected cancel"),
        }

        let mut sink2 = FnDeltaSink(|_d: &str| Ok(()));
        let out2 = client
            .stream_turn(
                2,
                &frame,
                vec![json!({"role": "user", "content": "click"})],
                false,
                CancellationToken::new(),
                &mut sink2,
            )
            .await
            .unwrap();
        assert!(out2.is_truncated());
        assert_eq!(out2.finish_reason(), Some("max_output_tokens"));
        assert_eq!(out2.raw_content(), "move100,200\nmove30");
    }
}
