use crate::local_audio::LocalAudioPlayer;
use crate::profile_vault::{
    current_active_vault_profile, open_skydive_app, profile_key_for_mode,
    switch_vault_and_restart_skydive,
};
use crate::route_watchdog::{
    hosts_has_route_entry, RouteLeaseClient, LAUNCH_DAEMON_PLIST_PATH,
};
use crate::trajectories::{
    delete_trajectory_session, list_trajectories, load_trajectory_detail,
    resolve_trajectory_media_path, serve_file_with_range, TrajectorySummary,
};
use crate::upstream_router::{BridgeRoutingMode, DynamicUpstreamTarget};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sky_bridge_protocol::RunningSplitProxy;
use sky_bridge_server_kit::lanes::discover_models;
use sky_bridge_server_kit::providers::{
    all_presets, preset as provider_preset, ProviderId, ProviderPresetSpec, VoiceProviderId,
};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tracing::{info, warn};

pub const DEFAULT_ADMIN_ADDR: &str = "127.0.0.1:8766";
pub const DEFAULT_CUSTOM_UPSTREAM_URL: &str = "http://127.0.0.1:8765";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentServerPreset {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersistedBridgeConfig {
    pub mode: BridgeRoutingMode,
    pub upstream_url: String,
    pub local_audio_enabled: bool,
    pub presets: Vec<AgentServerPreset>,
}

impl Default for PersistedBridgeConfig {
    fn default() -> Self {
        Self {
            mode: BridgeRoutingMode::Custom,
            upstream_url: DEFAULT_CUSTOM_UPSTREAM_URL.to_owned(),
            local_audio_enabled: true,
            presets: vec![AgentServerPreset {
                name: "Local Default Server (127.0.0.1:8765)".to_owned(),
                url: "http://127.0.0.1:8765".to_owned(),
            }],
        }
    }
}

impl PersistedBridgeConfig {
    pub fn load_or_default(path: &Path) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(mut parsed) = serde_json::from_str::<Self>(&raw) {
                parsed.presets.retain(|p| {
                    let u = p.url.trim();
                    u.starts_with("http://") || u.starts_with("https://")
                });
                if parsed.presets.is_empty() {
                    parsed.presets = Self::default().presets;
                }
                if !parsed.upstream_url.starts_with("http://")
                    && !parsed.upstream_url.starts_with("https://")
                {
                    parsed.upstream_url = DEFAULT_CUSTOM_UPSTREAM_URL.to_owned();
                }
                return parsed;
            }
        }
        Self::default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let _ = fs::write(path, bytes);
        }
    }
}

pub struct ManagedAgentSpec {
    pub binary_path: PathBuf,
    pub env_file: Option<PathBuf>,
    pub trace_dir: PathBuf,
    pub log_path: PathBuf,
}

pub struct BridgeControlState {
    pub config_path: PathBuf,
    pub persisted: Mutex<PersistedBridgeConfig>,
    pub target: Arc<RwLock<DynamicUpstreamTarget>>,
    pub split_proxy: Option<Arc<RunningSplitProxy>>,
    pub route_lease: Arc<RouteLeaseClient>,
    pub local_audio: Arc<LocalAudioPlayer>,
    pub app_support_dir: Option<PathBuf>,
    pub skydive_app_override: Option<PathBuf>,
    pub probe_client: reqwest::Client,
    pub managed_agent_spec: Option<ManagedAgentSpec>,
    pub managed_agent_child: Mutex<Option<Child>>,
    pub trace_dir: PathBuf,
    pub admin_base_url: String,
}

#[derive(Debug, Deserialize)]
pub struct SwitchModeRequest {
    pub mode: BridgeRoutingMode,
    pub upstream_url: Option<String>,
    pub preset_name: Option<String>,
    pub relaunch_skydive: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct AudioToggleRequest {
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct PresetMutationRequest {
    pub action: String, // "add" | "remove"
    pub name: Option<String>,
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderPresetStatus {
    pub id: String,
    pub name: String,
    pub key_env: String,
    pub key_required: bool,
    pub key_configured: bool,
    pub key_hint: Option<String>,
    pub key_help_url: Option<String>,
    pub voice_supported: bool,
    pub realtime_voice_supported: bool,
    pub stt_supported: bool,
    pub default_voice_model: Option<String>,
    pub default_cua_model: String,
    pub default_base_url: String,
    pub custom_base_url_supported: bool,
    pub curated_cua_models: Vec<String>,
}

fn find_provider_preset(raw: &str) -> Option<&'static ProviderPresetSpec> {
    ProviderId::from_str_loose(raw).map(provider_preset)
}

#[derive(Debug, Deserialize)]
pub struct ModelsDiscoveryQuery {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
}

#[derive(Clone, Debug)]
struct ManagedAgentStatusSnapshot {
    provider: String,
    key_env: String,
    key_configured: bool,
    key_hint: Option<String>,
    ready_to_start: bool,
    cua_model: String,
    voice_model: Option<String>,
    base_url: Option<String>,
    voice_supported: bool,
    voice_provider: String,
    stt_url: Option<String>,
    providers: Vec<ProviderPresetStatus>,
}

#[derive(Debug, Deserialize)]
pub struct LocalAgentActionRequest {
    pub action: String, // "start" | "stop" | "save_config" | "save_key" | "clear_key"
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub cua_model: Option<String>,
    #[serde(default)]
    pub voice_model: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub voice_provider: Option<String>,
    #[serde(default)]
    pub stt_url: Option<String>,
    #[serde(default)]
    pub dashscope_api_key: Option<String>,
}

pub fn build_admin_router(state: Arc<BridgeControlState>) -> Router {
    Router::new()
        .route("/admin/v1/status", get(handle_status))
        .route("/admin/v1/models", get(handle_list_models))
        .route("/admin/v1/switch", post(handle_switch))
        .route("/admin/v1/audio", post(handle_audio_toggle))
        .route("/admin/v1/presets", post(handle_presets))
        .route("/admin/v1/local-agent", post(handle_local_agent))
        .route("/admin/v1/open-client", post(handle_open_skydive))
        .route("/admin/v1/trajectories", get(handle_list_trajectories))
        .route(
            "/admin/v1/trajectories/{folder}",
            get(handle_get_trajectory).delete(handle_delete_trajectory),
        )
        .route(
            "/admin/v1/trajectories/{folder}/files/{filename}",
            get(handle_get_trajectory_file),
        )
        .route("/bridge-sidecar/v1/tts-pcm24k", post(handle_sidecar_tts_pcm))
        .route("/bridge-sidecar/v1/tts-flush", post(handle_sidecar_tts_flush))
        .with_state(state)
}

async fn probe_upstream_health(client: &reqwest::Client, url: &str) -> (bool, Option<f64>, Option<String>) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return (false, None, Some("empty upstream URL".to_owned()));
    }
    let t0 = Instant::now();
    let base = trimmed
        .trim_end_matches('/')
        .trim_end_matches("/realtime/sd")
        .trim_end_matches("/v1/connect");
    let health_url = format!("{base}/healthz");
    match client.get(&health_url).timeout(Duration::from_millis(1_200)).send().await {
        Ok(resp) if resp.status().is_success() => {
            (true, Some(round2(t0.elapsed().as_secs_f64() * 1000.0)), None)
        }
        Ok(resp) => (
            false,
            Some(round2(t0.elapsed().as_secs_f64() * 1000.0)),
            Some(format!("HTTP {}", resp.status().as_u16())),
        ),
        Err(e) => (false, None, Some(e.to_string())),
    }
}

