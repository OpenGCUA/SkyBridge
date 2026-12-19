//! Unified multi-provider catalog and coordinate-space rules for SkyBridge.
//!
//! Single source of truth shared by `sky-bridge` (`admin_api.rs`), built-in agent servers
//! (`omni-deepseek-cascade`), and custom agent servers built on `sky-bridge-server-kit`.

use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use std::str::FromStr;

pub const DEFAULT_DASHSCOPE_HTTP_URL: &str =
    "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions";
pub const DEFAULT_DASHSCOPE_REALTIME_WS_URL: &str =
    "wss://dashscope.aliyuncs.com/api-ws/v1/realtime";
pub const DEFAULT_OPENAI_HTTP_URL: &str = "https://api.openai.com/v1/chat/completions";
pub const DEFAULT_OPENAI_REALTIME_WS_URL: &str = "wss://api.openai.com/v1/realtime";
pub const DEFAULT_GEMINI_HTTP_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions";
pub const DEFAULT_GEMINI_LIVE_WS_URL: &str =
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
pub const DEFAULT_OPENROUTER_HTTP_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
pub const DEFAULT_ANTHROPIC_HTTP_URL: &str = "https://api.anthropic.com/v1/messages";
pub const DEFAULT_DEEPSEEK_HTTP_URL: &str = "https://api.deepseek.com/chat/completions";
pub const DEFAULT_LOCAL_HTTP_URL: &str = "http://127.0.0.1:11434/v1/chat/completions";
pub const DEFAULT_FAKE_HTTP_URL: &str = "";

/// Canonical identifiers for all supported SkyBridge CUA/voice provider presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    #[default]
    DashScope,
    OpenAi,
    Gemini,
    OpenRouter,
    Anthropic,
    DeepSeek,
    Local,
    Fake,
}

impl ProviderId {
    pub const ALL: [Self; 8] = [
        Self::DashScope,
        Self::OpenAi,
        Self::Gemini,
        Self::OpenRouter,
        Self::Anthropic,
        Self::DeepSeek,
        Self::Local,
        Self::Fake,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DashScope => "dashscope",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
            Self::OpenRouter => "openrouter",
            Self::Anthropic => "anthropic",
            Self::DeepSeek => "deepseek",
            Self::Local => "local",
            Self::Fake => "fake",
        }
    }

    /// Parse canonical IDs and common human/vendor aliases case-insensitively.
    pub fn from_str_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dashscope" | "dash_scope" | "bailian" | "qwen" | "qwen-omni" => Some(Self::DashScope),
            "openai" | "open_ai" | "openai-realtime" => Some(Self::OpenAi),
            "gemini" | "google" | "gemini-live" => Some(Self::Gemini),
            "openrouter" | "open_router" => Some(Self::OpenRouter),
            "anthropic" | "claude" => Some(Self::Anthropic),
            "deepseek" | "deep_seek" => Some(Self::DeepSeek),
            "local" | "ollama" | "lmstudio" | "lm-studio" | "vllm" | "openai-compatible"
            | "custom" => Some(Self::Local),
            "fake" | "demo" | "mock" | "offline" | "scripted" => Some(Self::Fake),
            _ => None,
        }
    }

    /// Alias for [`Self::from_str_loose`] for ergonomic migration.
    pub fn parse_str(raw: &str) -> Option<Self> {
        Self::from_str_loose(raw)
    }

    pub fn preset(self) -> &'static ProviderPresetSpec {
        preset(self)
    }

    pub fn display_name(self) -> &'static str {
        self.preset().name
    }

    pub fn key_env(self) -> &'static str {
        self.preset().key_env
    }

    pub fn fallback_key_envs(self) -> &'static [&'static str] {
        self.preset().fallback_key_envs
    }

    pub fn key_required(self) -> bool {
        self.preset().key_required
    }

    pub fn key_help_url(self) -> Option<&'static str> {
        self.preset().key_help_url
    }

    pub fn voice_supported(self) -> bool {
        self.preset().voice_supported
    }

    pub fn realtime_voice_supported(self) -> bool {
        self.preset().realtime_voice_supported
    }

    pub fn stt_supported(self) -> bool {
        self.preset().stt_supported
    }

    pub fn default_voice_protocol(self) -> VoiceProtocol {
        match self {
            Self::DashScope => VoiceProtocol::DashScopeRealtime,
            Self::OpenAi => VoiceProtocol::OpenAiRealtime,
            Self::Gemini => VoiceProtocol::GeminiLive,
            Self::DeepSeek => VoiceProtocol::Stt,
            Self::OpenRouter | Self::Anthropic | Self::Local | Self::Fake => VoiceProtocol::None,
        }
    }

    pub fn default_voice_model(self) -> Option<&'static str> {
        self.preset().default_voice_model
    }

    pub fn default_voice_ws_url(self) -> Option<&'static str> {
        self.preset().default_voice_ws_url
    }

    pub fn default_cua_model(self) -> &'static str {
        self.preset().default_cua_model
    }

    pub fn default_cua_http_url(self) -> &'static str {
        self.preset().default_base_url
    }

    pub fn cua_wire_protocol(self) -> CuaWireProtocol {
        match self {
            Self::Anthropic => CuaWireProtocol::AnthropicMessages,
            Self::Fake => CuaWireProtocol::Fake,
            _ => CuaWireProtocol::OpenAiCompat,
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProviderId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str_loose(s).ok_or_else(|| format!("unknown provider id: {s}"))
    }
}

