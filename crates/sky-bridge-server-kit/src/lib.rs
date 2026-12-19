//! # `sky-bridge-server-kit`
//!
//! Agent-agnostic Server Protocol Helper SDK built on `sky-bridge-protocol`.
//! Allows custom Agent Servers speaking the native Skydive Transceiver v1 HTTP+WebRTC protocol
//! to focus exclusively on their Agent Loop and Inference Engine optimization without implementing
//! WebRTC, `STIME` SEI, `+51 ms` picture fences, `PeerError` race correlation, or `TaskStateStore`
//! `base_revision` tracking.
//!
//! Also provides the unified multi-provider catalog (`providers`) and pluggable 4-lane SDK
//! abstractions (`lanes`: CUA, Voice/STT + pure-Rust VAD, SafetyGate, LoopGuard, prompt-injection
//! fencing, live model discovery, and actionable HTTP error formatting).

pub mod capabilities;
pub mod frame_sampler;
pub mod lanes;
pub mod providers;
pub mod session_ctx;
pub mod trace;

pub use capabilities::{expand_tilde_path, parse_offer_notes_config, HostCapabilities};
pub use frame_sampler::{AdaptiveFrameSampler, SampledTurnFrame};
pub use lanes::{
    curated_models_for_provider, discover_models, encode_wav_pcm16k, fence_untrusted_text,
    format_actionable_http_error, parse_ollama_tags_json, parse_openai_models_json,
    parse_openrouter_models_json, CuaDeltaSink, CuaFrameInput, CuaProvider, CuaStreamOutcome,
    CuaTurnTelemetry, DiscoveredModel, EnergyVad, EnergyVadConfig, FnDeltaSink, LocalSafetyGate,
    LoopGuard, LoopStatus, SafetyDecision, SafetyGate, SttProvider, VAD_SAMPLE_RATE_HZ,
};
pub use providers::{
    all_presets, preset, resolve_coordinate_space, CoordinateSpace, CuaWireProtocol, ProviderId,
    ProviderPresetSpec, ResolvedCoordSpace, VoiceLaneMode, VoiceProtocol, VoiceProviderId,
    DEFAULT_ANTHROPIC_HTTP_URL, DEFAULT_DASHSCOPE_HTTP_URL, DEFAULT_DASHSCOPE_REALTIME_WS_URL,
    DEFAULT_DEEPSEEK_HTTP_URL, DEFAULT_FAKE_HTTP_URL, DEFAULT_GEMINI_HTTP_URL,
    DEFAULT_GEMINI_LIVE_WS_URL, DEFAULT_LOCAL_HTTP_URL, DEFAULT_OPENAI_HTTP_URL,
    DEFAULT_OPENAI_REALTIME_WS_URL, DEFAULT_OPENROUTER_HTTP_URL,
};
pub use session_ctx::{
    format_execution_outcome, ActiveTurnExecution, AgentInputEvent, AgentKitBackend,
    AgentSessionContext, HttpSidecarTtsObserver, SkyBridgeAgent, TtsObserver, TurnReceipt,
};
pub use trace::{
    build_trace_api_router, delete_trajectory_session, list_trajectories, load_trajectory_detail,
    parse_jpeg_dimensions, redact_all_secrets, resolve_ffmpeg_bin, resolve_trace_root,
    resolve_trajectory_media_path, serve_file_with_range, unix_now_ms, CuaTurnTraceRecord,
    DistilledOmniEvent, DistilledVoiceEvent, SessionTracer, SessionTracerConfig, TraceFrameInput,
    TraceTurnTelemetry, TrajectoryDetail, TrajectoryFileManifest, TrajectorySummary,
    TRACE_SCHEMA_VERSION,
};
