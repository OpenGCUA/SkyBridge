use anyhow::{bail, Context, Result};
use clap::Parser;
use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

pub const DEFAULT_DASHSCOPE_HTTP_URL: &str =
    "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions";
pub const DEFAULT_DASHSCOPE_REALTIME_WS_URL: &str =
    "wss://dashscope.aliyuncs.com/api-ws/v1/realtime";
pub const OMNI_MODEL: &str = "qwen3.8-omni-flash-realtime";
pub const CUA_MODEL: &str = "deepseek-v4.1-flash-1214";
pub const OMNI_VOICE: &str = "Tina";
pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 8765;
pub const DEFAULT_FRAME_SETTLE_THRESHOLD: f32 = 2.5;
pub const DEFAULT_MAX_SETTLE_MS: u64 = 120;
pub const DEFAULT_FRESH_FRAME_TIMEOUT_MS: u64 = 350;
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
    about = "Pure Qwen3.8-Omni + DeepSeek-V4.1-Flash cascade Agent Server built on sky-bridge-server-kit"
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

    /// Optional `.env` file path loaded at startup if `DASHSCOPE_API_KEY` is unset.
    #[arg(long, env = "SKY_BRIDGE_ENV_FILE")]
    pub env_file: Option<PathBuf>,

    /// DashScope API key (read from environment or `.env` at runtime; never hardcoded).
    #[arg(long, env = "DASHSCOPE_API_KEY", hide_env_values = true)]
    pub dashscope_api_key: Option<String>,

    /// DashScope OpenAI-compatible HTTP chat completions endpoint.
    #[arg(
        long,
        env = "DASHSCOPE_HTTP_URL",
        default_value = DEFAULT_DASHSCOPE_HTTP_URL
    )]
    pub dashscope_http_url: String,

    /// DashScope Realtime WebSocket endpoint for Qwen3.8-Omni.
    #[arg(
        long,
        env = "DASHSCOPE_REALTIME_WS_URL",
        default_value = DEFAULT_DASHSCOPE_REALTIME_WS_URL
    )]
    pub dashscope_realtime_ws_url: String,

    /// Omni voice/multimodal model identifier.
    #[arg(long, env = "OMNI_MODEL", default_value = OMNI_MODEL)]
    pub omni_model: String,

    /// Omni TTS voice name (must be `"Tina"` on `qwen3.8-omni-flash-realtime`).
    #[arg(long, env = "OMNI_VOICE", default_value = OMNI_VOICE)]
    pub omni_voice: String,

    /// Streaming Computer-Use Agent (CUA) vision model identifier.
    #[arg(long, env = "CUA_MODEL", default_value = CUA_MODEL)]
    pub cua_model: String,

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
            .field("dashscope_api_key", &"[REDACTED]")
            .field("omni_model", &self.omni_model)
            .field("omni_voice", &self.omni_voice)
            .field("cua_model", &self.cua_model)
            .field("bridge_sidecar_url", &self.bridge_sidecar_url)
            .field("trace_dir", &self.trace_dir)
            .finish()
    }
}

/// Validated runtime configuration shared across all sessions of `omni-deepseek-cascade`.
#[derive(Clone, Debug)]
pub struct AgentServerConfig {
    pub host: IpAddr,
    pub port: u16,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub dashscope_api_key: SecretApiKey,
    pub dashscope_http_url: String,
    pub dashscope_realtime_ws_url: String,
    pub omni_model: String,
    pub omni_voice: String,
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

        let raw_api_key = args
            .dashscope_api_key
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("DASHSCOPE_API_KEY")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .or_else(|| {
                dotenv_vars
                    .get("DASHSCOPE_API_KEY")
                    .cloned()
                    .filter(|v| !v.trim().is_empty())
            })
            .unwrap_or_default();

        let dashscope_http_url = if args.dashscope_http_url == DEFAULT_DASHSCOPE_HTTP_URL {
            dotenv_vars
                .get("DASHSCOPE_HTTP_URL")
                .cloned()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or(args.dashscope_http_url)
        } else {
            args.dashscope_http_url
        };

        let dashscope_realtime_ws_url =
            if args.dashscope_realtime_ws_url == DEFAULT_DASHSCOPE_REALTIME_WS_URL {
                dotenv_vars
                    .get("DASHSCOPE_REALTIME_WS_URL")
                    .cloned()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or(args.dashscope_realtime_ws_url)
            } else {
                args.dashscope_realtime_ws_url
            };

        let host: IpAddr = args
            .host
            .parse()
            .with_context(|| format!("invalid bind host IP address '{}'", args.host))?;

        let bridge_sidecar_url = if args.no_bridge_sidecar || args.bridge_sidecar_url.trim().is_empty()
        {
            None
        } else {
            Some(args.bridge_sidecar_url.trim().to_owned())
        };

        let cfg = Self {
            host,
            port: args.port,
            tls_cert: args.tls_cert,
            tls_key: args.tls_key,
            dashscope_api_key: SecretApiKey::new(raw_api_key),
            dashscope_http_url,
            dashscope_realtime_ws_url,
            omni_model: args.omni_model,
            omni_voice: args.omni_voice,
            cua_model: args.cua_model,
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

    pub fn validate(&self) -> Result<()> {
        if self.dashscope_api_key.is_empty() {
            bail!(
                "DASHSCOPE_API_KEY is missing; set it in the environment or pass --env-file <path>"
            );
        }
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
        redact_secrets(text, self.dashscope_api_key.expose())
    }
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

    let mut search_from = 0;
    while let Some(rel) = out[search_from..].find("sk-") {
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
            search_from = start + 3;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn rejects_cherry_voice_and_accepts_tina_defaults() {
        let mut cfg = AgentServerConfig {
            host: "127.0.0.1".parse().unwrap(),
            port: DEFAULT_PORT,
            tls_cert: None,
            tls_key: None,
            dashscope_api_key: SecretApiKey::new("unit_test_dummy_key"),
            dashscope_http_url: DEFAULT_DASHSCOPE_HTTP_URL.to_owned(),
            dashscope_realtime_ws_url: DEFAULT_DASHSCOPE_REALTIME_WS_URL.to_owned(),
            omni_model: OMNI_MODEL.to_owned(),
            omni_voice: "Cherry".to_owned(),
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
        };
        assert!(cfg.validate().is_err());

        cfg.omni_voice = OMNI_VOICE.to_owned();
        assert!(cfg.validate().is_ok());
    }
}