/// Wire protocol used for live bidirectional voice streaming or STT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceProtocol {
    #[default]
    DashScopeRealtime,
    OpenAiRealtime,
    GeminiLive,
    Stt,
    None,
}

impl VoiceProtocol {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DashScopeRealtime => "dashscope_realtime",
            Self::OpenAiRealtime => "openai_realtime",
            Self::GeminiLive => "gemini_live",
            Self::Stt => "stt",
            Self::None => "none",
        }
    }
}

/// High-level voice lane mode (`SKY_BRIDGE_VOICE_MODE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceLaneMode {
    #[default]
    Auto,
    Realtime,
    Stt,
    None,
}

impl VoiceLaneMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Realtime => "realtime",
            Self::Stt => "stt",
            Self::None => "none",
        }
    }

    pub fn from_str_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "realtime" | "live" | "omni" | "ws" => Some(Self::Realtime),
            "stt" | "asr" | "whisper" | "transcribe" => Some(Self::Stt),
            "none" | "off" | "disabled" | "false" => Some(Self::None),
            _ => None,
        }
    }
}

impl fmt::Display for VoiceLaneMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Decoupled voice provider selector (`SKY_BRIDGE_VOICE_PROVIDER`), allowing CUA and voice
/// providers to be mixed independently (e.g., Anthropic CUA + OpenAI Realtime or Local Whisper STT).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceProviderId {
    #[default]
    Auto,
    DashScope,
    OpenAi,
    Gemini,
    Stt,
    None,
}

impl VoiceProviderId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::DashScope => "dashscope",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
            Self::Stt => "stt",
            Self::None => "none",
        }
    }

    pub fn from_str_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "dashscope" | "dash_scope" | "bailian" | "qwen" | "qwen-omni" => Some(Self::DashScope),
            "openai" | "open_ai" | "openai-realtime" => Some(Self::OpenAi),
            "gemini" | "google" | "gemini-live" => Some(Self::Gemini),
            "stt" | "asr" | "whisper" | "whisper-local" | "deepseek" => Some(Self::Stt),
            "none" | "off" | "disabled" | "false" => Some(Self::None),
            _ => None,
        }
    }
}

impl fmt::Display for VoiceProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wire protocol used for CUA vision-to-`og` streaming turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CuaWireProtocol {
    #[default]
    OpenAiCompat,
    AnthropicMessages,
    Fake,
}

/// User-configurable coordinate space setting (`SKY_BRIDGE_COORDINATE_SPACE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordinateSpace {
    #[default]
    Auto,
    Pixels,
    Norm1000,
}

