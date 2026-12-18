use serde::{Deserialize, Serialize};
use sky_bridge_protocol::BootstrapSessionOffer;
use std::path::PathBuf;

/// Normalized client host capabilities extracted from `Skydive.app`'s `BootstrapSessionOffer`.
///
/// Saves custom Agent Servers from parsing nested `session.computer.*` fields or raw `offer.context` lines.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostCapabilities {
    pub raw_context: String,
    /// Lowercased symbolic hotkeys enabled on the host Mac when reported by `Skydive.app`.
    pub enabled_symbolic_hotkeys: Option<Vec<String>>,
    /// `Some(true)` if `"spotlight"` is enabled, `Some(false)` if explicitly disabled in macOS System Settings,
    /// or `None` if the client did not advertise `symbolic_hotkeys`.
    pub spotlight_hotkey_enabled: Option<bool>,
    pub frame_telemetry_enabled: bool,
    pub reasoning_effort: String,
    pub default_text1_size: f64,
    pub local_notes_dir: Option<PathBuf>,
    /// Optional initial typed prompt submitted inside the bootstrap offer (`(prompt_text, submission_id)`).
    pub initial_typed_prompt: Option<(String, Option<String>)>,
}

impl HostCapabilities {
    pub fn from_offer(offer: &BootstrapSessionOffer) -> Self {
        let enabled_symbolic_hotkeys = offer.enabled_symbolic_hotkeys();
        let spotlight_hotkey_enabled = enabled_symbolic_hotkeys
            .as_ref()
            .map(|keys| keys.iter().any(|k| k.eq_ignore_ascii_case("spotlight")));

        let initial_typed_prompt = offer
            .input
            .as_ref()
            .map(|parts| parts.join("\n").trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(|text| (text, offer.submission_id.clone()));

        let (local_notes_dir, default_text1_size) =
            parse_offer_notes_config(Some(offer.context.as_str()).filter(|s| !s.trim().is_empty()));

        Self {
            raw_context: offer.context.clone(),
            enabled_symbolic_hotkeys,
            spotlight_hotkey_enabled,
            frame_telemetry_enabled: offer.frame_telemetry.unwrap_or(false),
            reasoning_effort: offer.reasoning_effort.clone(),
            default_text1_size,
            local_notes_dir,
            initial_typed_prompt,
        }
    }
}

/// Extract `Default save folder: "..."` and `Default text1 SIZE=...` advertised by `Skydive.app` in `offer.context`.
pub fn parse_offer_notes_config(context: Option<&str>) -> (Option<PathBuf>, f64) {
    let mut text1_size: f64 = 12.5;
    let mut save_dir: Option<PathBuf> = std::env::var("SKY_BRIDGE_NOTES_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde_path(&s));

    if let Some(ctx) = context {
        for line in ctx.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("Default text1 SIZE=") {
                if let Ok(parsed) = rest.trim().parse::<f64>() {
                    text1_size = parsed.clamp(11.0, 20.0);
                }
            } else if save_dir.is_none() {
                if let Some(rest) = trimmed.strip_prefix("Default save folder:") {
                    let raw_folder = rest.trim().trim_matches('"').trim();
                    if !raw_folder.is_empty() {
                        save_dir = Some(expand_tilde_path(raw_folder));
                    }
                }
            }
        }
    }
    (save_dir, text1_size)
}

pub fn expand_tilde_path(raw: &str) -> PathBuf {
    if let Some(stripped) = raw.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(stripped);
        }
    }
    PathBuf::from(raw)
}