fn is_local_cert_trusted() -> bool {
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    let leaf = PathBuf::from(home).join(".local/share/sky-bridge-certs/chatgpt.com.pem");
    if !leaf.is_file() {
        return false;
    }
    std::process::Command::new("/usr/bin/security")
        .args(["verify-cert", "-c"])
        .arg(&leaf)
        .args(["-p", "ssl"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn is_boot_route_daemon_installed() -> bool {
    Path::new(LAUNCH_DAEMON_PLIST_PATH).is_file()
}

fn is_system_hosts_route_installed() -> bool {
    fs::read_to_string("/etc/hosts")
        .map(|s| hosts_has_route_entry(&s))
        .unwrap_or(false)
}

async fn is_managed_child_running(lock: &Mutex<Option<Child>>) -> bool {
    let mut guard = lock.lock().await;
    if let Some(child) = guard.as_mut() {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => {
                *guard = None;
                false
            }
            Ok(None) => true,
        }
    } else {
        false
    }
}

async fn handle_status(State(state): State<Arc<BridgeControlState>>) -> impl IntoResponse {
    let (mode, upstream_url) = {
        let g = state.target.read().unwrap();
        (g.mode, g.upstream_url.clone())
    };
    let presets = state.persisted.lock().await.presets.clone();
    let (healthy, rtt_ms, err_msg) = if mode == BridgeRoutingMode::Custom {
        probe_upstream_health(&state.probe_client, &upstream_url).await
    } else {
        (true, None, None)
    };

    let vault_profile = state
        .app_support_dir
        .as_deref()
        .map(current_active_vault_profile)
        .unwrap_or_else(|| "disabled".to_owned());

    let (intercepted, passthrough) = state
        .split_proxy
        .as_ref()
        .map(|p| {
            (
                p.stats.intercepted_connections.load(Ordering::Relaxed),
                p.stats.passthrough_connections.load(Ordering::Relaxed),
            )
        })
        .unwrap_or((0, 0));

    let scheme = if upstream_url.starts_with("https://") {
        "https"
    } else {
        "http"
    };

    let managed_running = is_managed_child_running(&state.managed_agent_child).await;
    let managed_snapshot = inspect_managed_agent_status(state.managed_agent_spec.as_ref());
    let managed_log_path = state
        .managed_agent_spec
        .as_ref()
        .map(|s| s.log_path.display().to_string());
    let trace_dir = state.trace_dir.display().to_string();
    let trajectory_count = list_trajectories(&state.trace_dir).len();
    let compatibility = state.route_lease.watchdog_compatibility().await;
    let route_watchdog_ready = compatibility == Some(true);
    // A hosts entry alone can survive a failed PF load or a watchdog restart.
    let system_route_installed =
        route_watchdog_ready && state.route_lease.is_lease_held() && is_system_hosts_route_installed();
    let route_error = if mode == BridgeRoutingMode::Custom && !system_route_installed {
        state.route_lease.last_error()
    } else {
        None
    };

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "mode": mode,
            "upstream_url": upstream_url,
            "upstream_scheme": scheme,
            "upstream_healthy": healthy,
            "upstream_rtt_ms": rtt_ms,
            "upstream_error": err_msg,
            "presets": presets,
            "active_vault_profile": vault_profile,
            "system_route_installed": system_route_installed,
            "route_error": route_error,
            "route_watchdog_ready": route_watchdog_ready,
            "watchdog_update_required": compatibility == Some(false),
            "cert_trusted": is_local_cert_trusted(),
            "boot_route_daemon_installed": is_boot_route_daemon_installed(),
            "local_audio_enabled": state.local_audio.is_enabled(),
            "audio_device_name": state.local_audio.device_name(),
            "intercepted_connections": intercepted,
            "passthrough_connections": passthrough,
            "managed_local_agent_available": state.managed_agent_spec.is_some(),
            "managed_local_agent_running": managed_running,
            "managed_local_agent_key_configured": managed_snapshot.key_configured,
            "managed_local_agent_key_hint": managed_snapshot.key_hint,
            "managed_local_agent_ready_to_start": managed_snapshot.ready_to_start,
            "managed_local_agent_log_path": managed_log_path,
            "managed_local_agent_provider": managed_snapshot.provider,
            "managed_local_agent_cua_model": managed_snapshot.cua_model,
            "managed_local_agent_voice_model": managed_snapshot.voice_model,
            "managed_local_agent_base_url": managed_snapshot.base_url,
            "managed_local_agent_voice_supported": managed_snapshot.voice_supported,
            "managed_local_agent_voice_provider": managed_snapshot.voice_provider,
            "managed_local_agent_stt_url": managed_snapshot.stt_url,
            "managed_local_agent_providers": managed_snapshot.providers,
            "trace_dir": trace_dir,
            "trajectory_count": trajectory_count,
        })),
    )
}

async fn handle_list_models(
    State(state): State<Arc<BridgeControlState>>,
    Query(query): Query<ModelsDiscoveryQuery>,
) -> Response {
    let Some(raw_provider) = query.provider.as_deref().map(str::trim) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "missing required query parameter 'provider'",
            })),
        )
            .into_response();
    };
    if raw_provider.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "query parameter 'provider' cannot be empty",
            })),
        )
            .into_response();
    }
    let Some(provider_id) = ProviderId::from_str_loose(raw_provider) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": format!("unsupported provider '{raw_provider}'"),
            })),
        )
            .into_response();
    };

    let env_map = state
        .managed_agent_spec
        .as_ref()
        .and_then(|s| s.env_file.as_deref())
        .map(read_env_map)
        .unwrap_or_default();
    let active_provider_id = lookup_env_key(&env_map, "SKY_BRIDGE_PROVIDER")
        .and_then(|raw| ProviderId::from_str_loose(&raw))
        .unwrap_or(ProviderId::DashScope);

    let spec = provider_preset(provider_id);
    let stored_key = resolve_provider_key(&env_map, spec);
    let effective_base_url = query
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            if active_provider_id == provider_id {
                lookup_env_key(&env_map, "SKY_BRIDGE_CUA_BASE_URL").or_else(|| {
                    if provider_id == ProviderId::DashScope {
                        lookup_env_key(&env_map, "DASHSCOPE_HTTP_URL")
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        });

    match discover_models(
        provider_id,
        effective_base_url.as_deref(),
        stored_key.as_deref(),
    )
    .await
    {
        Ok(models) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "provider": provider_id.as_str(),
                "models": models,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "ok": false,
                "provider": provider_id.as_str(),
                "error": format!("model discovery failed: {err}"),
            })),
        )
            .into_response(),
    }
}

async fn handle_switch(
    State(state): State<Arc<BridgeControlState>>,
    Json(req): Json<SwitchModeRequest>,
) -> Response {
    let mut cfg = state.persisted.lock().await;
    if let Some(raw_url) = req.upstream_url.as_deref() {
        let clean = normalize_upstream_url(raw_url);
        if clean.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "upstream_url must start with http:// or https://" })),
            )
                .into_response();
        }
        cfg.upstream_url = clean.clone();
        if !cfg.presets.iter().any(|p| p.url == clean) {
            let label = req
                .preset_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| clean.clone());
            cfg.presets.push(AgentServerPreset {
                name: label,
                url: clean,
            });
        }
    }
    cfg.mode = req.mode;
    let effective_url = cfg.upstream_url.clone();
    cfg.save(&state.config_path);
    drop(cfg);

    // 1. Hot-flip dynamic upstream target and L4 split-proxy interception flag (`0 sudo`!)
    {
        let mut g = state.target.write().unwrap();
        g.mode = req.mode;
        g.upstream_url = effective_url.clone();
    }
    if let Some(proxy) = state.split_proxy.as_ref() {
        proxy.set_intercept_enabled(req.mode == BridgeRoutingMode::Custom);
    }
    state.local_audio.flush();

    // 1b. Synchronize on-demand `/etc/hosts` + `pf` route with the root Route Watchdog daemon
    //     (active ONLY in Custom mode while sky-bridge holds an open Unix socket lease;
    //      immediately removed on Official mode, exit, or crash — zero `sudo` prompts!).
    let route_synced = state
        .route_lease
        .set_active(req.mode == BridgeRoutingMode::Custom)
        .await;
    if req.mode == BridgeRoutingMode::Custom && !route_synced {
        debug_or_warn_route_not_synced(&state.route_lease).await;
    }

    // 2. Atomically switch `Tasks` SQLite profile vault (`Tasks.vault/official` <-> `Tasks.vault/custom_<hash>`)
    //    and gracefully restart `Skydive.app` if requested!
    let profile_key = profile_key_for_mode(req.mode == BridgeRoutingMode::Official, &effective_url);
    let mut vault_warning: Option<String> = None;
    if let Some(support_dir) = state.app_support_dir.as_deref() {
        let relaunch = req.relaunch_skydive.unwrap_or(true);
        if let Err(err) = switch_vault_and_restart_skydive(
            support_dir,
            &profile_key,
            state.skydive_app_override.as_deref(),
            relaunch,
        )
        .await
        {
            warn!(%err, "vault switch warning");
            vault_warning = Some(err.to_string());
        }
    }

    info!(
        mode = req.mode.as_str(),
        upstream_url = %effective_url,
        vault_profile = %profile_key,
        "switched Skydive Bridge routing mode"
    );

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "mode": req.mode,
            "upstream_url": effective_url,
            "active_vault_profile": profile_key,
            "warning": vault_warning,
        })),
    )
        .into_response()
}

