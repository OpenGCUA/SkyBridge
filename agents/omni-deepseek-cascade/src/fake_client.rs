//! Zero-key offline scripted CUA client (`fake:demo`) for smoke testing, UI onboarding, and CI.
//!
//! Emits a safe, deterministic non-destructive sequence (`sleep 100` on turn 1, `finish` on turn 2+)
//! without making any network requests or requiring API keys.

use crate::config::AgentServerConfig;
use anyhow::Result;
use serde_json::{json, Value};
use sky_bridge_server_kit::lanes::{
    CuaDeltaSink, CuaFrameInput, CuaStreamOutcome, CuaTurnTelemetry,
};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub struct FakeCuaClient {
    model: String,
    scripted_turns: Vec<String>,
    chunk_delay: Duration,
}

impl FakeCuaClient {
    pub fn new(config: &AgentServerConfig) -> Self {
        let model = if config.cua_model.trim().is_empty() {
            "demo".to_owned()
        } else {
            config.cua_model.clone()
        };
        Self::with_model(model)
    }

    pub fn with_model(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            scripted_turns: vec!["sleep 100\n".to_owned(), "finish\n".to_owned()],
            chunk_delay: Duration::from_millis(5),
        }
    }

    pub fn with_script(model: impl Into<String>, scripted_turns: Vec<String>) -> Self {
        Self {
            model: model.into(),
            scripted_turns,
            chunk_delay: Duration::ZERO,
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn endpoint_url(&self) -> &str {
        "fake://offline-demo"
    }

    pub fn build_request_body(&self, messages: Vec<Value>, enable_thinking: bool) -> Value {
        json!({
            "model": self.model,
            "provider": "fake",
            "enable_thinking": enable_thinking,
            "message_count": messages.len(),
        })
    }

    pub async fn stream_turn<S>(
        &self,
        turn_index: usize,
        frame: &CuaFrameInput,
        _messages: Vec<Value>,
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

        if !self.chunk_delay.is_zero() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    telemetry.total_ms = started_at.elapsed().as_secs_f64() * 1_000.0;
                    return Ok(CuaStreamOutcome::Cancelled {
                        partial_content: String::new(),
                        telemetry,
                        emitted_commands: Vec::new(),
                    });
                }
                _ = tokio::time::sleep(self.chunk_delay) => {}
            }
        }

        if cancel.is_cancelled() {
            telemetry.total_ms = started_at.elapsed().as_secs_f64() * 1_000.0;
            return Ok(CuaStreamOutcome::Cancelled {
                partial_content: String::new(),
                telemetry,
                emitted_commands: Vec::new(),
            });
        }

        let idx = turn_index.saturating_sub(1);
        let script = self
            .scripted_turns
            .get(idx)
            .cloned()
            .unwrap_or_else(|| "finish\n".to_owned());

        let now_ms = started_at.elapsed().as_secs_f64() * 1_000.0;
        telemetry.ttft_ms = Some(now_ms);
        telemetry.first_line_ms = Some(now_ms);
        telemetry.chunk_count = 1;
        telemetry.prompt_tokens = 64;
        telemetry.completion_tokens = script.split_whitespace().count().max(1) as u32;

        sink.on_delta(&script).await?;
        telemetry.total_ms = started_at.elapsed().as_secs_f64() * 1_000.0;

        let emitted_commands: Vec<String> = script
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();

        Ok(CuaStreamOutcome::Completed {
            raw_content: script,
            telemetry,
            truncated: false,
            finish_reason: Some("stop".to_owned()),
            emitted_commands,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sky_bridge_server_kit::lanes::FnDeltaSink;

    #[tokio::test]
    async fn fake_client_streams_safe_scripted_turns_without_network() {
        let client = FakeCuaClient::with_model("demo");
        let frame = CuaFrameInput {
            width: 640,
            height: 360,
            capture_ntp_ms: 1_000,
            jpeg_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
        };

        let mut chunks_t1 = Vec::new();
        let mut sink_t1 = FnDeltaSink(|d: &str| {
            chunks_t1.push(d.to_owned());
            Ok(())
        });
        let out1 = client
            .stream_turn(1, &frame, Vec::new(), CancellationToken::new(), &mut sink_t1)
            .await
            .unwrap();
        match out1 {
            CuaStreamOutcome::Completed {
                raw_content,
                truncated,
                finish_reason,
                emitted_commands,
                ..
            } => {
                assert_eq!(raw_content, "sleep 100\n");
                assert!(!truncated);
                assert_eq!(finish_reason.as_deref(), Some("stop"));
                assert_eq!(emitted_commands, vec!["sleep 100"]);
            }
            CuaStreamOutcome::Cancelled { .. } => panic!("unexpected cancel"),
        }

        let mut chunks_t2 = Vec::new();
        let mut sink_t2 = FnDeltaSink(|d: &str| {
            chunks_t2.push(d.to_owned());
            Ok(())
        });
        let out2 = client
            .stream_turn(2, &frame, Vec::new(), CancellationToken::new(), &mut sink_t2)
            .await
            .unwrap();
        assert_eq!(out2.raw_content(), "finish\n");
        assert!(!out2.is_truncated());
    }
}
