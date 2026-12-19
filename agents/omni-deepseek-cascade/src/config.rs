use crate::providers::{
    CoordinateSpace, ProviderId, ResolvedCoordSpace, SttBackendKind, VoiceProtocol,
    VoiceProviderId, DEFAULT_DASHSCOPE_HTTP_URL as PROVIDERS_DASHSCOPE_HTTP_URL,
    DEFAULT_DASHSCOPE_REALTIME_WS_URL as PROVIDERS_DASHSCOPE_REALTIME_WS_URL,
    DEFAULT_DEEPSEEK_STT_MODEL, DEFAULT_GEMINI_STT_MODEL, DEFAULT_OPENAI_STT_MODEL,
    DEFAULT_WHISPER_LOCAL_MODEL,
};
use anyhow::{bail, Context, Result};
use clap::Parser;
use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

pub const DEFAULT_DASHSCOPE_HTTP_URL: &str = PROVIDERS_DASHSCOPE_HTTP_URL;
pub const DEFAULT_DASHSCOPE_REALTIME_WS_URL: &str = PROVIDERS_DASHSCOPE_REALTIME_WS_URL;
pub const OMNI_MODEL: &str = "qwen3.8-omni-flash-realtime";
pub const CUA_MODEL: &str = "deepseek-v4.1-flash-1214";
pub const OMNI_VOICE: &str = "Tina";
pub const DEFAULT_OPENAI_VOICE: &str = "alloy";
pub const DEFAULT_GEMINI_VOICE: &str = "Puck";
pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 8765;
pub const DEFAULT_FRAME_SETTLE_THRESHOLD: f32 = 2.5;
pub const DEFAULT_MAX_SETTLE_MS: u64 = 120;
pub const DEFAULT_FRESH_FRAME_TIMEOUT_MS: u64 = 550;
pub const DEFAULT_SLIDING_WINDOW_IMAGES: usize = 2;
pub const DEFAULT_JPEG_QUALITY: u8 = 85;
pub const DEFAULT_OMNI_IMAGE_INTERVAL_MS: u64 = 1_000;
pub const DEFAULT_MAX_CUA_TURNS: usize = 16;
pub const DEFAULT_BRIDGE_SIDECAR_URL: &str = "http://127.0.0.1:8766";
pub const DEFAULT_TRACE_DIR: &str = "logs/model_traces";
pub const DEFAULT_TRACE_MAX_SESSIONS: usize = 30;

/// Wrapper around sensitive API credentials that never prints secret bytes in `Debug` or `Display`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretApiKey(String);

impl SecretApiKey {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into().trim().to_owned())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"[REDACTED]\"")
    }
}

impl fmt::Display for SecretApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Pure Agent Server CLI configuration (100% decoupled from `sky-bridge` proxy & audio hardware).
#[derive(Parser, Clone)]
#[command(
    name = "omni-deepseek-cascade",
    about = "Multi-provider SkyBridge Demo Agent Server built on sky-bridge-server-kit"
)]
pub struct CliArgs {
    /// Bind host address for HTTP/HTTPS WebRTC signaling endpoints.
    #[arg(long, env = "SKY_BRIDGE_HOST", default_value = DEFAULT_HOST)]
    pub host: String,

    /// Bind TCP port for HTTP/HTTPS WebRTC signaling endpoints.
    #[arg(long, env = "SKY_BRIDGE_PORT", default_value_t = DEFAULT_PORT)]
    pub port: u16,

    /// Optional PEM certificate chain path for direct rustls HTTPS serving.
    #[arg(long, env = "SKY_BRIDGE_TLS_CERT")]
    pub tls_cert: Option<PathBuf>,

    /// Optional PEM private key path for direct rustls HTTPS serving.
    #[arg(long, env = "SKY_BRIDGE_TLS_KEY")]
    pub tls_key: Option<PathBuf>,

    /// Optional `.env` file path loaded at startup for provider credentials & overrides.
    #[arg(long, env = "SKY_BRIDGE_ENV_FILE")]
    pub env_file: Option<PathBuf>,

    /// Active CUA provider preset (`dashscope | openai | gemini | openrouter | anthropic | deepseek | local | fake`).
    #[arg(long, env = "SKY_BRIDGE_PROVIDER")]
    pub provider: Option<String>,

    /// Independent voice provider selector (`auto | dashscope | openai | gemini | stt | none`).
    #[arg(long, env = "SKY_BRIDGE_VOICE_PROVIDER")]
    pub voice_provider: Option<String>,

    /// Optional loopback or custom OpenAI-compatible STT transcription URL (`whisper-local`).
    #[arg(long, env = "SKY_BRIDGE_STT_URL")]
    pub stt_url: Option<String>,

    /// Optional STT model identifier override (`SKY_BRIDGE_STT_MODEL`).
    #[arg(long, env = "SKY_BRIDGE_STT_MODEL")]
    pub stt_model: Option<String>,

    /// Generic API key override for the selected provider (otherwise read from provider's `key_env`).
    #[arg(long, env = "SKY_BRIDGE_API_KEY", hide_env_values = true)]
    pub api_key: Option<String>,

    /// DashScope API key (legacy backward-compatible flag/env; read at runtime, never hardcoded).
    #[arg(long, env = "DASHSCOPE_API_KEY", hide_env_values = true)]
    pub dashscope_api_key: Option<String>,

    /// Optional custom CUA HTTP endpoint override (`SKY_BRIDGE_CUA_BASE_URL`).
    #[arg(long, env = "SKY_BRIDGE_CUA_BASE_URL")]
    pub cua_base_url: Option<String>,