async fn debug_or_warn_route_not_synced(route_lease: &RouteLeaseClient) {
    if route_lease.probe_watchdog_ready().await {
        warn!("Route Watchdog is reachable but failed to confirm Custom route activation within 1.5s");
    } else {
        info!("Route Watchdog daemon not installed yet; custom route will auto-activate after bootstrap");
    }
}

async fn handle_audio_toggle(
    State(state): State<Arc<BridgeControlState>>,
    Json(req): Json<AudioToggleRequest>,
) -> impl IntoResponse {
    state.local_audio.set_enabled(req.enabled);
    let mut cfg = state.persisted.lock().await;
    cfg.local_audio_enabled = req.enabled;
    cfg.save(&state.config_path);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "local_audio_enabled": state.local_audio.is_enabled(),
        })),
    )
}

async fn handle_presets(
    State(state): State<Arc<BridgeControlState>>,
    Json(req): Json<PresetMutationRequest>,
) -> impl IntoResponse {
    let mut cfg = state.persisted.lock().await;
    let clean_url = normalize_upstream_url(&req.url);
    match req.action.as_str() {
        "remove" => {
            cfg.presets.retain(|p| p.url != req.url.trim() && p.url != clean_url);
        }
        _ => {
            if !clean_url.is_empty() && !cfg.presets.iter().any(|p| p.url == clean_url) {
                let name = req
                    .name
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| clean_url.clone());
                cfg.presets.push(AgentServerPreset {
                    name,
                    url: clean_url,
                });
            }
        }
    }
    cfg.save(&state.config_path);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "presets": cfg.presets,
        })),
    )
}

fn local_agent_ok_response(running: bool, snapshot: &ManagedAgentStatusSnapshot) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "managed_local_agent_running": running,
            "managed_local_agent_provider": snapshot.provider,
            "managed_local_agent_key_configured": snapshot.key_configured,
            "managed_local_agent_key_hint": snapshot.key_hint,
            "managed_local_agent_ready_to_start": snapshot.ready_to_start,
            "managed_local_agent_cua_model": snapshot.cua_model,
            "managed_local_agent_voice_model": snapshot.voice_model,
            "managed_local_agent_base_url": snapshot.base_url,
            "managed_local_agent_voice_supported": snapshot.voice_supported,
            "managed_local_agent_voice_provider": snapshot.voice_provider,
            "managed_local_agent_stt_url": snapshot.stt_url,
            "managed_local_agent_providers": snapshot.providers,
        })),
    )
        .into_response()
}

fn apply_local_agent_config_update(
    env_path: &Path,
    req: &LocalAgentActionRequest,
) -> std::result::Result<bool, (StatusCode, String)> {
    let mut env_map = read_env_map(env_path);
    let prev_map = env_map.clone();

    let default_spec = provider_preset(ProviderId::DashScope);
    let prev_spec = env_map
        .get("SKY_BRIDGE_PROVIDER")
        .and_then(|s| find_provider_preset(s))
        .unwrap_or(default_spec);

    let target_spec = if let Some(raw_p) = req.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(found) = find_provider_preset(raw_p) else {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("unsupported provider '{raw_p}'"),
            ));
        };
        found
    } else if req.dashscope_api_key.as_deref().map(str::trim).is_some_and(|s| !s.is_empty())
        && req.api_key.is_none()
        && req.action == "save_key"
    {
        default_spec
    } else {
        prev_spec
    };

    let switched_provider = target_spec.id != prev_spec.id;
    env_map.insert(
        "SKY_BRIDGE_PROVIDER".to_owned(),
        target_spec.id.as_str().to_owned(),
    );

    // When switching to a different provider, clear stale model/endpoint overrides unless explicitly provided.
    if switched_provider {
        if req.cua_model.is_none() {
            env_map.remove("SKY_BRIDGE_CUA_MODEL");
            env_map.remove("CUA_MODEL");
        }
        if req.voice_model.is_none() {
            env_map.remove("SKY_BRIDGE_VOICE_MODEL");
            env_map.remove("OMNI_MODEL");
        }
        if req.base_url.is_none() {
            env_map.remove("SKY_BRIDGE_CUA_BASE_URL");
        }
    }

    if let Some(raw_cua) = req.cua_model.as_deref() {
        let clean = sanitize_env_val(raw_cua);
        if clean.is_empty() {
            env_map.remove("SKY_BRIDGE_CUA_MODEL");
            env_map.remove("CUA_MODEL");
        } else {
            env_map.insert("SKY_BRIDGE_CUA_MODEL".to_owned(), clean);
        }
    }

    if let Some(raw_voice) = req.voice_model.as_deref() {
        let clean = sanitize_env_val(raw_voice);
        if clean.is_empty() {
            env_map.remove("SKY_BRIDGE_VOICE_MODEL");
            env_map.remove("OMNI_MODEL");
        } else {
            env_map.insert("SKY_BRIDGE_VOICE_MODEL".to_owned(), clean);
        }
    }

    if let Some(raw_base) = req.base_url.as_deref() {
        let clean = sanitize_env_val(raw_base);
        if clean.is_empty() {
            env_map.remove("SKY_BRIDGE_CUA_BASE_URL");
        } else {
            env_map.insert("SKY_BRIDGE_CUA_BASE_URL".to_owned(), clean);
        }
    }

    if let Some(raw_vp) = req.voice_provider.as_deref() {
        let clean = sanitize_env_val(raw_vp);
        if clean.is_empty() {
            env_map.remove("SKY_BRIDGE_VOICE_PROVIDER");
        } else {
            let Some(parsed_vp) = VoiceProviderId::from_str_loose(&clean) else {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("unsupported voice_provider '{clean}'"),
                ));
            };
            if parsed_vp == VoiceProviderId::Auto {
                env_map.remove("SKY_BRIDGE_VOICE_PROVIDER");
            } else {
                env_map.insert(
                    "SKY_BRIDGE_VOICE_PROVIDER".to_owned(),
                    parsed_vp.as_str().to_owned(),
                );
            }
        }
    }

    if let Some(raw_stt) = req.stt_url.as_deref() {
        let clean = sanitize_env_val(raw_stt);
        if clean.is_empty() {
            env_map.remove("SKY_BRIDGE_STT_URL");
        } else if !clean.starts_with("http://") && !clean.starts_with("https://") {
            return Err((
                StatusCode::BAD_REQUEST,
                "stt_url must start with http:// or https://".to_owned(),
            ));
        } else {
            env_map.insert("SKY_BRIDGE_STT_URL".to_owned(), clean);
        }
    }

    let supplied_key = req
        .api_key
        .as_deref()
        .or(req.dashscope_api_key.as_deref())
        .map(sanitize_env_val)
        .filter(|s| !s.is_empty());
    if let Some(key) = supplied_key {
        if target_spec.key_env.is_empty() {
            if req.action == "save_key" {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "provider '{}' does not require or accept an API key",
                        target_spec.id.as_str()
                    ),
                ));
            }
        } else {
            env_map.insert(target_spec.key_env.to_owned(), key);
        }
    }

    let changed = env_map != prev_map;
    if changed || !env_path.is_file() {
        write_env_map_file(env_path, &env_map).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed writing demo.env: {e}"),
            )
        })?;
    }
    Ok(changed)
}

