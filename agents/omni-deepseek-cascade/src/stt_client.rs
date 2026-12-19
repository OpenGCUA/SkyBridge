//! Pluggable Speech-to-Text (`SttProvider`) backends powered by `sky_bridge_server_kit::lanes::encode_wav_pcm16k`.
//!
//! Backends:
//! - [`DeepSeekAsrSttClient`]: `POST https://api.deepseek.com/tools/asr` multipart audio using `DEEPSEEK_API_KEY`.
//! - [`OpenAiMultipartSttClient`]: `POST .../audio/transcriptions` multipart `file` + `model` (serves both
//!   OpenAI `gpt-4o-mini-transcribe` and loopback `whisper-local` at `SKY_BRIDGE_STT_URL` with optional bearer auth).
//! - [`GeminiInlineWavSttClient`]: `POST .../models/gemini-3.5-flash-lite:generateContent` with inline `audio/wav` base64.

use crate::config::{redact_secrets, AgentServerConfig, SecretApiKey};
use crate::providers::{
    ProviderId, SttBackendKind, VoiceProtocol, DEFAULT_DEEPSEEK_ASR_URL,
    DEFAULT_GEMINI_NATIVE_BASE_URL, DEFAULT_GEMINI_STT_MODEL, DEFAULT_OPENAI_STT_MODEL,
    DEFAULT_OPENAI_TRANSCRIPTIONS_URL,
};
use anyhow::{Context, Result};
use async_trait::async_trait;
use base64::Engine;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};
use sky_bridge_server_kit::lanes::{
    encode_wav_pcm16k, format_actionable_http_error, SttProvider,
};
use std::sync::Arc;
use std::time::Duration;

fn build_stt_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(30))
        .build()
        .context("failed to build reqwest client for STT")
}

/// Build an RFC 2046 `multipart/form-data` payload containing one WAV file part plus text fields.
pub fn build_multipart_wav_body(
    boundary: &str,
    file_field: &str,
    filename: &str,
    wav_bytes: &[u8],
    extra_fields: &[(&str, &str)],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);
    for (name, value) in extra_fields {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{file_field}\"; filename=\"{filename}\"\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(b"Content-Type: audio/wav\r\n\r\n");
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

/// Extract transcript text from JSON (`{"text":...}`, `{"transcript":...}`, `{"data":{"text":...}}`)
/// or plain text responses.
pub fn parse_transcript_response(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        if let Some(text) = val
            .get("text")
            .or_else(|| val.get("transcript"))
            .or_else(|| val.pointer("/data/text"))
            .or_else(|| val.pointer("/data/transcript"))
            .or_else(|| val.pointer("/result/text"))
            .and_then(Value::as_str)
        {
            return text.trim().to_owned();
        }
        return String::new();
    }
    trimmed.to_owned()
}

/// DeepSeek Direct ASR (`POST https://api.deepseek.com/tools/asr`) reusing `DEEPSEEK_API_KEY`.
#[derive(Clone)]
pub struct DeepSeekAsrSttClient {
    http: reqwest::Client,
    endpoint_url: String,
    api_key: SecretApiKey,
}

impl DeepSeekAsrSttClient {
    pub fn new(endpoint_url: Option<String>, api_key: SecretApiKey) -> Result<Self> {
        Ok(Self {
            http: build_stt_http_client()?,
            endpoint_url: endpoint_url
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_DEEPSEEK_ASR_URL.to_owned()),
            api_key,
        })
    }
}

#[async_trait]
impl SttProvider for DeepSeekAsrSttClient {
    fn name(&self) -> &str {
        "deepseek_asr"
    }