impl CoordinateSpace {
    pub fn from_str_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "pixels" | "pixel" | "px" | "1:1" => Some(Self::Pixels),
            "norm1000" | "1000" | "normalized" => Some(Self::Norm1000),
            _ => None,
        }
    }

    /// Alias for [`Self::from_str_loose`].
    pub fn parse_str(raw: &str) -> Option<Self> {
        Self::from_str_loose(raw)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Pixels => "pixels",
            Self::Norm1000 => "norm1000",
        }
    }

    /// Resolve this setting into a concrete [`ResolvedCoordSpace`] for `(provider, model)`.
    pub fn resolve(self, provider: ProviderId, model: &str) -> ResolvedCoordSpace {
        match resolve_coordinate_space(self, provider, model) {
            CoordinateSpace::Norm1000 => ResolvedCoordSpace::Norm1000,
            CoordinateSpace::Pixels | CoordinateSpace::Auto => ResolvedCoordSpace::Pixels,
        }
    }
}

impl fmt::Display for CoordinateSpace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Concrete coordinate space enforced during prompt generation and `og` rescaling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedCoordSpace {
    #[default]
    Pixels,
    Norm1000,
}

impl From<ResolvedCoordSpace> for CoordinateSpace {
    fn from(value: ResolvedCoordSpace) -> Self {
        match value {
            ResolvedCoordSpace::Pixels => CoordinateSpace::Pixels,
            ResolvedCoordSpace::Norm1000 => CoordinateSpace::Norm1000,
        }
    }
}

/// Resolve the effective coordinate space (`CoordinateSpace::Pixels` or `CoordinateSpace::Norm1000`)
/// for `(configured, provider, model)` using verified 2026 model conventions:
/// - `gemini*`, `deepseek-flash`, `qwen3-vl`, `qwen3.5`, `holo-3` -> `Norm1000`
/// - `gpt-*`, `claude-*`, `deepseek-v4.1-flash-1214` -> `Pixels`
pub fn resolve_coordinate_space(
    configured: CoordinateSpace,
    provider: ProviderId,
    model: &str,
) -> CoordinateSpace {
    match configured {
        CoordinateSpace::Pixels => CoordinateSpace::Pixels,
        CoordinateSpace::Norm1000 => CoordinateSpace::Norm1000,
        CoordinateSpace::Auto => {
            let lower = model.trim().to_ascii_lowercase();
            // Explicit model-level pixel rules take precedence (e.g. DashScope DeepSeek-V4.1,
            // OpenAI GPT, and Anthropic Claude, including vendor-prefixed OpenRouter IDs).
            if lower.contains("deepseek-v4.1-flash-1214")
                || lower.starts_with("gpt-")
                || lower.contains("/gpt-")
                || lower.starts_with("claude-")
                || lower.contains("/claude-")
            {
                return CoordinateSpace::Pixels;
            }
            // Explicit model-level 0..1000 normalized rules.
            if lower.contains("gemini")
                || lower.contains("deepseek-flash")
                || lower.contains("qwen3-vl")
                || lower.contains("qwen3.5")
                || lower.contains("holo-3")
            {
                return CoordinateSpace::Norm1000;
            }
            // Provider-level defaults when model name does not match a known family.
            if matches!(provider, ProviderId::Gemini | ProviderId::DeepSeek) {
                return CoordinateSpace::Norm1000;
            }
            CoordinateSpace::Pixels
        }
    }
}

/// Static metadata specification for a single SkyBridge provider preset.
///
/// Serializes all fields cleanly for admin APIs and UI menus. `Deserialize` resolves the
/// canonical `id` field back into the static preset table without heap allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ProviderPresetSpec {
    pub id: ProviderId,
    pub name: &'static str,
    pub key_env: &'static str,
    pub fallback_key_envs: &'static [&'static str],
    pub key_required: bool,
    pub key_help_url: Option<&'static str>,
    /// True when the provider supports voice via realtime WS OR native STT.
    pub voice_supported: bool,
    /// True when the provider supports full-duplex realtime voice streaming over WebSocket.
    pub realtime_voice_supported: bool,
    /// True when the provider supports speech-to-text transcription (HTTP/WS STT).
    pub stt_supported: bool,
    pub default_voice_model: Option<&'static str>,
    pub default_voice_ws_url: Option<&'static str>,
    pub default_stt_model: Option<&'static str>,
    pub default_cua_model: &'static str,
    pub default_base_url: &'static str,
    pub custom_base_url_supported: bool,
    pub default_coord_space: CoordinateSpace,
    pub curated_cua_models: &'static [&'static str],
}