async fn handle_local_agent(
    State(state): State<Arc<BridgeControlState>>,
    Json(req): Json<LocalAgentActionRequest>,
) -> Response {
    let Some(spec) = state.managed_agent_spec.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "managed local agent binary not configured" })),
        )
            .into_response();
    };

    let mut guard = state.managed_agent_child.lock().await;

    if req.action == "save_config" {
        let Some(env_path) = spec.env_file.as_ref() else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "local env file path is not configured" })),
            )
                .into_response();
        };
        if let Err((status, msg)) = apply_local_agent_config_update(env_path, &req) {
            return (status, Json(json!({ "ok": false, "error": msg }))).into_response();
        }
        let running = guard
            .as_mut()
            .map(|c| matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false);
        let snapshot = inspect_managed_agent_status(Some(spec));
        return local_agent_ok_response(running, &snapshot);
    }

    if req.action == "save_key" {
        let supplied_key = req
            .api_key
            .as_deref()
            .or(req.dashscope_api_key.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if supplied_key.is_none() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "API key cannot be empty" })),
            )
                .into_response();
        }
        let Some(env_path) = spec.env_file.as_ref() else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "local env file path is not configured" })),
            )
                .into_response();
        };
        if let Err((status, msg)) = apply_local_agent_config_update(env_path, &req) {
            return (status, Json(json!({ "ok": false, "error": msg }))).into_response();
        }
        let running = guard
            .as_mut()
            .map(|c| matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false);
        let snapshot = inspect_managed_agent_status(Some(spec));
        return local_agent_ok_response(running, &snapshot);
    }

    if req.action == "clear_key" {
        let current_snapshot = inspect_managed_agent_status(Some(spec));
        let default_spec = provider_preset(ProviderId::DashScope);
        let target_spec = if let Some(raw_p) = req.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let Some(found) = find_provider_preset(raw_p) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": format!("unsupported provider '{raw_p}'") })),
                )
                    .into_response();
            };
            found
        } else {
            find_provider_preset(&current_snapshot.provider).unwrap_or(default_spec)
        };

        let clearing_active_required =
            target_spec.id.as_str() == current_snapshot.provider && target_spec.key_required;
        if clearing_active_required {
            if let Some(mut child) = guard.take() {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
        if let Some(env_path) = spec.env_file.as_ref() {
            let mut env_map = read_env_map(env_path);
            if !target_spec.key_env.is_empty() {
                env_map.remove(target_spec.key_env);
            }
            for fb in target_spec.fallback_key_envs {
                env_map.remove(*fb);
            }
            if env_map.is_empty() {
                let _ = fs::remove_file(env_path);
            } else if let Err(e) = write_env_map_file(env_path, &env_map) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": format!("failed updating demo.env: {e}") })),
                )
                    .into_response();
            }
        }
        let running = guard
            .as_mut()
            .map(|c| matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false);
        let snapshot = inspect_managed_agent_status(Some(spec));
        return local_agent_ok_response(running, &snapshot);
    }

    if req.action == "stop" {
        if let Some(mut child) = guard.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        let snapshot = inspect_managed_agent_status(Some(spec));
        return local_agent_ok_response(false, &snapshot);
    }

    // "start": apply any supplied provider/key/model/base_url/voice config updates first
    let has_inline_updates = req.provider.is_some()
        || req.api_key.is_some()
        || req.dashscope_api_key.is_some()
        || req.cua_model.is_some()
        || req.voice_model.is_some()
        || req.base_url.is_some()
        || req.voice_provider.is_some()
        || req.stt_url.is_some();
    let mut config_changed = false;
    if has_inline_updates {
        if let Some(env_path) = spec.env_file.as_ref() {
            match apply_local_agent_config_update(env_path, &req) {
                Ok(changed) => config_changed = changed,
                Err((status, msg)) => {
                    return (status, Json(json!({ "ok": false, "error": msg }))).into_response();
                }
            }
        }
    }

    let snapshot = inspect_managed_agent_status(Some(spec));
    if !snapshot.ready_to_start {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "managed_local_agent_running": false,
                "managed_local_agent_provider": snapshot.provider,
                "managed_local_agent_key_configured": false,
                "managed_local_agent_ready_to_start": false,
                "managed_local_agent_voice_provider": snapshot.voice_provider,
                "managed_local_agent_stt_url": snapshot.stt_url,
                "managed_local_agent_providers": snapshot.providers,
                "error": format!(
                    "Please configure {} before starting the built-in Demo Server ({})",
                    snapshot.key_env, snapshot.provider
                ),
            })),
        )
            .into_response();
    }

    // Check if already running (if config/provider/key changed, restart cleanly)
    if let Some(child) = guard.as_mut() {
        if matches!(child.try_wait(), Ok(None)) {
            if config_changed {
                if let Some(mut old) = guard.take() {
                    let _ = old.kill().await;
                    let _ = old.wait().await;
                }
            } else {
                return local_agent_ok_response(true, &snapshot);
            }
        } else {
            *guard = None;
        }
    }

    if let Some(parent) = spec.log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let log_file = match fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&spec.log_path)
    {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("failed opening agent log: {e}") })),
            )
                .into_response();
        }
    };
    let stderr_file = match log_file.try_clone() {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("failed cloning agent log fd: {e}") })),
            )
                .into_response();
        }
    };

    let mut cmd = Command::new(&spec.binary_path);
    cmd.kill_on_drop(true)
        .args([
            "--host",
            "127.0.0.1",
            "--port",
            "8765",
            "--provider",
            &snapshot.provider,
            "--bridge-sidecar-url",
            &state.admin_base_url,
            "--trace-dir",
        ])
        .arg(&spec.trace_dir)
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(stderr_file));

    if let Some(env_file) = spec.env_file.as_ref().filter(|p| p.is_file()) {
        cmd.arg("--env-file").arg(env_file);
    }

    match cmd.spawn() {
        Ok(mut child) => {
            // Brief startup probe so immediate exit (e.g. port 8765 occupied) reports an actionable error
            tokio::time::sleep(Duration::from_millis(250)).await;
            if let Ok(Some(exit_status)) = child.try_wait() {
                let tail = read_last_log_line(&spec.log_path).unwrap_or_default();
                let detail = if tail.is_empty() {
                    format!("Built-in Demo Server exited immediately ({exit_status})")
                } else {
                    format!("Built-in Demo Server failed to start ({exit_status}): {tail}")
                };
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "ok": false,
                        "managed_local_agent_running": false,
                        "error": detail,
                    })),
                )
                    .into_response();
            }
            info!(
                bin = %spec.binary_path.display(),
                provider = %snapshot.provider,
                cua_model = %snapshot.cua_model,
                "spawned managed local Demo Agent Server on 127.0.0.1:8765"
            );
            *guard = Some(child);
            local_agent_ok_response(true, &snapshot)
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("failed spawning {}: {err}", spec.binary_path.display()) })),
        )
            .into_response(),
    }
}

fn remote_http_trace_base(state: &BridgeControlState) -> Option<String> {
    let (mode, url) = {
        let g = state.target.read().unwrap();
        (g.mode, g.upstream_url.clone())
    };
    if mode != BridgeRoutingMode::Custom {
        return None;
    }
    let trimmed = url.trim().trim_end_matches('/');
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return None;
    }
    let base = trimmed
        .strip_suffix("/realtime/sd")
        .or_else(|| trimmed.strip_suffix("/v1/connect"))
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    Some(format!("{base}/skybridge/v1/trajectories"))
}