    /// DashScope OpenAI-compatible HTTP chat completions endpoint (legacy override).
    #[arg(long, env = "DASHSCOPE_HTTP_URL")]
    pub dashscope_http_url: Option<String>,

    /// Optional custom Voice Realtime WebSocket endpoint override (`SKY_BRIDGE_VOICE_WS_URL`).
    #[arg(long, env = "SKY_BRIDGE_VOICE_WS_URL")]
    pub voice_ws_url: Option<String>,

    /// DashScope Realtime WebSocket endpoint (legacy override).
    #[arg(long, env = "DASHSCOPE_REALTIME_WS_URL")]
    pub dashscope_realtime_ws_url: Option<String>,

    /// Optional voice/realtime model override (`SKY_BRIDGE_VOICE_MODEL`; `"none"` disables voice).
    #[arg(long, env = "SKY_BRIDGE_VOICE_MODEL")]
    pub voice_model: Option<String>,

    /// Omni voice/multimodal model identifier (legacy override).
    #[arg(long, env = "OMNI_MODEL")]
    pub omni_model: Option<String>,

    /// Realtime TTS voice name (`"Tina"` on DashScope, `"alloy"` on OpenAI, `"Puck"` on Gemini).
    #[arg(long, env = "OMNI_VOICE")]
    pub omni_voice: Option<String>,

    /// Optional CUA vision model override (`SKY_BRIDGE_CUA_MODEL`).
    #[arg(long, env = "SKY_BRIDGE_CUA_MODEL")]
    pub sky_bridge_cua_model: Option<String>,

    /// Streaming Computer-Use Agent (CUA) vision model identifier (legacy override).
    #[arg(long, env = "CUA_MODEL")]
    pub cua_model: Option<String>,

    /// Coordinate space override (`auto | pixels | norm1000`).
    #[arg(long, env = "SKY_BRIDGE_COORDINATE_SPACE")]
    pub coordinate_space: Option<String>,

    /// Mean L1 pixel delta threshold (`0..=255` on `64x36` luma) to consider animations settled.
    #[arg(
        long,
        env = "SKY_BRIDGE_FRAME_SETTLE_THRESHOLD",
        default_value_t = DEFAULT_FRAME_SETTLE_THRESHOLD
    )]
    pub frame_settle_threshold: f32,

    /// Maximum dynamic animation settle window in milliseconds after a fresh frame arrives.
    #[arg(
        long,
        env = "SKY_BRIDGE_MAX_SETTLE_MS",
        default_value_t = DEFAULT_MAX_SETTLE_MS
    )]
    pub max_settle_ms: u64,

    /// Maximum wait in milliseconds for a strictly newer `capture_ntp_ms` frame between turns.
    #[arg(
        long,
        env = "SKY_BRIDGE_FRESH_FRAME_TIMEOUT_MS",
        default_value_t = DEFAULT_FRESH_FRAME_TIMEOUT_MS
    )]
    pub fresh_frame_timeout_ms: u64,

    /// Sliding window count `K` of recent JPEG screenshots retained in CUA multi-turn history.
    #[arg(
        long,
        env = "SKY_BRIDGE_SLIDING_WINDOW_IMAGES",
        default_value_t = DEFAULT_SLIDING_WINDOW_IMAGES
    )]
    pub sliding_window_images: usize,

    /// JPEG encoding quality (`1..=100`) for CUA and Omni screen frames.
    #[arg(
        long,
        env = "SKY_BRIDGE_JPEG_QUALITY",
        default_value_t = DEFAULT_JPEG_QUALITY
    )]
    pub jpeg_quality: u8,

    /// Minimum interval in milliseconds between `~1 fps` Omni `input_image_buffer.append` frames.
    #[arg(
        long,
        env = "SKY_BRIDGE_OMNI_IMAGE_INTERVAL_MS",
        default_value_t = DEFAULT_OMNI_IMAGE_INTERVAL_MS
    )]
    pub omni_image_interval_ms: u64,

    /// Maximum closed-loop visual turns per CUA task before halting safely.
    #[arg(
        long,
        env = "SKY_BRIDGE_MAX_CUA_TURNS",
        default_value_t = DEFAULT_MAX_CUA_TURNS
    )]
    pub max_cua_turns: usize,

    /// Emit structured JSON logs instead of human-formatted logs.
    #[arg(long, env = "SKY_BRIDGE_JSON_LOGS", default_value_t = false)]
    pub json_logs: bool,

    /// Optional local `sky-bridge` sidecar URL (`http://127.0.0.1:8766`) for forwarding 24 kHz TTS
    /// audio to the Mac host's physical speakers (pass `--no-bridge-sidecar` to disable).
    #[arg(
        long,
        env = "SKY_BRIDGE_SIDECAR_URL",
        default_value = DEFAULT_BRIDGE_SIDECAR_URL
    )]
    pub bridge_sidecar_url: String,

    /// Disable forwarding 24 kHz TTS audio to local `sky-bridge` sidecar.
    #[arg(long, default_value_t = false)]
    pub no_bridge_sidecar: bool,

    /// Local directory for persisting video-compressed model requests & responses.
    #[arg(long, env = "SKY_BRIDGE_TRACE_DIR", default_value = DEFAULT_TRACE_DIR)]
    pub trace_dir: PathBuf,

    /// Disable local model request/response trace persistence (`--no-model-trace`).
    #[arg(long, env = "SKY_BRIDGE_NO_MODEL_TRACE", default_value_t = false)]
    pub no_model_trace: bool,

    /// Maximum number of recent session trace directories retained under `--trace-dir`.
    #[arg(
        long,
        env = "SKY_BRIDGE_TRACE_MAX_SESSIONS",
        default_value_t = DEFAULT_TRACE_MAX_SESSIONS
    )]
    pub trace_max_sessions: usize,
}