impl<'de> Deserialize<'de> for ProviderPresetSpec {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct PresetIdOnly {
            id: ProviderId,
        }
        let parsed = PresetIdOnly::deserialize(deserializer)?;
        Ok(*preset(parsed.id))
    }
}

const PROVIDER_PRESETS: [ProviderPresetSpec; 8] = [
    ProviderPresetSpec {
        id: ProviderId::DashScope,
        name: "DashScope (Qwen Omni + DeepSeek)",
        key_env: "DASHSCOPE_API_KEY",
        fallback_key_envs: &[],
        key_required: true,
        key_help_url: Some("https://bailian.console.aliyun.com/?apiKey=1"),
        voice_supported: true,
        realtime_voice_supported: true,
        stt_supported: false,
        default_voice_model: Some("qwen3.8-omni-flash-realtime"),
        default_voice_ws_url: Some(DEFAULT_DASHSCOPE_REALTIME_WS_URL),
        default_stt_model: None,
        default_cua_model: "deepseek-v4.1-flash-1214",
        default_base_url: DEFAULT_DASHSCOPE_HTTP_URL,
        custom_base_url_supported: true,
        default_coord_space: CoordinateSpace::Pixels,
        curated_cua_models: &[
            "deepseek-v4.1-flash-1214",
            "qwen3.5-plus",
            "qwen3-vl-plus",
            "qwen3-vl-flash",
        ],
    },
    ProviderPresetSpec {
        id: ProviderId::OpenAi,
        name: "OpenAI (Realtime + Vision)",
        key_env: "OPENAI_API_KEY",
        fallback_key_envs: &[],
        key_required: true,
        key_help_url: Some("https://platform.openai.com/api-keys"),
        voice_supported: true,
        realtime_voice_supported: true,
        stt_supported: true,
        default_voice_model: Some("gpt-realtime-2.1"),
        default_voice_ws_url: Some(DEFAULT_OPENAI_REALTIME_WS_URL),
        default_stt_model: Some("gpt-4o-mini-transcribe"),
        default_cua_model: "gpt-6-luna",
        default_base_url: DEFAULT_OPENAI_HTTP_URL,
        custom_base_url_supported: true,
        default_coord_space: CoordinateSpace::Pixels,
        curated_cua_models: &["gpt-6-luna", "gpt-5.4-mini", "gpt-4.1", "gpt-4o"],
    },
    ProviderPresetSpec {
        id: ProviderId::Gemini,
        name: "Google Gemini (Live + Vision)",
        key_env: "GEMINI_API_KEY",
        fallback_key_envs: &["GOOGLE_API_KEY"],
        key_required: true,
        key_help_url: Some("https://aistudio.google.com/apikey"),
        voice_supported: true,
        realtime_voice_supported: true,
        stt_supported: false,
        default_voice_model: Some("gemini-live-1"),
        default_voice_ws_url: Some(DEFAULT_GEMINI_LIVE_WS_URL),
        default_stt_model: None,
        default_cua_model: "gemini-3.5-flash-lite",
        default_base_url: DEFAULT_GEMINI_HTTP_URL,
        custom_base_url_supported: true,
        default_coord_space: CoordinateSpace::Norm1000,
        curated_cua_models: &[
            "gemini-3.5-flash-lite",
            "gemini-3.5-flash",
            "gemini-2.5-flash",
            "gemini-2.5-pro",
        ],
    },
    ProviderPresetSpec {
        id: ProviderId::OpenRouter,
        name: "OpenRouter (Claude / Gemini / Qwen / GPT)",
        key_env: "OPENROUTER_API_KEY",
        fallback_key_envs: &[],
        key_required: true,
        key_help_url: Some("https://openrouter.ai/keys"),
        voice_supported: false,
        realtime_voice_supported: false,
        stt_supported: false,
        default_voice_model: None,
        default_voice_ws_url: None,
        default_stt_model: None,
        default_cua_model: "anthropic/claude-haiku-5.5",
        default_base_url: DEFAULT_OPENROUTER_HTTP_URL,
        custom_base_url_supported: true,
        default_coord_space: CoordinateSpace::Pixels,
        curated_cua_models: &[
            "anthropic/claude-haiku-5.5",
            "anthropic/claude-sonnet-4.5",
            "google/gemini-3.5-flash-lite",
            "openai/gpt-6-luna",
            "qwen/qwen3.5-vl-72b-instruct",
        ],
    },
    ProviderPresetSpec {
        id: ProviderId::Anthropic,
        name: "Anthropic Claude",
        key_env: "ANTHROPIC_API_KEY",
        fallback_key_envs: &["CLAUDE_API_KEY"],
        key_required: true,
        key_help_url: Some("https://console.anthropic.com/settings/keys"),
        voice_supported: false,
        realtime_voice_supported: false,
        stt_supported: false,
        default_voice_model: None,
        default_voice_ws_url: None,
        default_stt_model: None,
        default_cua_model: "claude-haiku-5-5",
        default_base_url: DEFAULT_ANTHROPIC_HTTP_URL,
        custom_base_url_supported: true,
        default_coord_space: CoordinateSpace::Pixels,
        curated_cua_models: &["claude-haiku-5-5", "claude-sonnet-4-5", "claude-opus-4-5"],
    },
    ProviderPresetSpec {
        id: ProviderId::DeepSeek,
        name: "DeepSeek Direct",
        key_env: "DEEPSEEK_API_KEY",
        fallback_key_envs: &[],
        key_required: true,
        key_help_url: Some("https://platform.deepseek.com/api_keys"),
        voice_supported: true,
        realtime_voice_supported: false,
        stt_supported: true,
        default_voice_model: Some("deepseek:asr"),
        default_voice_ws_url: None,
        default_stt_model: Some("deepseek:asr"),
        default_cua_model: "deepseek-flash",
        default_base_url: DEFAULT_DEEPSEEK_HTTP_URL,
        custom_base_url_supported: true,
        default_coord_space: CoordinateSpace::Norm1000,
        curated_cua_models: &["deepseek-flash"],
    },
    ProviderPresetSpec {
        id: ProviderId::Local,
        name: "Local / OpenAI-Compatible (Ollama, LM Studio, vLLM)",
        key_env: "OPENAI_COMPATIBLE_API_KEY",
        fallback_key_envs: &["OLLAMA_API_KEY"],
        key_required: false,
        key_help_url: None,
        voice_supported: true,
        realtime_voice_supported: false,
        stt_supported: true,
        default_voice_model: None,
        default_voice_ws_url: None,
        default_stt_model: Some("whisper-local"),
        default_cua_model: "qwen3.5:9b",
        default_base_url: DEFAULT_LOCAL_HTTP_URL,
        custom_base_url_supported: true,
        default_coord_space: CoordinateSpace::Norm1000,
        curated_cua_models: &["qwen3.5:9b", "qwen3-vl:8b", "qwen3-vl:30b", "holo-3:7b"],
    },
    ProviderPresetSpec {
        id: ProviderId::Fake,
        name: "Fake / Offline Demo (Zero-Key Smoke Test)",
        key_env: "",
        fallback_key_envs: &[],
        key_required: false,
        key_help_url: None,
        voice_supported: false,
        realtime_voice_supported: false,
        stt_supported: false,
        default_voice_model: None,
        default_voice_ws_url: None,
        default_stt_model: None,
        default_cua_model: "demo",
        default_base_url: DEFAULT_FAKE_HTTP_URL,
        custom_base_url_supported: false,
        default_coord_space: CoordinateSpace::Pixels,
        curated_cua_models: &["demo"],
    },
];