async fn handle_open_skydive(State(state): State<Arc<BridgeControlState>>) -> Response {
    match open_skydive_app(state.skydive_app_override.as_deref()) {
        Ok(bundle) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "app_path": bundle.display().to_string(),
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_list_trajectories(
    State(state): State<Arc<BridgeControlState>>,
) -> impl IntoResponse {
    let local_sessions = list_trajectories(&state.trace_dir);
    let mut seen: HashSet<String> = HashSet::new();
    let mut merged: Vec<TrajectorySummary> = Vec::new();
    let mut remote_trace_available = false;

    if let Some(remote_base) = remote_http_trace_base(&state) {
        if let Ok(resp) = state
            .probe_client
            .get(&remote_base)
            .timeout(Duration::from_millis(1_800))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(body) = resp.json::<Value>().await {
                    if let Some(arr) = body.get("sessions").and_then(Value::as_array) {
                        remote_trace_available = true;
                        for item in arr {
                            if let Ok(mut summary) =
                                serde_json::from_value::<TrajectorySummary>(item.clone())
                            {
                                let exists_locally = state
                                    .trace_dir
                                    .join(&summary.folder_name)
                                    .join("session_meta.json")
                                    .is_file();
                                if !exists_locally {
                                    summary.source = "remote_agent".to_owned();
                                }
                                if seen.insert(summary.folder_name.clone()) {
                                    merged.push(summary);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    for mut local in local_sessions {
        if seen.insert(local.folder_name.clone()) {
            if local.source.is_empty() {
                local.source = "local_cache".to_owned();
            }
            merged.push(local);
        }
    }

    merged.sort_by(|a, b| {
        b.started_unix_ms
            .cmp(&a.started_unix_ms)
            .then_with(|| b.folder_name.cmp(&a.folder_name))
    });

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "trace_dir": state.trace_dir.display().to_string(),
            "remote_trace_available": remote_trace_available,
            "sessions": merged,
        })),
    )
}

async fn handle_get_trajectory(
    State(state): State<Arc<BridgeControlState>>,
    AxumPath(folder): AxumPath<String>,
) -> Response {
    if let Ok(detail) = load_trajectory_detail(&state.trace_dir, &folder) {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "detail": detail,
            })),
        )
            .into_response();
    }

    if let Some(remote_base) = remote_http_trace_base(&state) {
        let url = format!("{remote_base}/{folder}");
        if let Ok(resp) = state
            .probe_client
            .get(&url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(mut body) = resp.json::<Value>().await {
                    if let Some(summary) = body.pointer_mut("/detail/summary") {
                        if let Some(obj) = summary.as_object_mut() {
                            obj.insert("source".to_owned(), Value::String("remote_agent".to_owned()));
                        }
                    }
                    return (StatusCode::OK, Json(body)).into_response();
                }
            }
        }
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({ "ok": false, "error": format!("trajectory session not found: {folder}") })),
    )
        .into_response()
}

async fn handle_get_trajectory_file(
    State(state): State<Arc<BridgeControlState>>,
    AxumPath((folder, filename)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Ok(local_path) = resolve_trajectory_media_path(&state.trace_dir, &folder, &filename) {
        return serve_file_with_range(&local_path, &headers);
    }

    if let Some(remote_base) = remote_http_trace_base(&state) {
        let url = format!("{remote_base}/{folder}/files/{filename}");
        let mut req = state.probe_client.get(&url).timeout(Duration::from_secs(30));
        if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
            req = req.header(header::RANGE, range);
        }
        if let Ok(resp) = req.send().await {
            let status = StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            let content_type = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_owned();
            let content_range = resp
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned);
            let accept_ranges = resp
                .headers()
                .get(header::ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned);
            if let Ok(bytes) = resp.bytes().await {
                let mut out = (status, bytes).into_response();
                if let Ok(hv) = HeaderValue::from_str(&content_type) {
                    out.headers_mut().insert(header::CONTENT_TYPE, hv);
                }
                if let Some(cr) = content_range.and_then(|s| HeaderValue::from_str(&s).ok()) {
                    out.headers_mut().insert(header::CONTENT_RANGE, cr);
                }
                if let Some(ar) = accept_ranges.and_then(|s| HeaderValue::from_str(&s).ok()) {
                    out.headers_mut().insert(header::ACCEPT_RANGES, ar);
                }
                return out;
            }
        }
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({ "ok": false, "error": format!("trajectory file not found: {folder}/{filename}") })),
    )
        .into_response()
}

async fn handle_delete_trajectory(
    State(state): State<Arc<BridgeControlState>>,
    AxumPath(folder): AxumPath<String>,
) -> Response {
    let local_ok = delete_trajectory_session(&state.trace_dir, &folder).is_ok();
    let mut remote_ok = false;

    if let Some(remote_base) = remote_http_trace_base(&state) {
        let url = format!("{remote_base}/{folder}");
        if let Ok(resp) = state
            .probe_client
            .delete(&url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            remote_ok = resp.status().is_success();
        }
    }

    if local_ok || remote_ok {
        (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
    } else {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("failed deleting trajectory session: {folder}") })),
        )
            .into_response()
    }
}

async fn handle_sidecar_tts_pcm(
    State(state): State<Arc<BridgeControlState>>,
    body: Bytes,
) -> impl IntoResponse {
    if !body.is_empty() {
        let samples: Vec<i16> = body
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]]))
            .collect();
        state.local_audio.push_pcm24k_mono(&samples);
    }
    StatusCode::NO_CONTENT
}

async fn handle_sidecar_tts_flush(
    State(state): State<Arc<BridgeControlState>>,
) -> impl IntoResponse {
    state.local_audio.flush();
    StatusCode::NO_CONTENT
}

pub fn normalize_upstream_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.trim_end_matches('/').to_owned()
    } else if trimmed.contains("://") {
        String::new()
    } else {
        // Default bare `host:port` to `http://host:port`
        format!("http://{}", trimmed.trim_end_matches('/'))
    }
}

pub fn default_bridge_config_path() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".config/sky-bridge/config.json")
    } else {
        PathBuf::from("sky-bridge-config.json")
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn sanitize_env_val(raw: &str) -> String {
    raw.trim().replace(['\r', '\n'], "")
}

fn read_env_map(path: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(content) = fs::read_to_string(path) else {
        return map;
    };
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim).unwrap_or(line);
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            let cleaned = v
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim()
                .to_owned();
            if !cleaned.is_empty() {
                map.insert(key.to_owned(), cleaned);
            }
        }
    }
    map
}

