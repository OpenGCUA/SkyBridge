//! Single-source-of-truth provider catalog wrapper built directly on `sky_bridge_server_kit::providers`.
//!
//! Eliminates duplicated provider metadata while adding Demo Server wire-routing helpers for:
//! - Native OpenAI Responses API (`/v1/responses`) with custom-base-URL fallback to `OpenAiCompat`
//! - Native Google Gemini Streaming API (`:streamGenerateContent?alt=sse`) with fallback to `OpenAiCompat`
//! - Independent voice provider pairing (`SKY_BRIDGE_VOICE_PROVIDER`, `SKY_BRIDGE_STT_URL`)
//! - Zero-key offline `ProviderId::Fake` (`fake:demo`)

use serde::{Deserialize, Serialize};

pub use sky_bridge_server_kit::providers::{
    all_presets, preset, resolve_coordinate_space, CoordinateSpace, CuaWireProtocol, ProviderId,
    ProviderPresetSpec, ResolvedCoordSpace, VoiceLaneMode, VoiceProtocol, VoiceProviderId,
    DEFAULT_ANTHROPIC_HTTP_URL, DEFAULT_DASHSCOPE_HTTP_URL, DEFAULT_DASHSCOPE_REALTIME_WS_URL,
    DEFAULT_DEEPSEEK_HTTP_URL, DEFAULT_FAKE_HTTP_URL, DEFAULT_GEMINI_HTTP_URL,
    DEFAULT_GEMINI_LIVE_WS_URL, DEFAULT_LOCAL_HTTP_URL, DEFAULT_OPENAI_HTTP_URL,
    DEFAULT_OPENAI_REALTIME_WS_URL, DEFAULT_OPENROUTER_HTTP_URL,
};

pub const DEFAULT_OPENAI_RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
pub const DEFAULT_GEMINI_NATIVE_BASE_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta";
pub const DEFAULT_DEEPSEEK_ASR_URL: &str = "https://api.deepseek.com/tools/asr";
pub const DEFAULT_OPENAI_TRANSCRIPTIONS_URL: &str =
    "https://api.openai.com/v1/audio/transcriptions";
pub const DEFAULT_DEEPSEEK_STT_MODEL: &str = "deepseek:asr";
pub const DEFAULT_OPENAI_STT_MODEL: &str = "gpt-4o-mini-transcribe";
pub const DEFAULT_GEMINI_STT_MODEL: &str = "gemini-3.5-flash-lite";
pub const DEFAULT_WHISPER_LOCAL_MODEL: &str = "whisper-local";

/// Concrete Speech-to-Text backend selected when `VoiceProtocol::Stt` is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SttBackendKind {
    /// `POST https://api.deepseek.com/tools/asr` multipart audio using `DEEPSEEK_API_KEY`.
    DeepSeekAsr,
    /// `POST .../audio/transcriptions` multipart `file` + `model` (OpenAI or loopback `whisper-local`).
    OpenAiMultipart,
    /// `POST .../models/{model}:generateContent` with inline `audio/wav` base64.
    GeminiInlineWav,
}

impl SttBackendKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeepSeekAsr => "deepseek_asr",
            Self::OpenAiMultipart => "openai_multipart",
            Self::GeminiInlineWav => "gemini_inline_wav",
        }
    }
}

fn extract_host_lower(url: &str) -> String {
    let trimmed = url.trim();
    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_only = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or("");
    host_only.to_ascii_lowercase()
}

/// Returns `true` when `ProviderId::OpenAi` should use the native OpenAI Responses API
/// (`/v1/responses`) instead of falling back to `OpenAiCompat` (`/v1/chat/completions`).
pub fn should_use_openai_responses(endpoint_url: &str) -> bool {
    let trimmed = endpoint_url.trim();
    if trimmed.is_empty() || trimmed == DEFAULT_OPENAI_HTTP_URL {
        return true;
    }
    let host = extract_host_lower(trimmed);
    if host == "api.openai.com" {
        return true;
    }
    let path_only = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    path_only.trim_end_matches('/').ends_with("/responses")
}

/// Normalize the OpenAI Responses API endpoint URL for official `api.openai.com` or explicit
/// `/responses` overrides.
pub fn normalize_openai_responses_url(endpoint_url: &str) -> String {
    let trimmed = endpoint_url.trim();
    if trimmed.is_empty() || trimmed == DEFAULT_OPENAI_HTTP_URL {
        return DEFAULT_OPENAI_RESPONSES_URL.to_owned();
    }
    let host = extract_host_lower(trimmed);
    if host == "api.openai.com" && trimmed.ends_with("/chat/completions") {
        return DEFAULT_OPENAI_RESPONSES_URL.to_owned();
    }
    trimmed.to_owned()
}

/// Returns `true` when `ProviderId::Gemini` should use the native Gemini Streaming API
/// (`:streamGenerateContent?alt=sse`) instead of falling back to `OpenAiCompat`.
pub fn should_use_gemini_native(endpoint_url: &str) -> bool {
    let trimmed = endpoint_url.trim();
    if trimmed.is_empty() || trimmed == DEFAULT_GEMINI_HTTP_URL {
        return true;
    }
    let host = extract_host_lower(trimmed);
    if host == "generativelanguage.googleapis.com" {
        return true;
    }
    trimmed.contains(":streamGenerateContent")
}

