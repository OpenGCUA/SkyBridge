//! Re-export of `sky-bridge-server-kit`'s standard, model-agnostic trajectory indexer & media resolver.
//!
//! `sky-bridge` uses this both as its local offline cache and as the shared schema for
//! proxying remote Agent Server `/skybridge/v1/trajectories` endpoints.

pub use sky_bridge_server_kit::{
    delete_trajectory_session, list_trajectories, load_trajectory_detail, resolve_trace_root,
    resolve_trajectory_media_path, serve_file_with_range, DistilledOmniEvent, DistilledVoiceEvent,
    TrajectoryDetail, TrajectoryFileManifest, TrajectorySummary,
};