fn write_env_map_file(path: &Path, map: &BTreeMap<String, String>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut payload = String::new();
    for (k, v) in map {
        let clean_v = sanitize_env_val(v);
        if !clean_v.is_empty() {
            payload.push_str(&format!("{k}={clean_v}\n"));
        }
    }
    fs::write(path, payload)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn lookup_env_key(env_map: &BTreeMap<String, String>, name: &str) -> Option<String> {
    if name.trim().is_empty() {
        return None;
    }
    env_map
        .get(name)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var(name)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
}

fn resolve_provider_key(
    env_map: &BTreeMap<String, String>,
    spec: &ProviderPresetSpec,
) -> Option<String> {
    lookup_env_key(env_map, spec.key_env).or_else(|| {
        spec.fallback_key_envs
            .iter()
            .find_map(|fb| lookup_env_key(env_map, fb))
    })
}

fn inspect_managed_agent_status(spec: Option<&ManagedAgentSpec>) -> ManagedAgentStatusSnapshot {
    let env_map = spec
        .and_then(|s| s.env_file.as_deref())
        .map(read_env_map)
        .unwrap_or_default();

    let active_spec = lookup_env_key(&env_map, "SKY_BRIDGE_PROVIDER")
        .and_then(|raw| find_provider_preset(&raw))
        .unwrap_or_else(|| provider_preset(ProviderId::DashScope));

    let providers: Vec<ProviderPresetStatus> = all_presets()
        .iter()
        .map(|p| {
            let key = resolve_provider_key(&env_map, p);
            ProviderPresetStatus {
                id: p.id.as_str().to_owned(),
                name: p.name.to_owned(),
                key_env: p.key_env.to_owned(),
                key_required: p.key_required,
                key_configured: key.is_some(),
                key_hint: key.as_deref().map(mask_api_key),
                key_help_url: p.key_help_url.map(str::to_owned),
                voice_supported: p.voice_supported,
                realtime_voice_supported: p.realtime_voice_supported,
                stt_supported: p.stt_supported,
                default_voice_model: p.default_voice_model.map(str::to_owned),
                default_cua_model: p.default_cua_model.to_owned(),
                default_base_url: p.default_base_url.to_owned(),
                custom_base_url_supported: p.custom_base_url_supported,
                curated_cua_models: p.curated_cua_models.iter().map(|s| (*s).to_owned()).collect(),
            }
        })
        .collect();

    let active_key = resolve_provider_key(&env_map, active_spec);
    let key_configured = active_key.is_some();
    let ready_to_start = !active_spec.key_required || key_configured;

    let cua_model = lookup_env_key(&env_map, "SKY_BRIDGE_CUA_MODEL")
        .or_else(|| {
            if active_spec.id == ProviderId::DashScope {
                lookup_env_key(&env_map, "CUA_MODEL")
            } else {
                None
            }
        })
        .unwrap_or_else(|| active_spec.default_cua_model.to_owned());

    let voice_provider_id = lookup_env_key(&env_map, "SKY_BRIDGE_VOICE_PROVIDER")
        .and_then(|raw| VoiceProviderId::from_str_loose(&raw))
        .unwrap_or(VoiceProviderId::Auto);
    let stt_url = lookup_env_key(&env_map, "SKY_BRIDGE_STT_URL");

    let raw_voice_override = lookup_env_key(&env_map, "SKY_BRIDGE_VOICE_MODEL").or_else(|| {
        if active_spec.id == ProviderId::DashScope
            || voice_provider_id == VoiceProviderId::DashScope
        {
            lookup_env_key(&env_map, "OMNI_MODEL")
        } else {
            None
        }
    });
    let override_disabled = raw_voice_override.as_deref().is_some_and(|ov| {
        matches!(
            ov.to_ascii_lowercase().as_str(),
            "none" | "off" | "disabled" | "false"
        )
    });

    let (voice_model, voice_supported) = match voice_provider_id {
        VoiceProviderId::None => (None, false),
        VoiceProviderId::DashScope => {
            let model = if override_disabled {
                None
            } else {
                raw_voice_override.or_else(|| {
                    provider_preset(ProviderId::DashScope)
                        .default_voice_model
                        .map(str::to_owned)
                })
            };
            let supported = model.is_some();
            (model, supported)
        }
        VoiceProviderId::OpenAi => {
            let model = if override_disabled {
                None
            } else {
                raw_voice_override.or_else(|| {
                    provider_preset(ProviderId::OpenAi)
                        .default_voice_model
                        .map(str::to_owned)
                })
            };
            let supported = model.is_some();
            (model, supported)
        }
        VoiceProviderId::Gemini => {
            let model = if override_disabled {
                None
            } else {
                raw_voice_override.or_else(|| {
                    provider_preset(ProviderId::Gemini)
                        .default_voice_model
                        .map(str::to_owned)
                })
            };
            let supported = model.is_some();
            (model, supported)
        }
        VoiceProviderId::Stt => {
            let model = if override_disabled {
                None
            } else {
                raw_voice_override
                    .or_else(|| active_spec.default_stt_model.map(str::to_owned))
                    .or_else(|| Some("whisper-local".to_owned()))
            };
            let supported = model.is_some();
            (model, supported)
        }
        VoiceProviderId::Auto => {
            if override_disabled {
                (None, false)
            } else if active_spec.realtime_voice_supported {
                let model = raw_voice_override
                    .or_else(|| active_spec.default_voice_model.map(str::to_owned));
                let supported = model.is_some();
                (model, supported)
            } else if active_spec.stt_supported && active_spec.default_voice_model.is_some() {
                let model = raw_voice_override
                    .or_else(|| active_spec.default_voice_model.map(str::to_owned));
                let supported = model.is_some();
                (model, supported)
            } else if stt_url.is_some() {
                let model = raw_voice_override
                    .or_else(|| active_spec.default_stt_model.map(str::to_owned))
                    .or_else(|| Some("whisper-local".to_owned()));
                let supported = model.is_some();
                (model, supported)
            } else {
                (None, false)
            }
        }
    };

    let base_url = lookup_env_key(&env_map, "SKY_BRIDGE_CUA_BASE_URL").or_else(|| {
        if active_spec.id == ProviderId::DashScope {
            lookup_env_key(&env_map, "DASHSCOPE_HTTP_URL")
        } else {
            None
        }
    });

    ManagedAgentStatusSnapshot {
        provider: active_spec.id.as_str().to_owned(),
        key_env: active_spec.key_env.to_owned(),
        key_configured,
        key_hint: active_key.as_deref().map(mask_api_key),
        ready_to_start,
        cua_model,
        voice_model,
        base_url,
        voice_supported,
        voice_provider: voice_provider_id.as_str().to_owned(),
        stt_url,
        providers,
    }
}

fn mask_api_key(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    if chars.len() <= 8 {
        return "••••".to_owned();
    }
    let prefix: String = chars.iter().take(4).collect();
    let suffix: String = chars
        .iter()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{prefix}••••{suffix}")
}

fn read_last_log_line(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    content
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|s| s.chars().take(160).collect())
}