impl fmt::Debug for CliArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CliArgs")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("provider", &self.provider)
            .field("voice_provider", &self.voice_provider)
            .field("stt_url", &self.stt_url)
            .field("stt_model", &self.stt_model)
            .field("api_key", &"[REDACTED]")
            .field("dashscope_api_key", &"[REDACTED]")
            .field("voice_model", &self.voice_model)
            .field("omni_model", &self.omni_model)
            .field("omni_voice", &self.omni_voice)
            .field("cua_model", &self.cua_model)
            .field("bridge_sidecar_url", &self.bridge_sidecar_url)
            .field("trace_dir", &self.trace_dir)
            .finish()
    }
}

/// Validated runtime configuration shared across all sessions of the SkyBridge Demo Server.
#[derive(Clone, Debug)]
pub struct AgentServerConfig {
    pub host: IpAddr,
    pub port: u16,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub provider: ProviderId,
    pub voice_provider: VoiceProviderId,
    pub voice_protocol: VoiceProtocol,
    pub coordinate_space: CoordinateSpace,
    /// Active CUA provider API key (kept under `dashscope_api_key` name for backward compatibility).
    pub dashscope_api_key: SecretApiKey,
    /// Independent API key for the active Voice/STT lane (may differ from CUA provider key!).
    pub voice_api_key: SecretApiKey,
    /// Active provider CUA HTTP endpoint URL.
    pub dashscope_http_url: String,
    /// Active provider Realtime Voice WebSocket URL (empty when not using realtime WS).
    pub dashscope_realtime_ws_url: String,
    /// Optional STT HTTP endpoint override (e.g. loopback `whisper-local`).
    pub stt_url: Option<String>,
    /// Active STT model identifier when `voice_protocol == VoiceProtocol::Stt`.
    pub stt_model: String,
    /// Selected STT backend when `voice_protocol == VoiceProtocol::Stt`.
    pub stt_backend: Option<SttBackendKind>,
    /// Active voice/realtime model identifier (empty when `voice_protocol == None`).
    pub omni_model: String,
    /// Active voice name (`Tina` for DashScope, `alloy` for OpenAI, `Puck` for Gemini).
    pub omni_voice: String,
    /// Active CUA vision model identifier.
    pub cua_model: String,
    pub frame_settle_threshold: f32,
    pub max_settle_ms: u64,
    pub fresh_frame_timeout_ms: u64,
    pub sliding_window_images: usize,
    pub jpeg_quality: u8,
    pub omni_image_interval_ms: u64,
    pub max_cua_turns: usize,
    pub json_logs: bool,
    pub bridge_sidecar_url: Option<String>,
    pub trace_dir: Option<PathBuf>,
    pub trace_max_sessions: usize,
}

struct ResolvedVoiceLane {
    voice_provider: VoiceProviderId,
    voice_protocol: VoiceProtocol,
    voice_api_key: SecretApiKey,
    voice_ws_url: String,
    omni_model: String,
    omni_voice: String,
    stt_url: Option<String>,
    stt_model: String,
    stt_backend: Option<SttBackendKind>,
}

impl AgentServerConfig {
    pub fn from_cli(args: CliArgs) -> Result<Self> {
        let mut dotenv_vars = HashMap::new();
        if let Some(path) = args.env_file.as_deref() {
            let parsed = load_dotenv_file(path)
                .with_context(|| format!("failed to read env file {}", path.display()))?;
            dotenv_vars.extend(parsed);
        } else {
            for candidate in default_dotenv_candidates() {
                if candidate.is_file() {
                    if let Ok(parsed) = load_dotenv_file(&candidate) {
                        for (k, v) in parsed {
                            dotenv_vars.entry(k).or_insert(v);
                        }
                    }
                }
            }
        }
        Self::from_cli_with_lookup(args, |key| lookup_env_or_dotenv(key, &dotenv_vars))
    }

    /// Deterministic constructor taking an injectable environment lookup (used by unit tests
    /// to avoid global `std::env` races).
    pub fn from_cli_with_lookup<F>(args: CliArgs, lookup: F) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let raw_provider = non_empty(args.provider)
            .or_else(|| lookup("SKY_BRIDGE_PROVIDER"))
            .unwrap_or_else(|| ProviderId::DashScope.as_str().to_owned());
        let provider = ProviderId::parse_str(&raw_provider).with_context(|| {
            format!(
                "unsupported SKY_BRIDGE_PROVIDER '{raw_provider}' (expected one of: dashscope, openai, gemini, openrouter, anthropic, deepseek, local, fake)"
            )
        })?;

        let raw_api_key = non_empty(args.api_key)
            .or_else(|| {
                if provider == ProviderId::DashScope {
                    non_empty(args.dashscope_api_key.clone())
                } else {
                    None
                }
            })
            .or_else(|| {
                if !provider.key_env().is_empty() {
                    lookup(provider.key_env())
                } else {
                    None
                }
            })
            .or_else(|| {
                provider
                    .fallback_key_envs()
                    .iter()
                    .find_map(|k| lookup(k))
            })
            .unwrap_or_default();
        let cua_api_key = SecretApiKey::new(raw_api_key);