/// Construct the native Gemini streaming endpoint URL (`...:streamGenerateContent?alt=sse`).
pub fn build_gemini_native_stream_url(endpoint_url: &str, model: &str) -> String {
    let trimmed = endpoint_url.trim();
    if trimmed.contains(":streamGenerateContent") {
        if trimmed.contains("alt=sse") {
            return trimmed.to_owned();
        }
        let sep = if trimmed.contains('?') { '&' } else { '?' };
        return format!("{trimmed}{sep}alt=sse");
    }
    let clean_model = model.trim().trim_start_matches("models/");
    let base = if trimmed.is_empty()
        || trimmed == DEFAULT_GEMINI_HTTP_URL
        || extract_host_lower(trimmed) == "generativelanguage.googleapis.com"
    {
        DEFAULT_GEMINI_NATIVE_BASE_URL
    } else {
        trimmed.trim_end_matches('/')
    };
    format!("{base}/models/{clean_model}:streamGenerateContent?alt=sse")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reexports_server_kit_catalog_including_fake_and_voice_provider() {
        assert_eq!(all_presets().len(), 8);
        assert_eq!(ProviderId::parse_str("dashscope"), Some(ProviderId::DashScope));
        assert_eq!(ProviderId::parse_str("openai"), Some(ProviderId::OpenAi));
        assert_eq!(ProviderId::parse_str("google"), Some(ProviderId::Gemini));
        assert_eq!(ProviderId::parse_str("claude"), Some(ProviderId::Anthropic));
        assert_eq!(ProviderId::parse_str("openrouter"), Some(ProviderId::OpenRouter));
        assert_eq!(ProviderId::parse_str("deepseek"), Some(ProviderId::DeepSeek));
        assert_eq!(ProviderId::parse_str("ollama"), Some(ProviderId::Local));
        assert_eq!(ProviderId::parse_str("fake"), Some(ProviderId::Fake));
        assert_eq!(ProviderId::parse_str("demo"), Some(ProviderId::Fake));
        assert_eq!(ProviderId::parse_str("unknown-vendor"), None);

        assert_eq!(VoiceProviderId::from_str_loose("auto"), Some(VoiceProviderId::Auto));
        assert_eq!(VoiceProviderId::from_str_loose("openai"), Some(VoiceProviderId::OpenAi));
        assert_eq!(VoiceProviderId::from_str_loose("gemini"), Some(VoiceProviderId::Gemini));
        assert_eq!(VoiceProviderId::from_str_loose("stt"), Some(VoiceProviderId::Stt));
        assert_eq!(VoiceProviderId::from_str_loose("none"), Some(VoiceProviderId::None));

        let fake = preset(ProviderId::Fake);
        assert!(!fake.key_required);
        assert_eq!(fake.default_cua_model, "demo");
    }

    #[test]
    fn coordinate_space_resolution_matches_server_kit() {
        assert_eq!(
            CoordinateSpace::Auto.resolve(ProviderId::DashScope, "deepseek-v4.1-flash-1214"),
            ResolvedCoordSpace::Pixels
        );
        assert_eq!(
            CoordinateSpace::Auto.resolve(ProviderId::OpenAi, "gpt-6-luna"),
            ResolvedCoordSpace::Pixels
        );
        assert_eq!(
            CoordinateSpace::Auto.resolve(ProviderId::Gemini, "gemini-3.5-flash-lite"),
            ResolvedCoordSpace::Norm1000
        );
        assert_eq!(
            CoordinateSpace::Auto.resolve(ProviderId::DeepSeek, "deepseek-flash"),
            ResolvedCoordSpace::Norm1000
        );
        assert_eq!(
            CoordinateSpace::Auto.resolve(ProviderId::Local, "qwen3.5:9b"),
            ResolvedCoordSpace::Norm1000
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Pixels, ProviderId::Gemini, "gemini-3.5-flash-lite"),
            CoordinateSpace::Pixels
        );
    }

    #[test]
    fn native_api_routing_falls_back_to_compat_on_custom_non_official_urls() {
        assert!(should_use_openai_responses(DEFAULT_OPENAI_HTTP_URL));
        assert!(should_use_openai_responses(DEFAULT_OPENAI_RESPONSES_URL));
        assert!(should_use_openai_responses("http://127.0.0.1:9999/v1/responses"));
        assert!(!should_use_openai_responses(
            "https://my-proxy.example.com/v1/chat/completions"
        ));
        assert_eq!(
            normalize_openai_responses_url(DEFAULT_OPENAI_HTTP_URL),
            DEFAULT_OPENAI_RESPONSES_URL
        );

        assert!(should_use_gemini_native(DEFAULT_GEMINI_HTTP_URL));
        assert!(should_use_gemini_native(
            "http://127.0.0.1:9999/v1beta/models/gemini-3.5-flash-lite:streamGenerateContent?alt=sse"
        ));
        assert!(!should_use_gemini_native(
            "https://my-proxy.example.com/v1/chat/completions"
        ));
        assert_eq!(
            build_gemini_native_stream_url(DEFAULT_GEMINI_HTTP_URL, "gemini-3.5-flash-lite"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3.5-flash-lite:streamGenerateContent?alt=sse"
        );
    }
}