pub async fn spawn_admin_server(
    bind_addr: SocketAddr,
    state: Arc<BridgeControlState>,
) -> anyhow::Result<SocketAddr> {
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let router = build_admin_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(local_addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_local_agent_req(action: &str) -> LocalAgentActionRequest {
        LocalAgentActionRequest {
            action: action.to_owned(),
            provider: None,
            api_key: None,
            cua_model: None,
            voice_model: None,
            base_url: None,
            voice_provider: None,
            stt_url: None,
            dashscope_api_key: None,
        }
    }

    fn make_test_control_state(
        tmp_dir: &Path,
        managed_agent_spec: Option<ManagedAgentSpec>,
    ) -> Arc<BridgeControlState> {
        let config_path = tmp_dir.join("bridge_config.json");
        let persisted = PersistedBridgeConfig::default();
        let target = Arc::new(RwLock::new(DynamicUpstreamTarget {
            mode: BridgeRoutingMode::Official,
            upstream_url: persisted.upstream_url.clone(),
        }));
        Arc::new(BridgeControlState {
            config_path,
            persisted: Mutex::new(persisted),
            target,
            split_proxy: None,
            route_lease: RouteLeaseClient::disabled(),
            local_audio: LocalAudioPlayer::new(false, None),
            app_support_dir: None,
            skydive_app_override: None,
            probe_client: reqwest::Client::builder().no_proxy().build().unwrap(),
            managed_agent_spec,
            managed_agent_child: Mutex::new(None),
            trace_dir: tmp_dir.join("traces"),
            admin_base_url: "http://127.0.0.1:8766".to_owned(),
        })
    }

    #[test]
    fn multi_provider_demo_env_preserves_other_keys_and_allows_keyless_local_and_fake() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "skybridge_admin_env_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let env_path = tmp_dir.join("demo.env");
        let spec = ManagedAgentSpec {
            binary_path: tmp_dir.join("fake-agent"),
            env_file: Some(env_path.clone()),
            trace_dir: tmp_dir.join("traces"),
            log_path: tmp_dir.join("demo.log"),
        };

        // 1. Legacy DashScope save_key path
        let mut legacy_req = empty_local_agent_req("save_key");
        legacy_req.dashscope_api_key = Some("sk-dash-1234567890".into());
        apply_local_agent_config_update(&env_path, &legacy_req).unwrap();
        let s1 = inspect_managed_agent_status(Some(&spec));
        assert_eq!(s1.provider, "dashscope");
        assert!(s1.key_configured);
        assert!(s1.ready_to_start);
        assert_eq!(s1.voice_provider, "auto");
        assert_eq!(s1.stt_url, None);
        assert_eq!(s1.providers.len(), 8);

        // 2. Switch to OpenAI with its own key & model override -> DashScope key MUST be preserved!
        let mut oai_req = empty_local_agent_req("save_config");
        oai_req.provider = Some("openai".into());
        oai_req.api_key = Some("sk-proj-abcdefgh1234".into());
        oai_req.cua_model = Some("gpt-5.4-mini".into());
        apply_local_agent_config_update(&env_path, &oai_req).unwrap();
        let s2 = inspect_managed_agent_status(Some(&spec));
        assert_eq!(s2.provider, "openai");
        assert_eq!(s2.cua_model, "gpt-5.4-mini");
        assert_eq!(s2.voice_model.as_deref(), Some("gpt-realtime-2.1"));
        assert!(s2.voice_supported);
        assert!(s2.key_configured);
        assert!(s2.ready_to_start);
        assert!(
            s2.providers
                .iter()
                .find(|p| p.id == "dashscope")
                .unwrap()
                .key_configured,
            "switching to openai must preserve saved DASHSCOPE_API_KEY"
        );

        // 3. Switch to keyless Local provider -> ready_to_start is true even with no key, and stale cua_model cleared!
        let mut local_req = empty_local_agent_req("save_config");
        local_req.provider = Some("local".into());
        local_req.base_url = Some("http://127.0.0.1:1234/v1/chat/completions".into());
        apply_local_agent_config_update(&env_path, &local_req).unwrap();
        let s3 = inspect_managed_agent_status(Some(&spec));
        assert_eq!(s3.provider, "local");
        assert_eq!(s3.cua_model, "qwen3.5:9b");
        assert_eq!(s3.voice_model, None);
        assert!(!s3.voice_supported);
        assert!(
            !s3.providers
                .iter()
                .find(|p| p.id == "local")
                .unwrap()
                .key_required
        );
        assert!(s3.ready_to_start);
        assert_eq!(
            s3.base_url.as_deref(),
            Some("http://127.0.0.1:1234/v1/chat/completions")
        );

        // 4. Switch to keyless Fake provider -> ready_to_start is true with zero key!
        let mut fake_req = empty_local_agent_req("save_config");
        fake_req.provider = Some("fake".into());
        apply_local_agent_config_update(&env_path, &fake_req).unwrap();
        let s4 = inspect_managed_agent_status(Some(&spec));
        assert_eq!(s4.provider, "fake");
        assert_eq!(s4.cua_model, "demo");
        assert_eq!(s4.voice_model, None);
        assert!(!s4.voice_supported);
        assert!(!s4.key_configured);
        assert!(s4.ready_to_start);

        // Verify all 8 single-source presets match sky-bridge-server-kit exactly
        let server_kit_presets = all_presets();
        assert_eq!(s4.providers.len(), server_kit_presets.len());
        for (status_item, kit_spec) in s4.providers.iter().zip(server_kit_presets.iter()) {
            assert_eq!(status_item.id, kit_spec.id.as_str());
            assert_eq!(status_item.name, kit_spec.name);
            assert_eq!(status_item.key_env, kit_spec.key_env);
            assert_eq!(status_item.key_required, kit_spec.key_required);
            assert_eq!(status_item.key_help_url.as_deref(), kit_spec.key_help_url);
            assert_eq!(status_item.voice_supported, kit_spec.voice_supported);
            assert_eq!(
                status_item.realtime_voice_supported,
                kit_spec.realtime_voice_supported
            );
            assert_eq!(status_item.stt_supported, kit_spec.stt_supported);
            assert_eq!(
                status_item.default_voice_model.as_deref(),
                kit_spec.default_voice_model
            );
            assert_eq!(status_item.default_cua_model, kit_spec.default_cua_model);
            assert_eq!(status_item.default_base_url, kit_spec.default_base_url);
            assert_eq!(
                status_item.custom_base_url_supported,
                kit_spec.custom_base_url_supported
            );
            let expected_curated: Vec<String> = kit_spec
                .curated_cua_models
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
            assert_eq!(status_item.curated_cua_models, expected_curated);
        }

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn voice_provider_and_stt_url_persist_and_reset_in_demo_env() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "skybridge_voice_env_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let env_path = tmp_dir.join("demo.env");
        let spec = ManagedAgentSpec {
            binary_path: tmp_dir.join("fake-agent"),
            env_file: Some(env_path.clone()),
            trace_dir: tmp_dir.join("traces"),
            log_path: tmp_dir.join("demo.log"),
        };

        // Pair Anthropic CUA with OpenAI Realtime voice + custom local STT URL
        let mut req1 = empty_local_agent_req("save_config");
        req1.provider = Some("anthropic".into());
        req1.api_key = Some("sk-ant-test-1234567890".into());
        req1.voice_provider = Some("openai".into());
        req1.stt_url = Some("http://127.0.0.1:8178/v1/audio/transcriptions".into());
        apply_local_agent_config_update(&env_path, &req1).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "demo.env must have 0600 permissions");
        }

        let env_map = read_env_map(&env_path);
        assert_eq!(
            env_map.get("SKY_BRIDGE_VOICE_PROVIDER").map(String::as_str),
            Some("openai")
        );
        assert_eq!(
            env_map.get("SKY_BRIDGE_STT_URL").map(String::as_str),
            Some("http://127.0.0.1:8178/v1/audio/transcriptions")
        );

        let snap1 = inspect_managed_agent_status(Some(&spec));
        assert_eq!(snap1.provider, "anthropic");
        assert_eq!(snap1.voice_provider, "openai");
        assert_eq!(
            snap1.stt_url.as_deref(),
            Some("http://127.0.0.1:8178/v1/audio/transcriptions")
        );
        assert!(snap1.voice_supported);
        assert_eq!(snap1.voice_model.as_deref(), Some("gpt-realtime-2.1"));

        // Switch CUA provider to OpenRouter -> voice_provider & stt_url remain preserved
        let mut req2 = empty_local_agent_req("save_config");
        req2.provider = Some("openrouter".into());
        apply_local_agent_config_update(&env_path, &req2).unwrap();
        let snap2 = inspect_managed_agent_status(Some(&spec));
        assert_eq!(snap2.provider, "openrouter");
        assert_eq!(snap2.voice_provider, "openai");
        assert_eq!(
            snap2.stt_url.as_deref(),
            Some("http://127.0.0.1:8178/v1/audio/transcriptions")
        );

        // Explicit "none" disables voice
        let mut req_none = empty_local_agent_req("save_config");
        req_none.voice_provider = Some("none".into());
        apply_local_agent_config_update(&env_path, &req_none).unwrap();
        let snap_none = inspect_managed_agent_status(Some(&spec));
        assert_eq!(snap_none.voice_provider, "none");
        assert!(!snap_none.voice_supported);
        assert_eq!(snap_none.voice_model, None);

        // Empty string resets voice_provider to "auto" and clears stt_url
        let mut req_reset = empty_local_agent_req("save_config");
        req_reset.voice_provider = Some(String::new());
        req_reset.stt_url = Some(String::new());
        apply_local_agent_config_update(&env_path, &req_reset).unwrap();
        let env_after_reset = read_env_map(&env_path);
        assert!(!env_after_reset.contains_key("SKY_BRIDGE_VOICE_PROVIDER"));
        assert!(!env_after_reset.contains_key("SKY_BRIDGE_STT_URL"));
        let snap_reset = inspect_managed_agent_status(Some(&spec));
        assert_eq!(snap_reset.voice_provider, "auto");
        assert_eq!(snap_reset.stt_url, None);
        assert!(!snap_reset.voice_supported);

        // Invalid voice_provider and invalid stt_url are rejected cleanly
        let mut bad_vp = empty_local_agent_req("save_config");
        bad_vp.voice_provider = Some("invalid_voice_backend".into());
        let err_vp = apply_local_agent_config_update(&env_path, &bad_vp).unwrap_err();
        assert_eq!(err_vp.0, StatusCode::BAD_REQUEST);

        let mut bad_stt = empty_local_agent_req("save_config");
        bad_stt.stt_url = Some("ftp://127.0.0.1:8178/transcribe".into());
        let err_stt = apply_local_agent_config_update(&env_path, &bad_stt).unwrap_err();
        assert_eq!(err_stt.0, StatusCode::BAD_REQUEST);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn admin_models_endpoint_discovers_curated_local_and_rejects_invalid_providers() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "skybridge_models_api_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let env_path = tmp_dir.join("demo.env");
        let spec = ManagedAgentSpec {
            binary_path: tmp_dir.join("fake-agent"),
            env_file: Some(env_path.clone()),
            trace_dir: tmp_dir.join("traces"),
            log_path: tmp_dir.join("demo.log"),
        };
        let state = make_test_control_state(&tmp_dir, Some(spec));
        let admin_addr = spawn_admin_server("127.0.0.1:0".parse().unwrap(), state)
            .await
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Curated providers (dashscope, openai, gemini, anthropic, deepseek, fake) + loose alias ("claude")
        for (query_provider, expected_canonical) in [
            ("dashscope", "dashscope"),
            ("openai", "openai"),
            ("gemini", "gemini"),
            ("anthropic", "anthropic"),
            ("claude", "anthropic"),
            ("deepseek", "deepseek"),
            ("fake", "fake"),
        ] {
            let resp = client
                .get(format!(
                    "http://{admin_addr}/admin/v1/models?provider={query_provider}"
                ))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["ok"], true);
            assert_eq!(body["provider"], expected_canonical);
            let models = body["models"].as_array().expect("models array");
            assert!(!models.is_empty(), "expected curated models for {query_provider}");
            assert_eq!(models[0]["supports_vision"], true);
            assert_eq!(models[0]["recommended"], true);
            assert!(models[0]["id"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(models[0]["name"].as_str().is_some_and(|s| !s.is_empty()));
        }

        // 2. Live mock Ollama server for `?provider=local&base_url=...`
        let mock_ollama = Router::new().route(
            "/api/tags",
            get(|| async {
                Json(json!({
                    "models": [
                        { "name": "qwen3.5:9b" },
                        { "name": "qwen3-vl:8b" }
                    ]
                }))
            }),
        );
        let ollama_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ollama_addr = ollama_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(ollama_listener, mock_ollama).await;
        });

        let local_resp = client
            .get(format!(
                "http://{admin_addr}/admin/v1/models?provider=local&base_url=http://{ollama_addr}/v1/chat/completions"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(local_resp.status(), StatusCode::OK);
        let local_body: Value = local_resp.json().await.unwrap();
        assert_eq!(local_body["ok"], true);
        assert_eq!(local_body["provider"], "local");
        let local_models = local_body["models"].as_array().unwrap();
        assert_eq!(local_models.len(), 2);
        let local_ids: Vec<&str> = local_models
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect();
        assert!(local_ids.contains(&"qwen3.5:9b"));
        assert!(local_ids.contains(&"qwen3-vl:8b"));
        assert!(local_models.iter().all(|m| m["recommended"] == true));

        // 2b. Saved SKY_BRIDGE_CUA_BASE_URL in demo.env is used when `?base_url` is omitted for active `local` provider
        let mut save_local = empty_local_agent_req("save_config");
        save_local.provider = Some("local".into());
        save_local.base_url = Some(format!("http://{ollama_addr}/v1/chat/completions"));
        apply_local_agent_config_update(&env_path, &save_local).unwrap();
        let saved_local_resp: Value = client
            .get(format!("http://{admin_addr}/admin/v1/models?provider=local"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved_local_resp["ok"], true);
        assert_eq!(saved_local_resp["provider"], "local");
        assert_eq!(saved_local_resp["models"].as_array().unwrap().len(), 2);

        // 3. Invalid / missing / empty provider returns 400 BAD_REQUEST
        for bad_url in [
            format!("http://{admin_addr}/admin/v1/models"),
            format!("http://{admin_addr}/admin/v1/models?provider="),
            format!("http://{admin_addr}/admin/v1/models?provider=does_not_exist"),
        ] {
            let resp = client.get(&bad_url).send().await.unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "url={bad_url}");
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["ok"], false);
            assert!(body["error"].as_str().is_some_and(|s| !s.is_empty()));
        }

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn admin_local_agent_starts_keyless_fake_and_local_and_exposes_status_fields() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "skybridge_keyless_start_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&tmp_dir).unwrap();
        let env_path = tmp_dir.join("demo.env");
        let args_log = tmp_dir.join("spawn_args.txt");
        let stub_bin = tmp_dir.join("stub-demo-agent.sh");
        fs::write(
            &stub_bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"{}.tmp\"\nmv \"{}.tmp\" \"{}\"\nsleep 30\n",
                args_log.display(),
                args_log.display(),
                args_log.display(),
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&stub_bin, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let spec = ManagedAgentSpec {
            binary_path: stub_bin,
            env_file: Some(env_path.clone()),
            trace_dir: tmp_dir.join("traces"),
            log_path: tmp_dir.join("demo.log"),
        };
        let state = make_test_control_state(&tmp_dir, Some(spec));
        let admin_addr = spawn_admin_server("127.0.0.1:0".parse().unwrap(), Arc::clone(&state))
            .await
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Start keyless `fake` provider directly with zero API key + voice_provider + stt_url
        let start_fake: Value = client
            .post(format!("http://{admin_addr}/admin/v1/local-agent"))
            .json(&json!({
                "action": "start",
                "provider": "fake",
                "voice_provider": "stt",
                "stt_url": "http://127.0.0.1:8178/v1/audio/transcriptions"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(start_fake["ok"], true);
        assert_eq!(start_fake["managed_local_agent_running"], true);
        assert_eq!(start_fake["managed_local_agent_provider"], "fake");
        assert_eq!(start_fake["managed_local_agent_ready_to_start"], true);
        assert_eq!(start_fake["managed_local_agent_key_configured"], false);
        assert_eq!(start_fake["managed_local_agent_voice_provider"], "stt");
        assert_eq!(
            start_fake["managed_local_agent_stt_url"],
            "http://127.0.0.1:8178/v1/audio/transcriptions"
        );
        assert_eq!(start_fake["managed_local_agent_providers"].as_array().unwrap().len(), 8);

        let mut fake_args = String::new();
        for _ in 0..40 {
            if let Ok(s) = fs::read_to_string(&args_log) {
                if s.contains("--provider fake") {
                    fake_args = s;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            fake_args.contains("--provider fake"),
            "expected --provider fake in spawned args, got: {fake_args}"
        );

        // 2. Verify GET /admin/v1/status mirrors all additive fields + backward-compatible fields
        let status: Value = client
            .get(format!("http://{admin_addr}/admin/v1/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["ok"], true);
        assert_eq!(status["managed_local_agent_running"], true);
        assert_eq!(status["managed_local_agent_provider"], "fake");
        assert_eq!(status["managed_local_agent_ready_to_start"], true);
        assert_eq!(status["managed_local_agent_voice_provider"], "stt");
        assert_eq!(
            status["managed_local_agent_stt_url"],
            "http://127.0.0.1:8178/v1/audio/transcriptions"
        );
        let providers = status["managed_local_agent_providers"].as_array().unwrap();
        assert_eq!(providers.len(), 8);
        let fake_entry = providers.iter().find(|p| p["id"] == "fake").unwrap();
        assert_eq!(fake_entry["key_required"], false);
        assert_eq!(fake_entry["realtime_voice_supported"], false);
        assert_eq!(fake_entry["stt_supported"], false);
        assert_eq!(fake_entry["curated_cua_models"], json!(["demo"]));

        // 3. Hot-switch to keyless `local` via `start` (restarts child cleanly with zero API key)
        let _ = fs::remove_file(&args_log);
        let start_local: Value = client
            .post(format!("http://{admin_addr}/admin/v1/local-agent"))
            .json(&json!({
                "action": "start",
                "provider": "local",
                "voice_provider": "",
                "stt_url": ""
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(start_local["ok"], true);
        assert_eq!(start_local["managed_local_agent_running"], true);
        assert_eq!(start_local["managed_local_agent_provider"], "local");
        assert_eq!(start_local["managed_local_agent_ready_to_start"], true);
        assert_eq!(start_local["managed_local_agent_voice_provider"], "auto");
        assert!(start_local["managed_local_agent_stt_url"].is_null());

        let mut local_args = String::new();
        for _ in 0..40 {
            if let Ok(s) = fs::read_to_string(&args_log) {
                if s.contains("--provider local") {
                    local_args = s;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            local_args.contains("--provider local"),
            "expected --provider local in spawned args, got: {local_args}"
        );

        // 4. Clean stop
        let stop_resp: Value = client
            .post(format!("http://{admin_addr}/admin/v1/local-agent"))
            .json(&json!({ "action": "stop" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stop_resp["ok"], true);
        assert_eq!(stop_resp["managed_local_agent_running"], false);

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