        let cua_http_url = non_empty(args.cua_base_url)
            .or_else(|| lookup("SKY_BRIDGE_CUA_BASE_URL"))
            .or_else(|| {
                if provider == ProviderId::DashScope {
                    non_empty(args.dashscope_http_url)
                        .or_else(|| lookup("DASHSCOPE_HTTP_URL"))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| provider.default_cua_http_url().to_owned());

        let cua_model = non_empty(args.sky_bridge_cua_model)
            .or_else(|| lookup("SKY_BRIDGE_CUA_MODEL"))
            .or_else(|| non_empty(args.cua_model))
            .or_else(|| lookup("CUA_MODEL"))
            .unwrap_or_else(|| provider.default_cua_model().to_owned());

        let raw_voice_provider = non_empty(args.voice_provider)
            .or_else(|| lookup("SKY_BRIDGE_VOICE_PROVIDER"))
            .unwrap_or_else(|| "auto".to_owned());
        let configured_voice_provider = VoiceProviderId::from_str_loose(&raw_voice_provider)
            .with_context(|| {
                format!(
                    "unsupported SKY_BRIDGE_VOICE_PROVIDER '{raw_voice_provider}' (expected one of: auto, dashscope, openai, gemini, stt, none)"
                )
            })?;

        let stt_url = non_empty(args.stt_url).or_else(|| lookup("SKY_BRIDGE_STT_URL"));
        let explicit_stt_model =
            non_empty(args.stt_model).or_else(|| lookup("SKY_BRIDGE_STT_MODEL"));

        let raw_voice_model = non_empty(args.voice_model)
            .or_else(|| lookup("SKY_BRIDGE_VOICE_MODEL"))
            .or_else(|| {
                if provider == ProviderId::DashScope
                    || configured_voice_provider == VoiceProviderId::DashScope
                {
                    non_empty(args.omni_model).or_else(|| lookup("OMNI_MODEL"))
                } else {
                    None
                }
            });

        let explicit_voice_ws_url = non_empty(args.voice_ws_url)
            .or_else(|| lookup("SKY_BRIDGE_VOICE_WS_URL"))
            .or_else(|| {
                if provider == ProviderId::DashScope
                    || configured_voice_provider == VoiceProviderId::DashScope
                {
                    non_empty(args.dashscope_realtime_ws_url)
                        .or_else(|| lookup("DASHSCOPE_REALTIME_WS_URL"))
                } else {
                    None
                }
            });

        let explicit_voice_name =
            non_empty(args.omni_voice).or_else(|| lookup("OMNI_VOICE"));

        let voice_lane = resolve_voice_lane(
            provider,
            &cua_api_key,
            configured_voice_provider,
            raw_voice_model,
            explicit_voice_ws_url,
            explicit_voice_name,
            stt_url,
            explicit_stt_model,
            &args.dashscope_api_key,
            &lookup,
        );

        let raw_coord_space = non_empty(args.coordinate_space)
            .or_else(|| lookup("SKY_BRIDGE_COORDINATE_SPACE"))
            .unwrap_or_else(|| "auto".to_owned());
        let coordinate_space = CoordinateSpace::parse_str(&raw_coord_space).with_context(|| {
            format!(
                "unsupported SKY_BRIDGE_COORDINATE_SPACE '{raw_coord_space}' (expected auto, pixels, or norm1000)"
            )
        })?;

        let host: IpAddr = args
            .host
            .parse()
            .with_context(|| format!("invalid bind host IP address '{}'", args.host))?;

        let bridge_sidecar_url =
            if args.no_bridge_sidecar || args.bridge_sidecar_url.trim().is_empty() {
                None
            } else {
                Some(args.bridge_sidecar_url.trim().to_owned())
            };

        let cfg = Self {
            host,
            port: args.port,
            tls_cert: args.tls_cert,
            tls_key: args.tls_key,
            provider,
            voice_provider: voice_lane.voice_provider,
            voice_protocol: voice_lane.voice_protocol,
            coordinate_space,
            dashscope_api_key: cua_api_key,
            voice_api_key: voice_lane.voice_api_key,
            dashscope_http_url: cua_http_url,
            dashscope_realtime_ws_url: voice_lane.voice_ws_url,
            stt_url: voice_lane.stt_url,
            stt_model: voice_lane.stt_model,
            stt_backend: voice_lane.stt_backend,
            omni_model: voice_lane.omni_model,
            omni_voice: voice_lane.omni_voice,
            cua_model,
            frame_settle_threshold: args.frame_settle_threshold,
            max_settle_ms: args.max_settle_ms,
            fresh_frame_timeout_ms: args.fresh_frame_timeout_ms,
            sliding_window_images: args.sliding_window_images,
            jpeg_quality: args.jpeg_quality,
            omni_image_interval_ms: args.omni_image_interval_ms,
            max_cua_turns: args.max_cua_turns,
            json_logs: args.json_logs,
            bridge_sidecar_url,
            trace_dir: if args.no_model_trace || args.trace_dir.as_os_str().is_empty() {
                None
            } else {
                Some(args.trace_dir)
            },
            trace_max_sessions: args.trace_max_sessions.max(1),
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn bind_addr(&self) -> SocketAddr {
        SocketAddr::new(self.host, self.port)
    }

    pub fn api_key(&self) -> &SecretApiKey {
        &self.dashscope_api_key
    }

    pub fn effective_voice_api_key(&self) -> &SecretApiKey {
        if !self.voice_api_key.is_empty() {
            &self.voice_api_key
        } else {
            &self.dashscope_api_key
        }
    }

    pub fn cua_http_url(&self) -> &str {
        &self.dashscope_http_url
    }

    pub fn voice_ws_url(&self) -> &str {
        &self.dashscope_realtime_ws_url
    }

    pub fn resolved_coord_space(&self) -> ResolvedCoordSpace {
        self.coordinate_space.resolve(self.provider, &self.cua_model)
    }

    pub fn validate(&self) -> Result<()> {
        if self.provider.key_required() && self.dashscope_api_key.is_empty() {
            bail!(
                "{} is missing for provider '{}'; set it in the environment or pass --env-file <path>",
                self.provider.key_env(),
                self.provider.as_str()
            );
        }
        if self.cua_model.trim().is_empty() {
            bail!("CUA model cannot be empty");
        }
        if self.provider != ProviderId::Fake && self.dashscope_http_url.trim().is_empty() {
            bail!("CUA HTTP endpoint URL cannot be empty");
        }
        if self.voice_protocol == VoiceProtocol::DashScopeRealtime {
            if self.omni_voice.eq_ignore_ascii_case("Cherry") {
                bail!(
                    "OMNI_VOICE 'Cherry' is forbidden on {} (triggers WebSocket 1007 InvalidParameter); use 'Tina'",
                    self.omni_model
                );
            }
            if self.omni_voice != OMNI_VOICE {
                bail!(
                    "unsupported OMNI_VOICE '{}'; verified DashScope voice must be '{}'",
                    self.omni_voice,
                    OMNI_VOICE
                );
            }
        }
        match (&self.tls_cert, &self.tls_key) {
            (Some(cert), Some(key)) => {
                if !cert.is_file() {
                    bail!("TLS certificate file does not exist: {}", cert.display());
                }
                if !key.is_file() {
                    bail!("TLS private key file does not exist: {}", key.display());
                }
            }
            (None, None) => {}
            _ => bail!("--tls-cert and --tls-key must be provided together"),
        }
        if self.sliding_window_images == 0 {
            bail!("--sliding-window-images (K) must be >= 1");
        }
        if !(1..=100).contains(&self.jpeg_quality) {
            bail!("--jpeg-quality must be between 1 and 100");
        }
        if !(0.0..=255.0).contains(&self.frame_settle_threshold) {
            bail!("--frame-settle-threshold must be between 0.0 and 255.0");
        }
        if self.max_cua_turns == 0 {
            bail!("--max-cua-turns must be >= 1");
        }
        Ok(())
    }

    pub fn redact(&self, text: &str) -> String {
        let step1 = redact_secrets(text, self.dashscope_api_key.expose());
        redact_secrets(&step1, self.voice_api_key.expose())
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_voice_lane<F>(
    cua_provider: ProviderId,
    cua_api_key: &SecretApiKey,
    configured: VoiceProviderId,
    raw_voice_model: Option<String>,
    explicit_voice_ws_url: Option<String>,
    explicit_voice_name: Option<String>,
    stt_url: Option<String>,
    explicit_stt_model: Option<String>,
    cli_dashscope_key: &Option<String>,
    lookup: &F,
) -> ResolvedVoiceLane
where
    F: Fn(&str) -> Option<String>,
{
    let disabled_lane = ResolvedVoiceLane {
        voice_provider: VoiceProviderId::None,
        voice_protocol: VoiceProtocol::None,
        voice_api_key: SecretApiKey::default(),
        voice_ws_url: String::new(),
        omni_model: String::new(),
        omni_voice: String::new(),
        stt_url: stt_url.clone(),
        stt_model: String::new(),
        stt_backend: None,
    };

    if raw_voice_model
        .as_deref()
        .is_some_and(is_voice_disabled_sentinel)
    {
        return disabled_lane;
    }

    let lookup_provider_key = |p: ProviderId| -> SecretApiKey {
        if p == cua_provider && !cua_api_key.is_empty() {
            return cua_api_key.clone();
        }
        if p == ProviderId::DashScope {
            if let Some(k) = non_empty(cli_dashscope_key.clone()) {
                return SecretApiKey::new(k);
            }
        }
        if !p.key_env().is_empty() {
            if let Some(k) = lookup(p.key_env()) {
                return SecretApiKey::new(k);
            }
        }
        for fb in p.fallback_key_envs() {
            if let Some(k) = lookup(fb) {
                return SecretApiKey::new(k);
            }
        }
        SecretApiKey::default()
    };

    let build_realtime = |vp: VoiceProviderId, p: ProviderId, key: SecretApiKey| -> ResolvedVoiceLane {
        let proto = p.default_voice_protocol();
        let model = raw_voice_model
            .clone()
            .or_else(|| p.default_voice_model().map(str::to_owned))
            .unwrap_or_default();
        let ws_url = explicit_voice_ws_url
            .clone()
            .or_else(|| p.default_voice_ws_url().map(str::to_owned))
            .unwrap_or_default();
        let default_voice = match proto {
            VoiceProtocol::DashScopeRealtime => OMNI_VOICE,
            VoiceProtocol::OpenAiRealtime => DEFAULT_OPENAI_VOICE,
            VoiceProtocol::GeminiLive => DEFAULT_GEMINI_VOICE,
            VoiceProtocol::Stt | VoiceProtocol::None => "",
        };
        let voice = explicit_voice_name
            .clone()
            .unwrap_or_else(|| default_voice.to_owned());
        ResolvedVoiceLane {
            voice_provider: vp,
            voice_protocol: proto,
            voice_api_key: key,
            voice_ws_url: ws_url,
            omni_model: model,
            omni_voice: voice,
            stt_url: stt_url.clone(),
            stt_model: String::new(),
            stt_backend: None,
        }
    };

    let build_stt = |backend: SttBackendKind,
                     key: SecretApiKey,
                     url: Option<String>,
                     default_model: &str|
     -> ResolvedVoiceLane {
        let model = explicit_stt_model
            .clone()
            .or_else(|| raw_voice_model.clone())
            .unwrap_or_else(|| default_model.to_owned());
        ResolvedVoiceLane {
            voice_provider: VoiceProviderId::Stt,
            voice_protocol: VoiceProtocol::Stt,
            voice_api_key: key,
            voice_ws_url: String::new(),
            omni_model: model.clone(),
            omni_voice: String::new(),
            stt_url: url,
            stt_model: model,
            stt_backend: Some(backend),
        }
    };

    match configured {
        VoiceProviderId::None => disabled_lane,
        VoiceProviderId::DashScope => {
            build_realtime(VoiceProviderId::DashScope, ProviderId::DashScope, lookup_provider_key(ProviderId::DashScope))
        }
        VoiceProviderId::OpenAi => {
            build_realtime(VoiceProviderId::OpenAi, ProviderId::OpenAi, lookup_provider_key(ProviderId::OpenAi))
        }
        VoiceProviderId::Gemini => {
            build_realtime(VoiceProviderId::Gemini, ProviderId::Gemini, lookup_provider_key(ProviderId::Gemini))
        }
        VoiceProviderId::Stt => {
            if let Some(url) = stt_url.clone() {
                let key = lookup_provider_key(ProviderId::Local);
                let key = if key.is_empty() {
                    lookup_provider_key(ProviderId::OpenAi)
                } else {
                    key
                };
                return build_stt(
                    SttBackendKind::OpenAiMultipart,
                    key,
                    Some(url),
                    DEFAULT_WHISPER_LOCAL_MODEL,
                );
            }
            let ds_key = lookup_provider_key(ProviderId::DeepSeek);
            if cua_provider == ProviderId::DeepSeek || !ds_key.is_empty() {
                return build_stt(
                    SttBackendKind::DeepSeekAsr,
                    ds_key,
                    None,
                    DEFAULT_DEEPSEEK_STT_MODEL,
                );
            }
            let oai_key = lookup_provider_key(ProviderId::OpenAi);
            if !oai_key.is_empty() {
                return build_stt(
                    SttBackendKind::OpenAiMultipart,
                    oai_key,
                    None,
                    DEFAULT_OPENAI_STT_MODEL,
                );
            }
            let gem_key = lookup_provider_key(ProviderId::Gemini);
            if !gem_key.is_empty() {
                return build_stt(
                    SttBackendKind::GeminiInlineWav,
                    gem_key,
                    None,
                    DEFAULT_GEMINI_STT_MODEL,
                );
            }
            disabled_lane
        }
        VoiceProviderId::Auto => {
            // 1. Offline Fake provider stays strictly zero-key / silent unless user overrides voice_provider.
            if cua_provider == ProviderId::Fake {
                return disabled_lane;
            }
            // 2. If active CUA provider has native Realtime WS, pair it directly.
            match cua_provider {
                ProviderId::DashScope => {
                    return build_realtime(
                        VoiceProviderId::DashScope,
                        ProviderId::DashScope,
                        cua_api_key.clone(),
                    );
                }
                ProviderId::OpenAi => {
                    return build_realtime(
                        VoiceProviderId::OpenAi,
                        ProviderId::OpenAi,
                        cua_api_key.clone(),
                    );
                }
                ProviderId::Gemini => {
                    return build_realtime(
                        VoiceProviderId::Gemini,
                        ProviderId::Gemini,
                        cua_api_key.clone(),
                    );
                }
                // 3. DeepSeek Direct uses native DeepSeek ASR STT fallback reusing DEEPSEEK_API_KEY.
                ProviderId::DeepSeek => {
                    return build_stt(
                        SttBackendKind::DeepSeekAsr,
                        cua_api_key.clone(),
                        stt_url.clone(),
                        DEFAULT_DEEPSEEK_STT_MODEL,
                    );
                }
                _ => {}
            }
            // 4. Loopback `whisper-local` if `SKY_BRIDGE_STT_URL` is configured.
            if let Some(url) = stt_url.clone() {
                let key = lookup_provider_key(ProviderId::Local);
                return build_stt(
                    SttBackendKind::OpenAiMultipart,
                    key,
                    Some(url),
                    DEFAULT_WHISPER_LOCAL_MODEL,
                );
            }
            // 5. Cross-provider Realtime pairing if another Realtime provider's key is present in env.
            for (vp, p) in [
                (VoiceProviderId::OpenAi, ProviderId::OpenAi),
                (VoiceProviderId::Gemini, ProviderId::Gemini),
                (VoiceProviderId::DashScope, ProviderId::DashScope),
            ] {
                let key = lookup_provider_key(p);
                if !key.is_empty() {
                    return build_realtime(vp, p, key);
                }
            }
            disabled_lane
        }
    }
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn is_voice_disabled_sentinel(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "none" | "off" | "disabled" | "false"
    )
}

fn lookup_env_or_dotenv(key: &str, dotenv_vars: &HashMap<String, String>) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            dotenv_vars
                .get(key)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
}

fn default_dotenv_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        paths.push(cwd.join(".env"));
        if let Some(parent) = cwd.parent() {
            paths.push(parent.join(".env"));
            if let Some(grandparent) = parent.parent() {
                paths.push(grandparent.join(".env"));
            }
        }
    }
    paths
}

pub fn load_dotenv_file(path: &Path) -> Result<HashMap<String, String>> {
    let content = std::fs::read_to_string(path)?;
    Ok(parse_dotenv_str(&content))
}

pub fn parse_dotenv_str(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for raw_line in content.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim_start();
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if key.is_empty() {
            continue;
        }
        let mut val = raw_val.trim();
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = &val[1..val.len() - 1];
        } else if let Some((uncommented, _)) = val.split_once(" #") {
            val = uncommented.trim_end();
        }
        map.insert(key.to_owned(), val.to_owned());
    }
    map
}