    async fn transcribe_pcm16k(&self, pcm_16k: &[i16]) -> Result<String> {
        if pcm_16k.is_empty() {
            return Ok(String::new());
        }
        let wav = encode_wav_pcm16k(pcm_16k);
        let boundary = format!("----SkyBridgeBoundary{}", uuid::Uuid::new_v4().simple());
        let body = build_multipart_wav_body(&boundary, "file", "utterance.wav", &wav, &[]);

        let mut headers = HeaderMap::with_capacity(2);
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))?,
        );
        if !self.api_key.is_empty() {
            headers.insert(
                AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {}", self.api_key.expose()))
                    .context("invalid characters in DEEPSEEK_API_KEY")?,
            );
        }

        let resp = self
            .http
            .post(&self.endpoint_url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|err| {
                let scrubbed = redact_secrets(&err.to_string(), self.api_key.expose());
                anyhow::anyhow!(format_actionable_http_error(ProviderId::DeepSeek, 0, &scrubbed))
            })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let scrubbed = redact_secrets(&text, self.api_key.expose());
            anyhow::bail!(format_actionable_http_error(
                ProviderId::DeepSeek,
                status.as_u16(),
                &scrubbed
            ));
        }
        Ok(parse_transcript_response(&text))
    }
}

/// OpenAI-compatible multipart `/audio/transcriptions` client serving BOTH OpenAI
/// (`gpt-4o-mini-transcribe`) and loopback `whisper-local` (`SKY_BRIDGE_STT_URL`).
#[derive(Clone)]
pub struct OpenAiMultipartSttClient {
    http: reqwest::Client,
    endpoint_url: String,
    api_key: SecretApiKey,
    model: String,
    provider_for_errors: ProviderId,
}

impl OpenAiMultipartSttClient {
    pub fn new(
        endpoint_url: Option<String>,
        api_key: SecretApiKey,
        model: Option<String>,
        provider_for_errors: ProviderId,
    ) -> Result<Self> {
        Ok(Self {
            http: build_stt_http_client()?,
            endpoint_url: endpoint_url
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_OPENAI_TRANSCRIPTIONS_URL.to_owned()),
            api_key,
            model: model
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_OPENAI_STT_MODEL.to_owned()),
            provider_for_errors,
        })
    }
}

#[async_trait]
impl SttProvider for OpenAiMultipartSttClient {
    fn name(&self) -> &str {
        if self.provider_for_errors == ProviderId::Local {
            "whisper_local"
        } else {
            "openai_transcribe"
        }
    }

    async fn transcribe_pcm16k(&self, pcm_16k: &[i16]) -> Result<String> {
        if pcm_16k.is_empty() {
            return Ok(String::new());
        }
        let wav = encode_wav_pcm16k(pcm_16k);
        let boundary = format!("----SkyBridgeBoundary{}", uuid::Uuid::new_v4().simple());
        let body = build_multipart_wav_body(
            &boundary,
            "file",
            "utterance.wav",
            &wav,
            &[("model", &self.model), ("response_format", "json")],
        );

        let mut headers = HeaderMap::with_capacity(2);
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))?,
        );
        if !self.api_key.is_empty() {
            headers.insert(
                AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {}", self.api_key.expose()))
                    .context("invalid characters in STT bearer API key")?,
            );
        }

        let resp = self
            .http
            .post(&self.endpoint_url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|err| {
                let scrubbed = redact_secrets(&err.to_string(), self.api_key.expose());
                anyhow::anyhow!(format_actionable_http_error(
                    self.provider_for_errors,
                    0,
                    &scrubbed
                ))
            })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let scrubbed = redact_secrets(&text, self.api_key.expose());
            anyhow::bail!(format_actionable_http_error(
                self.provider_for_errors,
                status.as_u16(),
                &scrubbed
            ));
        }
        Ok(parse_transcript_response(&text))
    }
}

/// Google Gemini inline `audio/wav` STT client (`POST .../models/gemini-3.5-flash-lite:generateContent`).
#[derive(Clone)]
pub struct GeminiInlineWavSttClient {
    http: reqwest::Client,
    endpoint_url: String,
    api_key: SecretApiKey,
    model: String,
}