/// Return all built-in provider presets in canonical display order.
pub fn all_presets() -> &'static [ProviderPresetSpec] {
    &PROVIDER_PRESETS
}

/// Look up the static [`ProviderPresetSpec`] for a given [`ProviderId`].
pub fn preset(id: ProviderId) -> &'static ProviderPresetSpec {
    match id {
        ProviderId::DashScope => &PROVIDER_PRESETS[0],
        ProviderId::OpenAi => &PROVIDER_PRESETS[1],
        ProviderId::Gemini => &PROVIDER_PRESETS[2],
        ProviderId::OpenRouter => &PROVIDER_PRESETS[3],
        ProviderId::Anthropic => &PROVIDER_PRESETS[4],
        ProviderId::DeepSeek => &PROVIDER_PRESETS[5],
        ProviderId::Local => &PROVIDER_PRESETS[6],
        ProviderId::Fake => &PROVIDER_PRESETS[7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_eight_presets_match_verified_2026_defaults() {
        let presets = all_presets();
        assert_eq!(presets.len(), 8);
        assert_eq!(ProviderId::ALL.len(), 8);

        for (i, id) in ProviderId::ALL.iter().copied().enumerate() {
            let spec = preset(id);
            assert_eq!(presets[i].id, id);
            assert_eq!(spec.id, id);
            assert!(!spec.curated_cua_models.is_empty());
            assert_eq!(spec.curated_cua_models[0], spec.default_cua_model);
            // Round-trip serde on both ProviderId and ProviderPresetSpec.
            let id_json = serde_json::to_string(&id).unwrap();
            assert_eq!(id_json, format!("\"{}\"", id.as_str()));
            let parsed_id: ProviderId = serde_json::from_str(&id_json).unwrap();
            assert_eq!(parsed_id, id);

            let spec_json = serde_json::to_string(spec).unwrap();
            let parsed_spec: ProviderPresetSpec = serde_json::from_str(&spec_json).unwrap();
            assert_eq!(&parsed_spec, spec);
        }

        let dash = preset(ProviderId::DashScope);
        assert_eq!(dash.default_voice_model, Some("qwen3.8-omni-flash-realtime"));
        assert_eq!(dash.default_cua_model, "deepseek-v4.1-flash-1214");
        assert!(dash.voice_supported && dash.realtime_voice_supported);

        let oai = preset(ProviderId::OpenAi);
        assert_eq!(oai.default_voice_model, Some("gpt-realtime-2.1"));
        assert_eq!(oai.default_cua_model, "gpt-6-luna");
        assert!(oai.voice_supported && oai.realtime_voice_supported && oai.stt_supported);

        let gem = preset(ProviderId::Gemini);
        assert_eq!(gem.default_voice_model, Some("gemini-live-1"));
        assert_eq!(gem.default_cua_model, "gemini-3.5-flash-lite");
        assert_eq!(gem.fallback_key_envs, &["GOOGLE_API_KEY"]);
        assert!(gem.voice_supported && gem.realtime_voice_supported);

        let or = preset(ProviderId::OpenRouter);
        assert_eq!(or.default_cua_model, "anthropic/claude-haiku-5.5");
        assert!(!or.voice_supported && !or.realtime_voice_supported && !or.stt_supported);

        let ant = preset(ProviderId::Anthropic);
        assert_eq!(ant.default_cua_model, "claude-haiku-5-5");
        assert_eq!(ant.fallback_key_envs, &["CLAUDE_API_KEY"]);
        assert!(!ant.voice_supported);

        let ds = preset(ProviderId::DeepSeek);
        assert_eq!(ds.default_cua_model, "deepseek-flash");
        assert!(ds.stt_supported && ds.voice_supported && !ds.realtime_voice_supported);
        assert_eq!(ds.default_stt_model, Some("deepseek:asr"));

        let local = preset(ProviderId::Local);
        assert_eq!(local.default_cua_model, "qwen3.5:9b");
        assert_eq!(local.default_base_url, "http://127.0.0.1:11434/v1/chat/completions");
        assert!(!local.key_required);
        assert!(local.stt_supported && !local.realtime_voice_supported);
        assert_eq!(local.default_voice_model, None);

        let fake = preset(ProviderId::Fake);
        assert_eq!(fake.default_cua_model, "demo");
        assert!(!fake.key_required);
        assert!(!fake.voice_supported);
        assert!(!fake.custom_base_url_supported);
    }

    #[test]
    fn provider_id_loose_parsing_and_voice_enums() {
        assert_eq!(ProviderId::from_str_loose("dashscope"), Some(ProviderId::DashScope));
        assert_eq!(ProviderId::from_str_loose("Qwen-Omni"), Some(ProviderId::DashScope));
        assert_eq!(ProviderId::from_str_loose("openai"), Some(ProviderId::OpenAi));
        assert_eq!(ProviderId::from_str_loose("google"), Some(ProviderId::Gemini));
        assert_eq!(ProviderId::from_str_loose("openrouter"), Some(ProviderId::OpenRouter));
        assert_eq!(ProviderId::from_str_loose("claude"), Some(ProviderId::Anthropic));
        assert_eq!(ProviderId::from_str_loose("deepseek"), Some(ProviderId::DeepSeek));
        assert_eq!(ProviderId::from_str_loose("ollama"), Some(ProviderId::Local));
        assert_eq!(ProviderId::from_str_loose("lmstudio"), Some(ProviderId::Local));
        assert_eq!(ProviderId::from_str_loose("fake"), Some(ProviderId::Fake));
        assert_eq!(ProviderId::from_str_loose("demo"), Some(ProviderId::Fake));
        assert_eq!(ProviderId::from_str_loose("unknown"), None);

        assert_eq!(VoiceLaneMode::from_str_loose("auto"), Some(VoiceLaneMode::Auto));
        assert_eq!(VoiceLaneMode::from_str_loose("realtime"), Some(VoiceLaneMode::Realtime));
        assert_eq!(VoiceLaneMode::from_str_loose("asr"), Some(VoiceLaneMode::Stt));
        assert_eq!(VoiceLaneMode::from_str_loose("off"), Some(VoiceLaneMode::None));

        assert_eq!(VoiceProviderId::from_str_loose("dashscope"), Some(VoiceProviderId::DashScope));
        assert_eq!(VoiceProviderId::from_str_loose("openai"), Some(VoiceProviderId::OpenAi));
        assert_eq!(VoiceProviderId::from_str_loose("gemini"), Some(VoiceProviderId::Gemini));
        assert_eq!(VoiceProviderId::from_str_loose("whisper-local"), Some(VoiceProviderId::Stt));
        assert_eq!(VoiceProviderId::from_str_loose("none"), Some(VoiceProviderId::None));
    }

    #[test]
    fn coordinate_space_resolution_matches_2026_rules() {
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::DashScope, "deepseek-v4.1-flash-1214"),
            CoordinateSpace::Pixels
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::OpenAi, "gpt-6-luna"),
            CoordinateSpace::Pixels
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::OpenAi, "gpt-4o"),
            CoordinateSpace::Pixels
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::Anthropic, "claude-haiku-5-5"),
            CoordinateSpace::Pixels
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::OpenRouter, "anthropic/claude-haiku-5.5"),
            CoordinateSpace::Pixels
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::Gemini, "gemini-3.5-flash-lite"),
            CoordinateSpace::Norm1000
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::OpenRouter, "google/gemini-3.5-flash-lite"),
            CoordinateSpace::Norm1000
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::DeepSeek, "deepseek-flash"),
            CoordinateSpace::Norm1000
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::Local, "qwen3.5:9b"),
            CoordinateSpace::Norm1000
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::Local, "qwen3-vl:8b"),
            CoordinateSpace::Norm1000
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::Local, "holo-3:7b"),
            CoordinateSpace::Norm1000
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Auto, ProviderId::Fake, "demo"),
            CoordinateSpace::Pixels
        );
        // Explicit overrides always win.
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Pixels, ProviderId::Gemini, "gemini-3.5-flash-lite"),
            CoordinateSpace::Pixels
        );
        assert_eq!(
            resolve_coordinate_space(CoordinateSpace::Norm1000, ProviderId::OpenAi, "gpt-6-luna"),
            CoordinateSpace::Norm1000
        );
    }
}