pub fn redact_secrets(input: &str, api_key: &str) -> String {
    let mut out = if !api_key.is_empty() && input.contains(api_key) {
        input.replace(api_key, "[REDACTED]")
    } else {
        input.to_owned()
    };

    if let Some(idx) = out.find("Bearer ") {
        let token_start = idx + "Bearer ".len();
        let token_len = out[token_start..]
            .chars()
            .take_while(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '+' | '/' | '=')
            })
            .map(char::len_utf8)
            .sum::<usize>();
        if token_len > 0 {
            out.replace_range(token_start..token_start + token_len, "[REDACTED]");
        }
    }

    for prefix in ["sk-", "AIza"] {
        let mut search_from = 0;
        while let Some(rel) = out[search_from..].find(prefix) {
            let start = search_from + rel;
            let len = out[start..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .map(char::len_utf8)
                .sum::<usize>();
            if len >= 8 {
                out.replace_range(start..start + len, "[REDACTED]");
                search_from = start + "[REDACTED]".len();
            } else {
                search_from = start + prefix.len();
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_test_config() -> AgentServerConfig {
        AgentServerConfig {
            host: "127.0.0.1".parse().unwrap(),
            port: DEFAULT_PORT,
            tls_cert: None,
            tls_key: None,
            provider: ProviderId::DashScope,
            voice_provider: VoiceProviderId::DashScope,
            voice_protocol: VoiceProtocol::DashScopeRealtime,
            coordinate_space: CoordinateSpace::Auto,
            dashscope_api_key: SecretApiKey::new("unit_test_dummy_key"),
            voice_api_key: SecretApiKey::new("unit_test_dummy_key"),
            dashscope_http_url: DEFAULT_DASHSCOPE_HTTP_URL.to_owned(),
            dashscope_realtime_ws_url: DEFAULT_DASHSCOPE_REALTIME_WS_URL.to_owned(),
            stt_url: None,
            stt_model: String::new(),
            stt_backend: None,
            omni_model: OMNI_MODEL.to_owned(),
            omni_voice: OMNI_VOICE.to_owned(),
            cua_model: CUA_MODEL.to_owned(),
            frame_settle_threshold: DEFAULT_FRAME_SETTLE_THRESHOLD,
            max_settle_ms: DEFAULT_MAX_SETTLE_MS,
            fresh_frame_timeout_ms: DEFAULT_FRESH_FRAME_TIMEOUT_MS,
            sliding_window_images: DEFAULT_SLIDING_WINDOW_IMAGES,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
            omni_image_interval_ms: DEFAULT_OMNI_IMAGE_INTERVAL_MS,
            max_cua_turns: DEFAULT_MAX_CUA_TURNS,
            json_logs: false,
            bridge_sidecar_url: None,
            trace_dir: None,
            trace_max_sessions: DEFAULT_TRACE_MAX_SESSIONS,
        }
    }

    fn empty_cli() -> CliArgs {
        CliArgs {
            host: DEFAULT_HOST.to_owned(),
            port: DEFAULT_PORT,
            tls_cert: None,
            tls_key: None,
            env_file: None,
            provider: None,
            voice_provider: None,
            stt_url: None,
            stt_model: None,
            api_key: None,
            dashscope_api_key: None,
            cua_base_url: None,
            dashscope_http_url: None,
            voice_ws_url: None,
            dashscope_realtime_ws_url: None,
            voice_model: None,
            omni_model: None,
            omni_voice: None,
            sky_bridge_cua_model: None,
            cua_model: None,
            coordinate_space: None,
            frame_settle_threshold: DEFAULT_FRAME_SETTLE_THRESHOLD,
            max_settle_ms: DEFAULT_MAX_SETTLE_MS,
            fresh_frame_timeout_ms: DEFAULT_FRESH_FRAME_TIMEOUT_MS,
            sliding_window_images: DEFAULT_SLIDING_WINDOW_IMAGES,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
            omni_image_interval_ms: DEFAULT_OMNI_IMAGE_INTERVAL_MS,
            max_cua_turns: DEFAULT_MAX_CUA_TURNS,
            json_logs: false,
            bridge_sidecar_url: DEFAULT_BRIDGE_SIDECAR_URL.to_owned(),
            no_bridge_sidecar: true,
            trace_dir: PathBuf::from(DEFAULT_TRACE_DIR),
            no_model_trace: true,
            trace_max_sessions: DEFAULT_TRACE_MAX_SESSIONS,
        }
    }

    #[test]
    fn dotenv_parser_handles_export_quotes_and_comments() {
        let sample = r#"
            # Comment line
            export DASHSCOPE_API_KEY="placeholder_unit_test_credential"
            DASHSCOPE_HTTP_URL='https://example.invalid/v1/chat/completions'
            SKY_BRIDGE_PORT=9001 # inline comment
        "#;
        let parsed = parse_dotenv_str(sample);
        assert_eq!(
            parsed.get("DASHSCOPE_API_KEY").map(String::as_str),
            Some("placeholder_unit_test_credential")
        );
        assert_eq!(parsed.get("SKY_BRIDGE_PORT").map(String::as_str), Some("9001"));
    }

    #[test]
    fn secret_key_never_leaks_in_debug_or_redactor() {
        let key = SecretApiKey::new("unit_test_secret_token_value");
        assert_eq!(format!("{key:?}"), "\"[REDACTED]\"");
        let msg = "upstream failed with Authorization: Bearer unit_test_secret_token_value";
        let scrubbed = redact_secrets(msg, key.expose());
        assert!(!scrubbed.contains("unit_test_secret_token_value"));
    }

    #[test]
    fn rejects_cherry_voice_on_dashscope_and_allows_keyless_local_and_fake_providers() {
        let mut cfg = base_test_config();
        cfg.omni_voice = "Cherry".to_owned();
        assert!(cfg.validate().is_err());

        cfg.omni_voice = OMNI_VOICE.to_owned();
        assert!(cfg.validate().is_ok());

        cfg.provider = ProviderId::Local;
        cfg.voice_protocol = VoiceProtocol::None;
        cfg.dashscope_api_key = SecretApiKey::new("");
        cfg.omni_model.clear();
        cfg.omni_voice.clear();
        cfg.dashscope_http_url = ProviderId::Local.default_cua_http_url().to_owned();
        cfg.cua_model = ProviderId::Local.default_cua_model().to_owned();
        assert!(cfg.validate().is_ok());

        // Fake provider allows zero key and empty HTTP URL.
        let mut fake_env = HashMap::new();
        fake_env.insert("SKY_BRIDGE_PROVIDER".to_owned(), "fake".to_owned());
        let fake_cfg =
            AgentServerConfig::from_cli_with_lookup(empty_cli(), |k| fake_env.get(k).cloned())
                .unwrap();
        assert_eq!(fake_cfg.provider, ProviderId::Fake);
        assert_eq!(fake_cfg.cua_model, "demo");
        assert_eq!(fake_cfg.voice_protocol, VoiceProtocol::None);
    }

    #[test]
    fn resolves_cross_provider_voice_pairing_and_stt_fallbacks() {
        // 1. Anthropic CUA alone -> VoiceProtocol::None
        let mut env1 = HashMap::new();
        env1.insert("SKY_BRIDGE_PROVIDER".to_owned(), "anthropic".to_owned());
        env1.insert("ANTHROPIC_API_KEY".to_owned(), "sk-ant-test-12345678".to_owned());
        env1.insert("SKY_BRIDGE_CUA_MODEL".to_owned(), "claude-haiku-5-5".to_owned());
        let cfg1 =
            AgentServerConfig::from_cli_with_lookup(empty_cli(), |k| env1.get(k).cloned()).unwrap();
        assert_eq!(cfg1.provider, ProviderId::Anthropic);
        assert_eq!(cfg1.voice_protocol, VoiceProtocol::None);
        assert_eq!(cfg1.resolved_coord_space(), ResolvedCoordSpace::Pixels);

        // 2. Anthropic CUA + OpenAI Realtime voice pairing via env auto-detect
        let mut env2 = env1.clone();
        env2.insert("OPENAI_API_KEY".to_owned(), "sk-oai-voice-key".to_owned());
        let cfg2 =
            AgentServerConfig::from_cli_with_lookup(empty_cli(), |k| env2.get(k).cloned()).unwrap();
        assert_eq!(cfg2.provider, ProviderId::Anthropic);
        assert_eq!(cfg2.voice_provider, VoiceProviderId::OpenAi);
        assert_eq!(cfg2.voice_protocol, VoiceProtocol::OpenAiRealtime);
        assert_eq!(cfg2.api_key().expose(), "sk-ant-test-12345678");
        assert_eq!(cfg2.effective_voice_api_key().expose(), "sk-oai-voice-key");

        // 3. DeepSeek Direct -> automatic DeepSeek ASR STT fallback
        let mut env3 = HashMap::new();
        env3.insert("SKY_BRIDGE_PROVIDER".to_owned(), "deepseek".to_owned());
        env3.insert("DEEPSEEK_API_KEY".to_owned(), "sk-ds-direct-key".to_owned());
        let cfg3 =
            AgentServerConfig::from_cli_with_lookup(empty_cli(), |k| env3.get(k).cloned()).unwrap();
        assert_eq!(cfg3.provider, ProviderId::DeepSeek);
        assert_eq!(cfg3.voice_protocol, VoiceProtocol::Stt);
        assert_eq!(cfg3.stt_backend, Some(SttBackendKind::DeepSeekAsr));
        assert_eq!(cfg3.stt_model, "deepseek:asr");

        // 4. Local CUA + loopback SKY_BRIDGE_STT_URL -> whisper-local STT
        let mut env4 = HashMap::new();
        env4.insert("SKY_BRIDGE_PROVIDER".to_owned(), "local".to_owned());
        env4.insert(
            "SKY_BRIDGE_STT_URL".to_owned(),
            "http://127.0.0.1:8080/v1/audio/transcriptions".to_owned(),
        );
        let cfg4 =
            AgentServerConfig::from_cli_with_lookup(empty_cli(), |k| env4.get(k).cloned()).unwrap();
        assert_eq!(cfg4.provider, ProviderId::Local);
        assert_eq!(cfg4.voice_protocol, VoiceProtocol::Stt);
        assert_eq!(cfg4.stt_backend, Some(SttBackendKind::OpenAiMultipart));
        assert_eq!(cfg4.stt_model, "whisper-local");

        // 5. Explicit SKY_BRIDGE_VOICE_PROVIDER=none disables voice even when keys exist
        let mut env5 = env2.clone();
        env5.insert("SKY_BRIDGE_VOICE_PROVIDER".to_owned(), "none".to_owned());
        let cfg5 =
            AgentServerConfig::from_cli_with_lookup(empty_cli(), |k| env5.get(k).cloned()).unwrap();
        assert_eq!(cfg5.voice_protocol, VoiceProtocol::None);
    }
}