impl GeminiInlineWavSttClient {
    pub fn new(
        endpoint_url: Option<String>,
        api_key: SecretApiKey,
        model: Option<String>,
    ) -> Result<Self> {
        let model_name = model
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_GEMINI_STT_MODEL.to_owned());
        let clean_model = model_name.trim().trim_start_matches("models/");
        let endpoint = endpoint_url
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                format!("{DEFAULT_GEMINI_NATIVE_BASE_URL}/models/{clean_model}:generateContent")
            });
        Ok(Self {
            http: build_stt_http_client()?,
            endpoint_url: endpoint,
            api_key,
            model: clean_model.to_owned(),
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }
}

#[async_trait]
impl SttProvider for GeminiInlineWavSttClient {
    fn name(&self) -> &str {
        "gemini_inline_wav"
    }

    async fn transcribe_pcm16k(&self, pcm_16k: &[i16]) -> Result<String> {
        if pcm_16k.is_empty() {
            return Ok(String::new());
        }
        let wav = encode_wav_pcm16k(pcm_16k);
        let audio_b64 = base64::engine::general_purpose::STANDARD.encode(&wav);

        let body = json!({
            "contents": [{
                "role": "user",
                "parts": [
                    {
                        "text": "Transcribe the user's spoken audio verbatim. Output ONLY the spoken transcript with no explanations or formatting. If there is no intelligible speech, output an empty string."
                    },
                    {
                        "inline_data": {
                            "mime_type": "audio/wav",
                            "data": audio_b64,
                        }
                    }
                ]
            }],
            "generationConfig": {
                "temperature": 0.0,
                "maxOutputTokens": 256
            }
        });

        let mut headers = HeaderMap::with_capacity(2);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if !self.api_key.is_empty() {
            headers.insert(
                "x-goog-api-key",
                HeaderValue::from_str(self.api_key.expose())
                    .context("invalid characters in GEMINI_API_KEY header")?,
            );
        }

        let resp = self
            .http
            .post(&self.endpoint_url)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .map_err(|err| {
                let scrubbed = redact_secrets(&err.to_string(), self.api_key.expose());
                anyhow::anyhow!(format_actionable_http_error(ProviderId::Gemini, 0, &scrubbed))
            })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let scrubbed = redact_secrets(&text, self.api_key.expose());
            anyhow::bail!(format_actionable_http_error(
                ProviderId::Gemini,
                status.as_u16(),
                &scrubbed
            ));
        }
        Ok(parse_gemini_generate_content_transcript(&text))
    }
}

pub fn parse_gemini_generate_content_transcript(raw: &str) -> String {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return String::new();
    };
    let Some(parts) = val
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
    else {
        return String::new();
    };
    let mut out = String::new();
    for part in parts {
        if part.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(t) = part.get("text").and_then(Value::as_str) {
            out.push_str(t);
        }
    }
    out.trim().to_owned()
}

/// Construct the configured [`SttProvider`] when `VoiceProtocol::Stt` is active.
pub fn build_stt_provider(config: &AgentServerConfig) -> Result<Option<Arc<dyn SttProvider>>> {
    if config.voice_protocol != VoiceProtocol::Stt {
        return Ok(None);
    }
    let Some(backend) = config.stt_backend else {
        return Ok(None);
    };
    let stt_key = if !config.voice_api_key.is_empty() {
        config.voice_api_key.clone()
    } else {
        config.api_key().clone()
    };
    let provider: Arc<dyn SttProvider> = match backend {
        SttBackendKind::DeepSeekAsr => Arc::new(DeepSeekAsrSttClient::new(
            config.stt_url.clone(),
            stt_key,
        )?),
        SttBackendKind::OpenAiMultipart => {
            let err_provider = if config.stt_url.is_some() {
                ProviderId::Local
            } else {
                ProviderId::OpenAi
            };
            Arc::new(OpenAiMultipartSttClient::new(
                config.stt_url.clone(),
                stt_key,
                Some(config.stt_model.clone()),
                err_provider,
            )?)
        }
        SttBackendKind::GeminiInlineWav => Arc::new(GeminiInlineWavSttClient::new(
            config.stt_url.clone(),
            stt_key,
            Some(config.stt_model.clone()),
        )?),
    };
    Ok(Some(provider))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_json_post(
        response_json: &'static str,
    ) -> (std::net::SocketAddr, Arc<tokio::sync::Mutex<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let cap_srv = captured.clone();

        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                match tokio::time::timeout(Duration::from_millis(80), socket.read(&mut tmp)).await {
                    Ok(Ok(0)) => break,
                    Ok(Ok(n)) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdr = String::from_utf8_lossy(&buf[..hdr_end]).to_ascii_lowercase();
                            let cl = hdr
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok());
                            if let Some(content_len) = cl {
                                if buf.len() >= hdr_end + 4 + content_len {
                                    break;
                                }
                            }
                        }
                    }
                    _ => break,
                }
            }
            *cap_srv.lock().await = buf;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_json.len(),
                response_json
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.flush().await;
        });

        (addr, captured)
    }

    #[tokio::test]
    async fn deepseek_asr_uploads_wav_multipart_with_bearer_and_parses_text() {
        let (addr, captured) = spawn_mock_json_post(r#"{"text":"open calculator"}"#).await;
        let client = DeepSeekAsrSttClient::new(
            Some(format!("http://{addr}/tools/asr")),
            SecretApiKey::new("sk-ds-test-key"),
        )
        .unwrap();
        let pcm = vec![1200i16; 3200];
        let text = client.transcribe_pcm16k(&pcm).await.unwrap();
        assert_eq!(text, "open calculator");

        let raw_req = captured.lock().await;
        let req_str = String::from_utf8_lossy(&raw_req);
        assert!(req_str.to_ascii_lowercase().contains("authorization: bearer sk-ds-test-key"));
        assert!(req_str.contains("multipart/form-data; boundary="));
        assert!(req_str.contains("filename=\"utterance.wav\""));
        assert!(raw_req.windows(4).any(|w| w == b"RIFF"));
        assert!(raw_req.windows(4).any(|w| w == b"WAVE"));
    }

    #[tokio::test]
    async fn openai_multipart_stt_supports_keyless_whisper_local_and_model_field() {
        let (addr, captured) =
            spawn_mock_json_post(r#"{"text":"search weather in San Francisco"}"#).await;
        let client = OpenAiMultipartSttClient::new(
            Some(format!("http://{addr}/v1/audio/transcriptions")),
            SecretApiKey::new(""),
            Some("whisper-local".to_owned()),
            ProviderId::Local,
        )
        .unwrap();
        assert_eq!(client.name(), "whisper_local");
        let pcm = vec![800i16; 1600];
        let text = client.transcribe_pcm16k(&pcm).await.unwrap();
        assert_eq!(text, "search weather in San Francisco");

        let raw_req = captured.lock().await;
        let req_str = String::from_utf8_lossy(&raw_req);
        assert!(!req_str.to_ascii_lowercase().contains("authorization:"));
        assert!(req_str.contains("name=\"model\"\r\n\r\nwhisper-local"));
        assert!(raw_req.windows(4).any(|w| w == b"RIFF"));
    }

    #[tokio::test]
    async fn gemini_inline_wav_stt_sends_base64_audio_wav_and_parses_candidate() {
        let (addr, captured) = spawn_mock_json_post(
            r#"{"candidates":[{"content":{"parts":[{"text":"scroll down please"}]}}]}"#,
        )
        .await;
        let client = GeminiInlineWavSttClient::new(
            Some(format!(
                "http://{addr}/v1beta/models/gemini-3.5-flash-lite:generateContent"
            )),
            SecretApiKey::new("AIzaTestGeminiKey1234"),
            Some("gemini-3.5-flash-lite".to_owned()),
        )
        .unwrap();
        let pcm = vec![1500i16; 1600];
        let text = client.transcribe_pcm16k(&pcm).await.unwrap();
        assert_eq!(text, "scroll down please");

        let raw_req = captured.lock().await;
        let req_str = String::from_utf8_lossy(&raw_req);
        assert!(req_str
            .to_ascii_lowercase()
            .contains("x-goog-api-key: aizatestgeminikey1234"));
        assert!(req_str.contains("\"mime_type\":\"audio/wav\""));
    }
}
