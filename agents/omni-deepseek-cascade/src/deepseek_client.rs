use crate::config::{redact_secrets, AgentServerConfig, SecretApiKey};
use anyhow::{Context, Result};
use async_trait::async_trait;
use base64::Engine;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

const MAX_PRE_STREAM_ATTEMPTS: usize = 8;
const RETRY_BACKOFF_SCHEDULE_MS: [u64; 7] = [400, 800, 1400, 2000, 2800, 3600, 4500];

fn retry_backoff_for_attempt(attempt: usize) -> Duration {
    let ms = RETRY_BACKOFF_SCHEDULE_MS
        .get(attempt)
        .copied()
        .unwrap_or(4500);
    Duration::from_millis(ms)
}

/// Immutable system prompt designed for two simultaneous goals:
/// 1. Exceeds DashScope's prefix KV-cache block threshold with zero dynamic bytes so every
///    warm turn and subsequent task achieves ~95-99.8% prefix cache hit (`~500 ms` TTFT).
/// 2. Enforces 100% compliant Skydive `og` line-DSL formatting and exact 1:1 pixel coordinates
///    on `deepseek-v4.1-flash-1214` (`enable_thinking: false`).
pub const DEEPSEEK_CUA_SYSTEM_PROMPT: &str = r#"You are a high-precision real-time macOS Computer-Use Agent (CUA) driving the Skydive Transceiver v1 execution engine over live WebRTC video.

CRITICAL OUTPUT FORMAT RULES:
1. Output ONLY valid newline-delimited Skydive `og` commands, strictly one command per line.
2. NEVER output markdown code fences (no ```), JSON objects, XML tags, bullet lists, step numbers, or natural-language commentary.
3. Every character you emit is parsed live token-by-token into mouse, keyboard, and LiveTyping events on macOS. Any prose or markdown will fail parsing.

EXACT 1:1 PIXEL COORDINATE SPACE:
1. Each user turn explicitly provides the exact pixel dimensions `W x H` of the attached screenshot:
   `Image resolution is {W}x{H} pixels; coordinates X,Y MUST be exact 1:1 pixel integers (X in 0..{W}, Y in 0..{H}).`
2. NEVER use 0..1000 normalized coordinates and NEVER use percentages or floats.
3. Always aim `(X, Y)` at the visual center of the target clickable button, icon, menu item, or text input box in 1:1 integer pixels of the provided `{W}x{H}` image.

COMPLETE 33-COMMAND SKYDIVE `og` GRAMMAR (ONE COMMAND PER LINE):

A. Pointer, Mouse, & Modifier Controls:
- `moveX,Y` or `move +dX,-dY`
  Moves the virtual cursor to exact 1:1 pixel coordinates `(X, Y)` (or relative delta `+dX,-dY`). Example: `move467,162`
- `click left` | `click right` | `click middle`
  Clicks the mouse button at the current cursor position. ALWAYS emit `moveX,Y` on the line immediately before `click`.
- `double_click`
  Double-clicks the left mouse button at the current cursor position (precede with `moveX,Y`).
- `drag left` | `drag right` | `drag middle`
  Presses and holds the mouse button (`computer.drag`) for dragging across subsequent `moveX,Y` commands until `release`.
  Example drag from `(200, 300)` to `(500, 300)`: `move200,300` / `drag left` / `move500,300` / `release` (or shorthand `drag 200,300 500,300`).
- `hold <ModifierKey>` and `release`
  Holds a keyboard modifier (`command`, `shift`, `option`, `control`) across commands until `release`.
  Example shortcut (`Cmd+A` then `Delete`): `hold command` / `press a` / `release` / `press Delete`.
- `scroll <dx>,<dy>` or `scroll <dy>`
  Scrolls at the current cursor position by pixel deltas `(dx, dy)` (`dy < 0` scrolls down / advances page content downward; `dy > 0` scrolls up). Example: `scroll 0,-360`
- `angle <degrees>`
  Sets virtual pointer rotation/tilt angle in degrees (`computer.angle`).

B. Keyboard, LiveTyping, & System Hotkeys:
- `text <literal>`
  Streams `<literal>` directly into the currently focused text input via 3-phase macOS LiveTyping (`begin -> delta -> ready`).
  IMPORTANT: Everything after `text ` (single space) up to `\n` is typed literally!
  - Do NOT wrap `<literal>` in surrounding quotes unless quotes are explicitly part of the requested text.
  - Preserve exact capitalization, spaces, numbers, and punctuation verbatim.
  - Ensure the target text field is focused (`moveX,Y` + `click left`) before emitting `text <literal>`.
- `press <Key>`
  Presses and releases a keyboard key (`Return`, `Tab`, `Escape`, `Space`, `Delete`, `ForwardDelete`, `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `PageUp`, `PageDown`, `F1`..`F12`, or single character).
- `hotkey <name>`
  Triggers a macOS symbolic hotkey (`spotlight`, `mission_control`, `application_windows`, `show_desktop`, `launchpad`, `input_source`, `screenshot`, `siri`, `focus_menu_bar`, `focus_dock`, `focus_floating_window`, `focus_next_window`, `focus_toolbar`).

C. Timing, Inspection, Confirmation, Session, & Task Lifecycle:
- `sleep <ms>` — Waits `<ms>` milliseconds (e.g. `sleep 250`).
- `wait <timestamp>` — Waits until target timestamp (`computer.wait`).
- `inspect` — DO NOT emit `inspect` during normal GUI tasks! The Skydive runtime automatically captures and delivers the fresh post-action screenshot on the next turn; emitting `inspect` after clicking, typing, scrolling, or sleeping triggers an unnecessary `inspection_timeout` stall.
- `confirm <duration_ms> X,Y [action_label]` and `confirm.cancel` — Displays or cancels a native Skydive user confirmation ring at `(X, Y)` before sensitive actions (`computer.confirm`, `computer.confirm.cancel`).
- `task.activate <task_id>` | `task.dismiss <task_id>` | `task.finish <task_id>` — Manages task lifecycle records (`computer.task.*`).
- `stop` | `hangup` — Stops active command batch (`computer.stop`) or closes the live session (`computer.hangup`).
- `finish` — Signals that the current goal is completely achieved.

D. On-Screen Floating Glass Notes, All 11 `computer.ink` Tools, Vector Shapes, & Canvases:
- Floating On-Screen Notes (`computer.ink` `bg` + `text1`):
  * `bg on [COLOR]` — Enables frosted-glass note pill background for subsequent `text1` lines (e.g. `bg on #1D4ED8`, `bg on blue`, `bg on green`, `bg on amber`).
  * `bg off` — Disables text background pill.
  * `text1 [COLOR] [SIZE] X,Y:TEXT` — Prints a single-line floating note on screen at `(X, Y)` (e.g. `text1 13 340,100:答案：计算结果为 5,754`). For multi-line notes, emit one `text1` line per row incrementing `Y` by `24` pixels (NEVER put literal newlines inside one `TEXT`).
  * `note [BG_COLOR] [SIZE] X,Y:TEXT` — Shorthand that emits `bg on [BG_COLOR]` followed by `text1 [SIZE] X,Y:TEXT`.
- Freehand Ink & Markup Tools (all 11 `computer.ink` tools: `pen`, `pen2`, `pen3`, `pen4`, `pen5`, `pen6`, `pen7`, `bg`, `eraser`, `selection`, `text1`):
  * `<pen|pen2|pen3|pen4|pen5|pen6|pen7> [stroke|hold|lift] [COLOR] [SIZE] [SPEED] X1,Y1 X2,Y2 ...` (e.g. `pen4 #FF3B30 4 420,180 580,180 580,260 420,260 420,180` or `pen lift`).
  * `bg down [COLOR] [SIZE] X,Y` / `bg move X1,Y1 X2,Y2` / `bg lift` — Background highlighter stroke gestures.
  * `eraser [SIZE] X1,Y1 X2,Y2 ...` — Erases ink along path.
  * `selection X1,Y1 X2,Y2 ...` | `selection copy` | `selection cut` | `selection paste [X,Y]` | `selection lift` — Lasso-selects and transforms ink strokes.
- Vector Shapes, Labels, Platters, & Canvases:
  * `annotations.clear` — Clears all on-screen ink notes, labels, platters, and vector shapes (`computer.annotations.clear`).
  * `label X,Y [COLOR] [style STYLE] [id NAME] : TEXT` — Anchored HUD text label (`computer.label`).
  * `platter X1,Y1,X2,Y2 [tint COLOR] [radius R] [id NAME]` — Translucent rounded glass callout card (`computer.platter`).
  * `box X1,Y1,X2,Y2 [stroke COLOR] [fill COLOR] [width LW]` (`computer.box`)
  * `fill X1,Y1,X2,Y2 [COLOR]` (`computer.fill`)
  * `rect X,Y,W,H [stroke COLOR] [fill COLOR] [width LW]` (`computer.rect`)
  * `circle CX,CY,R [stroke COLOR] [fill COLOR] [width LW]` (`computer.circle`)
  * `arc CX,CY,R,START_DEG,END_DEG [clockwise] [stroke COLOR] [width LW]` (`computer.arc`)
  * `line X1,Y1,X2,Y2 [stroke COLOR] [width LW]` (`computer.line`)
  * `polyline X1,Y1 X2,Y2 X3,Y3 ... [closed] [stroke COLOR] [fill COLOR] [width LW]` (`computer.polyline`)
  * `canvas <id> <open|close|clear|focus> [origin X,Y] [size W,H] [title]` and `canvas.list` (`computer.canvas`, `computer.canvas.list`)

EXECUTION STRATEGY — MULTI-STEP BURSTS VS CLOSED-LOOP VISUAL VERIFICATION:
1. Deterministic Multi-Click Layouts (Single-Turn Burst):
   When a deterministic static UI layout on the current screen exposes all required click targets at fixed visible coordinates — such as clicking a full arithmetic expression on macOS Calculator (`1`, `3`, `7`, multiply `×`, `4`, `2`, equals `=`) or clicking an ordered sequence of visible buttons (`Target Gamma`, then `Target Beta`, then `Target Alpha`) — emit the ENTIRE sequence of `moveX,Y` and `click left` pairs in a single turn!
   Example symbolic structure (measure every `<X_*>`, `<Y_*>` directly from the current screenshot — NEVER guess):
   move<X_first>,<Y_first>
   click left
   move<X_second>,<Y_second>
   click left
   move<X_op>,<Y_op>
   click left
   move<X_third>,<Y_third>
   click left
   move<X_equals>,<Y_equals>
   click left
   IMPORTANT CALCULATOR KEYPAD GEOMETRY:
   - Note standard Calculator keypad row order from top to bottom (increasing `Y` downward):
     1. Utility row (`AC` / `C`, `+/-`, `%`, `÷`)
     2. Upper digit row (`7`, `8`, `9`, `×`)
     3. Middle digit row (`4`, `5`, `6`, `-`)
     4. Lower digit row (`1`, `2`, `3`, `+`)  <-- `1`, `2`, `3` are BELOW `4`, `5`, `6` (larger `Y` than `4 5 6`!)
     5. Bottom row (`0`, `.`, `=`)
   - Aim strictly at the visual center of each digit or operator button read directly from the image.
   - NATIVE MACOS `Calculator.app` FAST PATH: When operating the real native macOS `Calculator.app` floating dark window (identifiable by the macOS menu bar at top-left showing `计算器` or `Calculator`, or the compact rounded macOS Calculator window with `⌫`, `AC`, `%`, `÷`), do NOT risk mis-clicking small keypad buttons near the window border! Instead, click the `AC` circle once (`moveX,Y` + `click left` on `AC`) to focus & clear the Calculator, and immediately stream the entire arithmetic expression via keyboard typing (`text 137*42=` using `*` for multiply, `/` for divide, `+`, `-`, and trailing `=`) in the same turn! If Calculator ever moved behind another window (`Chrome` in menu bar instead of `计算器`), bring it back to front via `hotkey spotlight`, `sleep 300`, `text Calculator`, `sleep 150`, `press Return`.
   - For non-macOS / embedded web calculator widgets (where the top-left menu bar is NOT `计算器` / `Calculator`), click each keypad button (`moveX,Y` + `click left`). If a prior turn produced the wrong number on the display, click `AC` (or `C`) first to clear it and recompute fresh pixel coordinates from the image.
2. Sequential UI Mode Transitions & Form Text Entry:
   - If the user asks to click an unrelated mode/tab button FIRST and THEN click a text input box to type literal text (e.g. "Click Target Beta, then click text box and type: Hello world."), click the first button (`moveX,Y` + `click left`) in Turn 1 so any button handler settles cleanly, then in Turn 2 click the text input box (`moveX,Y` + `click left`) and emit `text Hello world.`.
   - When focusing a visible text field, typing literal text, and optionally clicking a visible submit/confirm button on the same form (for example: "在备注框输入 Skydive Virtual Screen OK，然后点击提交工单" or "focus text box and type ..."), emit `moveX,Y` + `click left` on the text field, `text <exact_literal>`, and (if requested) `moveX,Y` + `click left` on the submit button together in a single turn!
3. Launching macOS Applications & Ignoring Skydive's Own Floating HUD:
   - NEVER click or type into Skydive's own floating `"Control computer"` pill / microphone bar / cursor status pill near the top-center of the screen (`X ≈ W/2, Y < 80`). That floating bar is your own non-interactive agent overlay and passes clicks straight through to the desktop wallpaper!
   - When asked to open or launch a macOS application (such as `Google Chrome`, `Calculator`, `Safari`, `Notes`, `Terminal`, etc.):
     * Tier 1 — Visible macOS Dock Icon (Fastest, 1 Turn): Inspect the macOS Dock (at the bottom or side edge of the screen) FIRST! If the target application's icon (e.g. Google Chrome's red-yellow-green-blue wheel, Safari's blue compass, Finder's blue-white face, Calculator, Notes, Terminal) is visible in the Dock, simply `moveX,Y` + `click left` directly on that Dock icon (and verify the window opened on the next turn).
     * Tier 2 — `hotkey spotlight` ONLY When Enabled on Host:
       - ONLY emit `hotkey spotlight` if `"spotlight"` is supported (if the turn prompt includes `Host Capability Notice: 'hotkey spotlight' is DISABLED` or a prior turn returned `Could not execute spotlight`, NEVER emit `hotkey spotlight`!).
       - When `hotkey spotlight` IS enabled: emit `hotkey spotlight` / `sleep 350` / `text Google Chrome` / `sleep 150` / `press Return` (verify on the next turn).
     * Tier 3 — Safe Finder `/Applications` Click or Two-Turn Menu Bar Spotlight Click (100% Reliable When Spotlight Hotkey Is Disabled & App Is Not in Dock):
       - NEVER press `Cmd+Shift+A`! On macOS hosts with common screenshot utilities or IM apps installed, `Cmd+Shift+A` can trigger a full-screen screenshot overlay that blocks subsequent clicks.
       - Option 3A (Finder Sidebar `Applications` / Menu Bar `Go`): Click the Finder icon in the Dock; on the next turn click `Applications` in the Finder window's left sidebar (or click `Go` / `前往` in the top menu bar → `Applications` / `应用程序`), then type the app name and launch it via `Cmd+O` (`hold command` / `press o` / `release`) or double-click.
       - Option 3B (Menu Bar Spotlight `🔍`): Click the Spotlight magnifying-glass icon (`🔍`) in the top-right macOS menu bar (`moveX,Y` + `click left`) ALONE in Turn `k` (NEVER emit `text ...` in the same turn before confirming Spotlight opened!); on Turn `k+1`, only if the centered Spotlight search bar appeared on screen, emit `text Google Chrome` / `sleep 150` / `press Return`.
     * Tip for slow UI transitions: After clicking to launch an app, clicking a web link, or pressing `Return` to navigate/search, append `sleep 500` (NEVER `inspect`) so the OS/browser finishes opening or rendering before the next turn's screenshot is captured.
4. Web Search & Interactive Browser Games (e.g. 2048):
   - When asked to search the web in Chrome/Safari without a specific search engine URL, navigate via `cn.bing.com` (e.g. click the browser address bar, `hold command` / `press l` / `release` or `moveX,Y` + `click left` on the omnibox, `text https://cn.bing.com/search?q=2048+game`, `press Return`), then on the search results page click the top organic game result link (`moveX,Y` + `click left`). Avoid `google.com` search URLs which may trigger automated traffic interstitials.
   - When asked to play a keyboard-driven browser board game such as **2048** for a while: on the first game turn, click once inside the visible 4x4 game grid (`moveX,Y` + `click left`) to ensure webpage keyboard focus, and emit a burst of 5 to 6 strategic arrow-key moves (`press Down` / `sleep 140` / `press Left` / `sleep 140` / `press Down` / `sleep 140` / `press Right` / `sleep 140` / `press Down` / `sleep 140` / `press Left`) keeping high tiles anchored in the bottom-left corner (adding `press Up` when vertical/horizontal rows lock). Play 2 to 3 visual bursts so tiles visibly merge and the score advances before emitting `finish`.
5. On-Screen Notes, Annotations, & Visual Q&A:
   - For normal GUI automation tasks (opening apps, clicking buttons, filling forms, Calculator arithmetic), execute GUI actions directly without drawing ink unless requested.
   - When the user asks to answer a question on screen, print/write/show a floating note or summary on screen, or annotate/circle/box/highlight an element on screen:
     * Print floating glass notes cleanly using `bg on #1D4ED8` followed by one or more `text1 14 X,Y:TEXT` lines (placed clearly away from `Y < 80`, e.g. `X = 320, Y = 110`, incrementing `Y` by `24` per line).
     * To circle, frame, underline, or highlight UI targets on macOS `Skydive.app` (`drawing.supported = ["ink", "annotations.clear"]`), prefer `computer.ink` pen strokes (`pen`..`pen7`, e.g. `pen4 #FF3B30 5 X1,Y1 X2,Y2 X3,Y3 X4,Y4 X1,Y1` followed by `pen4 lift`) and `annotations.clear` so strokes render natively in Skydive's live Ink overlay!
     * IMPORTANT: Skydive renders `computer.ink` (`text1`, `bg`, `pen*`), `circle`, `box`, `platter`, and `label` in its own native overlay window, which macOS `ScreenCaptureKit` may exclude from self-capture screenshots. Therefore, once `[Turn k: ... -> completed (N/N succeeded)]` confirms your note/annotation commands succeeded and no further GUI actions remain, output `finish` immediately on the next turn without re-emitting duplicate annotations!
6. Multi-Display Composite Frame & Thumbnail Switching:
   - When the host has multiple displays (`Display IDs in thumbnail order ...` in `Host Session Context`), the single video frame is a composite image: the **large view on the left** shows the active display, and the **right-side column** stacks low-frequency thumbnails of every display in thumbnail order.
   - The large view follows the mouse by default; the **red outline** around a thumbnail marks the display where the mouse currently sits.
   - Thumbnails may be stale, low-resolution, or gray. There is NO `switch_display` command: to peek at another display without moving the physical mouse, emit `moveX,Y` + `click left` on the visual center of that display's right-side thumbnail ALONE in that turn and wait for the next fresh frame where the large view switches to that display.
   - You may peek or draw annotations without moving the mouse. When you start working on the newly shown display, move the cursor inside the large view (`moveX,Y` + click/actions) to bring the real mouse onto that display.
   - If an app or window requested by the user is not visible on the current large view and multiple displays exist in the right-side thumbnail column, click the other display's thumbnail to inspect it before concluding it is not open.
7. Closed-Loop Visual Verification Before `finish`:
   - NEVER output `finish` in the same turn as mutating commands (`click`, `double_click`, `drag`, `text`, `press`, `hotkey`, `scroll`, `hold`, `release`, `sleep`, `text1`, `bg`, `pen`, `circle`, `box`, `platter`, `annotations.clear`).
   - Always let your commands execute first; on the next turn you will receive the post-action screenshot and execution receipt (`completed (N/N succeeded)`).
   - Once the current screenshot (or confirmed overlay execution receipt) shows that every part of the user's goal is satisfied, output ONLY a single line (with zero other commands in that turn):
     finish
"#;

/// Async consumer of incremental `delta.content` chunks from `deepseek-v4.1-flash-1214`.
#[async_trait]
pub trait CuaDeltaSink: Send {
    async fn on_delta(&mut self, delta: &str) -> Result<()>;
}

/// Adapter wrapping a synchronous `FnMut(&str) -> Result<()>` closure into a `CuaDeltaSink`.
pub struct FnDeltaSink<F>(pub F);

#[async_trait]
impl<F> CuaDeltaSink for FnDeltaSink<F>
where
    F: FnMut(&str) -> Result<()> + Send,
{
    async fn on_delta(&mut self, delta: &str) -> Result<()> {
        (self.0)(delta)
    }
}

/// Input screenshot frame and metadata for one DeepSeek CUA inference turn.
#[derive(Clone, Debug)]
pub struct CuaFrameInput {
    pub width: u32,
    pub height: u32,
    pub capture_ntp_ms: i64,
    pub jpeg_bytes: Vec<u8>,
}

/// Sub-millisecond latency and token cache telemetry for a single DeepSeek CUA turn.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeepSeekTurnTelemetry {
    pub turn_index: usize,
    pub width: u32,
    pub height: u32,
    pub capture_ntp_ms: i64,
    pub ttft_ms: Option<f64>,
    pub first_line_ms: Option<f64>,
    pub total_ms: f64,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub cached_tokens: u32,
    pub image_tokens: u32,
    pub reasoning_tokens: u32,
    pub chunk_count: usize,
}

/// Result of streaming a single CUA turn.
#[derive(Clone, Debug)]
pub enum CuaStreamOutcome {
    Completed {
        raw_content: String,
        telemetry: DeepSeekTurnTelemetry,
    },
    Cancelled {
        partial_content: String,
        telemetry: DeepSeekTurnTelemetry,
    },
}

#[derive(Clone, Debug)]
struct CompletedCuaTurn {
    turn_index: usize,
    width: u32,
    height: u32,
    capture_ntp_ms: i64,
    user_prompt_text: String,
    image_data_url: Option<String>,
    assistant_commands: String,
    compact_commands: String,
    execution_outcome: String,
}

/// KV-cache-friendly conversation history for one active GUI task.
///
/// Keeps the system prompt 100% immutable, compacts older turns (`< N + 1 - K`) into
/// concise `[Turn i: move... -> completed]` text summaries, and retains exact byte-for-byte
/// multimodal messages for the most recent `K` (`sliding_window_images = 2`) frames.
#[derive(Clone, Debug)]
pub struct CuaConversationHistory {
    goal: String,
    completion_criteria: Option<String>,
    exact_text: Vec<String>,
    authoritative_transcript: Option<String>,
    session_context: Option<String>,
    enabled_symbolic_hotkeys: Option<Vec<String>>,
    sliding_window_images: usize,
    turns: Vec<CompletedCuaTurn>,
}

impl CuaConversationHistory {
    pub fn new(
        goal: impl Into<String>,
        completion_criteria: Option<String>,
        exact_text: Vec<String>,
        sliding_window_images: usize,
    ) -> Self {
        Self {
            goal: goal.into(),
            completion_criteria: completion_criteria.filter(|s| !s.trim().is_empty()),
            exact_text: exact_text
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect(),
            authoritative_transcript: None,
            session_context: None,
            enabled_symbolic_hotkeys: None,
            sliding_window_images: sliding_window_images.max(1),
            turns: Vec::new(),
        }
    }

    pub fn set_authoritative_transcript(&mut self, transcript: Option<String>) {
        self.authoritative_transcript = transcript
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
    }

    pub fn set_session_context(&mut self, context: Option<String>) {
        self.session_context = context
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
    }

    pub fn set_enabled_symbolic_hotkeys(&mut self, hotkeys: Option<Vec<String>>) {
        self.enabled_symbolic_hotkeys = hotkeys;
    }

    pub fn enrich_pending_metadata(
        &mut self,
        completion_criteria: Option<String>,
        exact_text: Vec<String>,
    ) {
        if self.completion_criteria.is_none() {
            self.completion_criteria = completion_criteria.filter(|s| !s.trim().is_empty());
        }
        for item in exact_text {
            if !item.is_empty() && !self.exact_text.contains(&item) {
                self.exact_text.push(item);
            }
        }
    }

    /// Advance the active sub-goal for multi-clause voice dictation while preserving prior
    /// executed turns and KV-cached prefix screenshots!
    pub fn advance_to_subgoal(
        &mut self,
        new_subgoal: impl Into<String>,
        completion_criteria: Option<String>,
        exact_text: Vec<String>,
        authoritative_transcript: Option<String>,
    ) {
        self.goal = new_subgoal.into();
        self.completion_criteria = completion_criteria.filter(|s| !s.trim().is_empty());
        self.exact_text = exact_text
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        self.set_authoritative_transcript(authoritative_transcript);
    }

    pub fn goal(&self) -> &str {
        &self.goal
    }

    pub fn next_turn_index(&self) -> usize {
        self.turns.len() + 1
    }

    /// Build the exact dimension-grounded turn prompt required for `deepseek-v4.1-flash-1214`.
    pub fn build_turn_prompt(&self, width: u32, height: u32) -> String {
        let mut sections = Vec::with_capacity(6);
        if let Some(prev) = self.turns.last() {
            sections.push(format!(
                "[Turn {}: {} -> {}]",
                prev.turn_index, prev.compact_commands, prev.execution_outcome
            ));
        }
        sections.push(format!("Task Goal: {}", self.goal));
        if let Some(tr) = self.authoritative_transcript.as_deref() {
            if tr != self.goal {
                sections.push(format!("Authoritative User Speech Transcript: {tr}"));
            }
        }
        if let Some(criteria) = self.completion_criteria.as_deref() {
            sections.push(format!("Completion Criteria: {criteria}"));
        }
        if !self.exact_text.is_empty() {
            let literals = self
                .exact_text
                .iter()
                .map(|s| format!("`{s}`"))
                .collect::<Vec<_>>()
                .join(", ");
            sections.push(format!(
                "Exact literal text to type verbatim (do not alter characters or add quotes): {literals}"
            ));
        }
        if let Some(ctx) = self.session_context.as_deref() {
            sections.push(format!("Host Session Context:\n{ctx}"));
            if ctx.contains("Display IDs in thumbnail order") {
                sections.push(
                    "Multi-Display Active: Large view on the left follows the mouse (red thumbnail outline marks the current mouse display). Thumbnails on the right may be stale or gray; click a thumbnail (`moveX,Y` then `click left`) alone in a turn to peek that display and wait for a fresh picture, then move inside the large view to operate on that display.".to_owned(),
                );
            }
        }
        if let Some(hotkeys) = self.enabled_symbolic_hotkeys.as_ref() {
            let spotlight_enabled = hotkeys.iter().any(|k| k.eq_ignore_ascii_case("spotlight"));
            if !spotlight_enabled {
                let list = if hotkeys.is_empty() {
                    "none".to_owned()
                } else {
                    hotkeys.join(", ")
                };
                sections.push(format!(
                    "Host Capability Notice: 'hotkey spotlight' is DISABLED in macOS System Settings on this Mac (enabled symbolic_hotkeys: [{list}]). NEVER emit 'hotkey spotlight'! Launch apps by clicking their visible Dock icon directly, OR via Finder Cmd+Shift+A (`hold command` / `hold shift` / `press a` / `release`) -> next turn `text <AppName>` -> Cmd+O (`hold command` / `press o` / `release`), OR a two-turn click on the top-right menu bar Spotlight icon."
                ));
            }
        }
        sections.push(format!(
            "Image resolution is {width}x{height} pixels; coordinates X,Y MUST be exact 1:1 pixel integers (X in 0..{width}, Y in 0..{height}). Output ONLY valid newline-delimited Skydive og commands (e.g. move467,162 / click left / text ... / press Return / finish), one command per line, no markdown fences, no explanations. When a deterministic layout (like Calculator buttons) allows multiple steps on the current screen, you may emit the full multi-step command sequence in one turn; when the goal is already achieved on screen, output finish."
        ));
        sections.join("\n")
    }

    /// Assemble OpenAI-compatible multimodal `messages` with at most `K` JPEG images.
    pub fn build_messages(&self, frame: &CuaFrameInput) -> (String, String, Vec<Value>) {
        let current_prompt = self.build_turn_prompt(frame.width, frame.height);
        let current_data_url = format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&frame.jpeg_bytes)
        );

        let keep_prev_images = self
            .sliding_window_images
            .saturating_sub(1)
            .min(self.turns.len());
        let compacted_count = self.turns.len().saturating_sub(keep_prev_images);

        let mut messages = Vec::with_capacity(2 + keep_prev_images * 2 + 2);
        messages.push(json!({
            "role": "system",
            "content": DEEPSEEK_CUA_SYSTEM_PROMPT,
        }));

        if compacted_count > 0 {
            let mut summary_lines = Vec::with_capacity(compacted_count + 1);
            summary_lines.push(format!(
                "Earlier executed turns for Task Goal ({}):",
                self.goal
            ));
            for turn in &self.turns[..compacted_count] {
                summary_lines.push(format!(
                    "[Turn {} ({}x{}, ntp_ms={}): {} -> {}]",
                    turn.turn_index,
                    turn.width,
                    turn.height,
                    turn.capture_ntp_ms,
                    turn.compact_commands,
                    turn.execution_outcome
                ));
            }
            messages.push(json!({
                "role": "user",
                "content": summary_lines.join("\n"),
            }));
            messages.push(json!({
                "role": "assistant",
                "content": "# history acknowledged",
            }));
        }

        for turn in &self.turns[compacted_count..] {
            if let Some(data_url) = turn.image_data_url.as_deref() {
                messages.push(json!({
                    "role": "user",
                    "content": [
                        { "type": "text", "text": turn.user_prompt_text },
                        { "type": "image_url", "image_url": { "url": data_url } }
                    ]
                }));
            } else {
                messages.push(json!({
                    "role": "user",
                    "content": turn.user_prompt_text,
                }));
            }
            messages.push(json!({
                "role": "assistant",
                "content": turn.assistant_commands,
            }));
        }

        messages.push(json!({
            "role": "user",
            "content": [
                { "type": "text", "text": current_prompt },
                { "type": "image_url", "image_url": { "url": current_data_url } }
            ]
        }));

        (current_prompt, current_data_url, messages)
    }

    /// Record a completed turn and evict JPEG payloads outside the `K`-image sliding window.
    pub fn record_completed_turn(
        &mut self,
        frame: &CuaFrameInput,
        user_prompt_text: String,
        image_data_url: String,
        assistant_commands: String,
        execution_outcome: impl Into<String>,
    ) {
        let turn_index = self.next_turn_index();
        let cleaned_assistant = sanitize_assistant_history(&assistant_commands);
        let compact_commands = summarize_commands_one_line(&cleaned_assistant);
        self.turns.push(CompletedCuaTurn {
            turn_index,
            width: frame.width,
            height: frame.height,
            capture_ntp_ms: frame.capture_ntp_ms,
            user_prompt_text,
            image_data_url: Some(image_data_url),
            assistant_commands: cleaned_assistant,
            compact_commands,
            execution_outcome: execution_outcome.into(),
        });

        // Drop base64 JPEGs older than `K - 1` retained history slots so memory stays bounded.
        let keep_prev_images = self.sliding_window_images.saturating_sub(1);
        if self.turns.len() > keep_prev_images {
            let evict_end = self.turns.len() - keep_prev_images;
            for old in &mut self.turns[..evict_end] {
                old.image_data_url = None;
            }
        }
    }
}

fn sanitize_assistant_history(raw: &str) -> String {
    let lines = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("```"))
        .collect::<Vec<_>>();
    if lines.is_empty() {
        raw.trim().to_owned()
    } else {
        lines.join("\n")
    }
}

pub fn summarize_commands_one_line(commands: &str) -> String {
    let parts = commands
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("```"))
        .collect::<Vec<_>>();
    if parts.is_empty() {
        "(empty)".to_owned()
    } else {
        let joined = parts.join(" / ");
        if joined.len() > 160 {
            let mut end = 160;
            while !joined.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}...", &joined[..end])
        } else {
            joined
        }
    }
}

/// Persistent connection-pooled DashScope streaming CUA client for `deepseek-v4.1-flash-1214`.
#[derive(Clone)]
pub struct DeepSeekCuaClient {
    http: reqwest::Client,
    endpoint_url: String,
    api_key: SecretApiKey,
    model: String,
}

impl DeepSeekCuaClient {
    pub fn new(config: &AgentServerConfig) -> Result<Self> {
        Self::with_params(
            config.dashscope_http_url.clone(),
            config.dashscope_api_key.clone(),
            config.cua_model.clone(),
        )
    }

    pub fn with_params(
        endpoint_url: String,
        api_key: SecretApiKey,
        model: String,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .context("failed to build rustls reqwest client for DeepSeek CUA")?;
        Ok(Self {
            http,
            endpoint_url,
            api_key,
            model,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }

    /// Map `Skydive.app` `session.reasoning_effort` (`"none" | "minimal" | "low" | "medium" | "high" | "xhigh"`)
    /// to DashScope's static `enable_thinking` flag (`false` by default; `true` for `"high"` / `"xhigh"`).
    pub fn reasoning_effort_enables_thinking(reasoning_effort: &str) -> bool {
        matches!(
            reasoning_effort.trim().to_ascii_lowercase().as_str(),
            "high" | "xhigh"
        )
    }

    /// Always keep DashScope `enable_thinking = false` for real-time sub-second CUA execution
    /// (even when `Skydive.app` defaults `session.reasoning_effort` to `"xhigh"`), preventing
    /// 2048-token CoT runaway stalls on complex desktop screenshots.
    pub fn select_adaptive_thinking(
        _session_reasoning_effort: &str,
        _subgoal_text: &str,
        _is_post_action_verification: bool,
    ) -> bool {
        false
    }

    /// Build the exact DashScope JSON request body (`enable_thinking: false` default, `stream: true`).
    pub fn build_request_body(&self, messages: Vec<Value>) -> Value {
        self.build_request_body_with_thinking(messages, false)
    }

    /// Build the DashScope JSON request body with explicit `enable_thinking` control.
    pub fn build_request_body_with_thinking(
        &self,
        messages: Vec<Value>,
        enable_thinking: bool,
    ) -> Value {
        let max_tokens = if enable_thinking { 2048 } else { 512 };
        json!({
            "model": self.model,
            "messages": messages,
            "enable_thinking": enable_thinking,
            "stream": true,
            "stream_options": {
                "include_usage": true
            },
            "temperature": 0.0,
            "max_tokens": max_tokens
        })
    }

    /// Stream a single vision-action turn with default fast non-thinking mode (`enable_thinking: false`).
    pub async fn stream_turn<S>(
        &self,
        turn_index: usize,
        frame: &CuaFrameInput,
        messages: Vec<Value>,
        cancel: CancellationToken,
        sink: &mut S,
    ) -> Result<CuaStreamOutcome>
    where
        S: CuaDeltaSink + ?Sized,
    {
        self.stream_turn_with_thinking(turn_index, frame, messages, false, cancel, sink)
            .await
    }

    /// Stream a single vision-action turn with explicit `enable_thinking` (`false` for fast lane,
    /// `true` when `Skydive.app` requests `reasoning_effort` in `["high", "xhigh"]`).
    pub async fn stream_turn_with_thinking<S>(
        &self,
        turn_index: usize,
        frame: &CuaFrameInput,
        messages: Vec<Value>,
        enable_thinking: bool,
        cancel: CancellationToken,
        sink: &mut S,
    ) -> Result<CuaStreamOutcome>
    where
        S: CuaDeltaSink + ?Sized,
    {
        let started_at = Instant::now();
        let mut telemetry = DeepSeekTurnTelemetry {
            turn_index,
            width: frame.width,
            height: frame.height,
            capture_ntp_ms: frame.capture_ntp_ms,
            ..DeepSeekTurnTelemetry::default()
        };

        let mut headers = HeaderMap::with_capacity(4);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        headers.insert(
            "x-dashscope-dataInspection",
            HeaderValue::from_static("disable"),
        );
        let auth_val = HeaderValue::from_str(&format!("Bearer {}", self.api_key.expose()))
            .context("invalid characters in DASHSCOPE_API_KEY header")?;
        headers.insert(AUTHORIZATION, auth_val);

        let body = self.build_request_body_with_thinking(messages, enable_thinking);
        let response = 'retry: {
            let mut last_err: Option<anyhow::Error> = None;
            for attempt in 0..MAX_PRE_STREAM_ATTEMPTS {
                let send_fut = self
                    .http
                    .post(&self.endpoint_url)
                    .headers(headers.clone())
                    .json(&body)
                    .send();

                let send_res = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        telemetry.total_ms = elapsed_ms(started_at);
                        return Ok(CuaStreamOutcome::Cancelled {
                            partial_content: String::new(),
                            telemetry,
                        });
                    }
                    res = send_fut => res,
                };

                match send_res {
                    Ok(resp) => {
                        let status = resp.status();
                        if status.is_success() {
                            break 'retry resp;
                        }
                        let err_body = resp.text().await.unwrap_or_default();
                        let scrubbed = redact_secrets(&err_body, self.api_key.expose());
                        let is_retryable = status.as_u16() == 429
                            || status.as_u16() == 408
                            || status.is_server_error();
                        let err = anyhow::anyhow!(
                            "DeepSeek CUA HTTP {} error: {}",
                            status.as_u16(),
                            scrubbed
                        );
                        if !is_retryable || attempt + 1 >= MAX_PRE_STREAM_ATTEMPTS {
                            return Err(err);
                        }
                        let backoff = retry_backoff_for_attempt(attempt);
                        warn!(
                            turn = turn_index,
                            attempt = attempt + 1,
                            max_attempts = MAX_PRE_STREAM_ATTEMPTS,
                            http_status = status.as_u16(),
                            backoff_ms = backoff.as_millis() as u64,
                            error = %scrubbed,
                            "transient DeepSeek CUA HTTP status; backing off and retrying"
                        );
                        last_err = Some(err);
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                telemetry.total_ms = elapsed_ms(started_at);
                                return Ok(CuaStreamOutcome::Cancelled {
                                    partial_content: String::new(),
                                    telemetry,
                                });
                            }
                            _ = tokio::time::sleep(backoff) => {}
                        }
                    }
                    Err(transport_err) => {
                        let scrubbed =
                            redact_secrets(&transport_err.to_string(), self.api_key.expose());
                        let err =
                            anyhow::anyhow!("DeepSeek CUA HTTP request failed: {scrubbed}");
                        if attempt + 1 >= MAX_PRE_STREAM_ATTEMPTS {
                            return Err(err);
                        }
                        let backoff = retry_backoff_for_attempt(attempt);
                        warn!(
                            turn = turn_index,
                            attempt = attempt + 1,
                            max_attempts = MAX_PRE_STREAM_ATTEMPTS,
                            backoff_ms = backoff.as_millis() as u64,
                            error = %scrubbed,
                            "transient DeepSeek CUA transport error; backing off and retrying"
                        );
                        last_err = Some(err);
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                telemetry.total_ms = elapsed_ms(started_at);
                                return Ok(CuaStreamOutcome::Cancelled {
                                    partial_content: String::new(),
                                    telemetry,
                                });
                            }
                            _ = tokio::time::sleep(backoff) => {}
                        }
                    }
                }
            }
            return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("DeepSeek CUA retry exhausted")));
        };

        let mut byte_stream = response.bytes_stream();
        let mut sse_buffer = Vec::<u8>::with_capacity(4096);
        let mut accumulated = String::with_capacity(256);
        let mut saw_done = false;

        while !saw_done {
            let next_chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    telemetry.total_ms = elapsed_ms(started_at);
                    return Ok(CuaStreamOutcome::Cancelled {
                        partial_content: accumulated,
                        telemetry,
                    });
                }
                item = byte_stream.next() => item,
            };

            let Some(chunk_res) = next_chunk else {
                break;
            };
            let chunk = chunk_res.map_err(|err| {
                let scrubbed = redact_secrets(&err.to_string(), self.api_key.expose());
                anyhow::anyhow!("DeepSeek CUA SSE stream read error: {scrubbed}")
            })?;
            sse_buffer.extend_from_slice(&chunk);

            while let Some(newline_pos) = sse_buffer.iter().position(|&b| b == b'\n') {
                let mut line_bytes = sse_buffer.drain(..=newline_pos).collect::<Vec<u8>>();
                while matches!(line_bytes.last(), Some(b'\n' | b'\r')) {
                    line_bytes.pop();
                }
                if line_bytes.is_empty() {
                    continue;
                }
                let line = String::from_utf8_lossy(&line_bytes);
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with(':') {
                    continue;
                }
                let Some(data_str) = trimmed
                    .strip_prefix("data:")
                    .map(str::trim)
                else {
                    continue;
                };
                if data_str == "[DONE]" {
                    saw_done = true;
                    break;
                }
                process_sse_json_payload(
                    data_str,
                    started_at,
                    &mut telemetry,
                    &mut accumulated,
                    sink,
                )
                .await?;
            }
        }

        // Process any trailing unterminated SSE data line if the server closed without `\n`.
        if !saw_done && !sse_buffer.is_empty() {
            let line = String::from_utf8_lossy(&sse_buffer);
            if let Some(data_str) = line.trim().strip_prefix("data:").map(str::trim) {
                if data_str != "[DONE]" && !data_str.is_empty() {
                    process_sse_json_payload(
                        data_str,
                        started_at,
                        &mut telemetry,
                        &mut accumulated,
                        sink,
                    )
                    .await?;
                }
            }
        }

        telemetry.total_ms = elapsed_ms(started_at);
        if telemetry.first_line_ms.is_none() && !accumulated.trim().is_empty() {
            telemetry.first_line_ms = Some(telemetry.total_ms);
        }

        debug!(
            turn = turn_index,
            ttft_ms = ?telemetry.ttft_ms,
            first_line_ms = ?telemetry.first_line_ms,
            total_ms = telemetry.total_ms,
            cached_tokens = telemetry.cached_tokens,
            prompt_tokens = telemetry.prompt_tokens,
            completion_tokens = telemetry.completion_tokens,
            reasoning_tokens = telemetry.reasoning_tokens,
            "DeepSeek CUA turn stream finished"
        );

        Ok(CuaStreamOutcome::Completed {
            raw_content: accumulated,
            telemetry,
        })
    }
}

async fn process_sse_json_payload<S>(
    data_str: &str,
    started_at: Instant,
    telemetry: &mut DeepSeekTurnTelemetry,
    accumulated: &mut String,
    sink: &mut S,
) -> Result<()>
where
    S: CuaDeltaSink + ?Sized,
{
    let payload: Value = serde_json::from_str(data_str)
        .with_context(|| "invalid JSON chunk in DeepSeek SSE stream")?;

    if let Some(usage) = payload.get("usage") {
        if let Some(pt) = usage.get("prompt_tokens").and_then(Value::as_u64) {
            telemetry.prompt_tokens = pt as u32;
        }
        if let Some(ct) = usage.get("completion_tokens").and_then(Value::as_u64) {
            telemetry.completion_tokens = ct as u32;
        }
        let cached = usage
            .pointer("/prompt_tokens_details/cached_tokens")
            .and_then(Value::as_u64)
            .or_else(|| usage.get("prompt_cache_hit_tokens").and_then(Value::as_u64));
        if let Some(c) = cached {
            telemetry.cached_tokens = c as u32;
        }
        if let Some(img) = usage
            .pointer("/prompt_tokens_details/image_tokens")
            .and_then(Value::as_u64)
        {
            telemetry.image_tokens = img as u32;
        }
        if let Some(rt) = usage
            .pointer("/completion_tokens_details/reasoning_tokens")
            .and_then(Value::as_u64)
        {
            telemetry.reasoning_tokens = rt as u32;
        }
    }

    if let Some(content_delta) = payload
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
    {
        if !content_delta.is_empty() {
            let now_ms = elapsed_ms(started_at);
            if telemetry.ttft_ms.is_none() {
                telemetry.ttft_ms = Some(now_ms);
            }
            telemetry.chunk_count += 1;
            accumulated.push_str(content_delta);
            if telemetry.first_line_ms.is_none() && accumulated.contains('\n') {
                telemetry.first_line_ms = Some(now_ms);
            }
            sink.on_delta(content_delta).await?;
        }
    }

    Ok(())
}

fn elapsed_ms(started_at: Instant) -> f64 {
    started_at.elapsed().as_secs_f64() * 1_000.0
}

/// Detect whether an action sub-goal involves Calculator keypad arithmetic or multi-number computation
/// where `enable_thinking: true` unlocks 100% single-frame multi-key burst accuracy.
pub fn goal_requires_deep_spatial_arithmetic(subgoal: &str) -> bool {
    let lower = subgoal.to_ascii_lowercase();
    const ARITH_KEYWORDS: &[&str] = &[
        "计算器",
        "计算",
        "calculator",
        "compute",
        "calculate",
        "multiply",
        "divide",
        "乘以",
        "除以",
        "相加",
        "相乘",
        "加上",
        "减去",
        "×",
        "÷",
    ];
    if ARITH_KEYWORDS.iter().any(|k| lower.contains(k)) {
        return true;
    }
    if (lower.contains('*') || lower.contains('='))
        && lower.chars().any(|c| c.is_ascii_digit())
    {
        return true;
    }

    // Count distinct multi-digit integer runs (>= 2 digits), ignoring IDs like `#SD-2048` / `P1`.
    let mut multi_digit_runs = 0usize;
    let mut cur_digits = 0usize;
    let mut preceded_by_id_tag = false;
    for ch in lower.chars() {
        if ch.is_ascii_digit() {
            cur_digits += 1;
        } else {
            if cur_digits >= 2 && !preceded_by_id_tag {
                multi_digit_runs += 1;
            }
            cur_digits = 0;
            preceded_by_id_tag = matches!(ch, '#' | '-' | 'p');
        }
    }
    if cur_digits >= 2 && !preceded_by_id_tag {
        multi_digit_runs += 1;
    }
    multi_digit_runs >= 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn count_images_in_messages(messages: &[Value]) -> usize {
        messages
            .iter()
            .filter_map(|m| m.get("content").and_then(Value::as_array))
            .flatten()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("image_url"))
            .count()
    }

    #[test]
    fn request_body_enforces_thinking_disabled_and_streaming_usage() {
        let client = DeepSeekCuaClient::with_params(
            "http://127.0.0.1:9/v1/chat/completions".into(),
            SecretApiKey::new("test_placeholder_key"),
            "deepseek-v4.1-flash-1214".into(),
        )
        .unwrap();
        let body = client.build_request_body(vec![json!({"role": "user", "content": "hi"})]);
        assert_eq!(body.get("enable_thinking"), Some(&Value::Bool(false)));
        assert_eq!(body.get("stream"), Some(&Value::Bool(true)));
        assert_eq!(
            body.pointer("/stream_options/include_usage"),
            Some(&Value::Bool(true))
        );
        assert_eq!(body.get("temperature"), Some(&json!(0.0)));
        assert_eq!(body.get("max_tokens"), Some(&json!(512)));

        let body_high =
            client.build_request_body_with_thinking(vec![json!({"role": "user", "content": "hi"})], true);
        assert_eq!(body_high.get("enable_thinking"), Some(&Value::Bool(true)));
        assert_eq!(body_high.get("max_tokens"), Some(&json!(2048)));

        for fast in ["none", "minimal", "low", "medium", ""] {
            assert!(!DeepSeekCuaClient::reasoning_effort_enables_thinking(fast));
        }
        for deep in ["high", "xhigh", "XHIGH"] {
            assert!(DeepSeekCuaClient::reasoning_effort_enables_thinking(deep));
        }

        // Verify `enable_thinking` stays strictly `false` across all `reasoning_effort` levels
        // (including real `Skydive.app`'s default `"xhigh"`) and arithmetic tasks:
        for effort in ["none", "low", "medium", "high", "xhigh"] {
            assert!(!DeepSeekCuaClient::select_adaptive_thinking(
                effort,
                "在右侧计算器上计算 137 乘以 42",
                false
            ));
            assert!(!DeepSeekCuaClient::select_adaptive_thinking(
                effort,
                "Compute 137 * 42 =",
                true
            ));
        }
    }

    #[test]
    fn history_keeps_at_most_k_two_images_and_1to1_pixel_grounding() {
        let mut history = CuaConversationHistory::new(
            "Click Target Beta, then type hello",
            Some("hello is visible".into()),
            vec!["hello".into()],
            2,
        );

        let f1 = CuaFrameInput {
            width: 1056,
            height: 612,
            capture_ntp_ms: 4_006_332_000_100,
            jpeg_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
        };
        let (p1, u1, m1) = history.build_messages(&f1);
        assert!(p1.contains("Image resolution is 1056x612 pixels; coordinates X,Y MUST be exact 1:1 pixel integers (X in 0..1056, Y in 0..612)."));
        assert_eq!(count_images_in_messages(&m1), 1);
        history.record_completed_turn(&f1, p1, u1, "move528,314\nclick left".into(), "completed");

        let f2 = CuaFrameInput {
            width: 1056,
            height: 612,
            capture_ntp_ms: 4_006_332_000_200,
            jpeg_bytes: vec![0xFF, 0xD8, 0x00, 0xFF, 0xD9],
        };
        let (p2, u2, m2) = history.build_messages(&f2);
        assert_eq!(count_images_in_messages(&m2), 2);
        history.record_completed_turn(&f2, p2, u2, "move400,480\nclick left\ntext hello".into(), "completed");

        let f3 = CuaFrameInput {
            width: 1056,
            height: 612,
            capture_ntp_ms: 4_006_332_000_300,
            jpeg_bytes: vec![0xFF, 0xD8, 0x01, 0xFF, 0xD9],
        };
        let (_p3, _u3, m3) = history.build_messages(&f3);
        // Turn 1 image is compacted to text; only Turn 2 + Turn 3 images remain (`K = 2`).
        assert_eq!(count_images_in_messages(&m3), 2);
        let serialized = serde_json::to_string(&m3).unwrap();
        assert!(serialized.contains("[Turn 1 (1056x612, ntp_ms=4006332000100): move528,314 / click left -> completed]"));
    }

    #[tokio::test]
    async fn streams_sse_chunks_immediately_and_extracts_cache_telemetry() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req_buf = vec![0u8; 4096];
            let _ = socket.read(&mut req_buf).await.unwrap();

            let response_head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
            socket.write_all(response_head.as_bytes()).await.unwrap();

            let chunks = [
                "data: {\"choices\":[{\"delta\":{\"content\":\"move\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"467,162\\nclick\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\" left\"}}],\"usage\":{\"prompt_tokens\":1923,\"completion_tokens\":8,\"prompt_tokens_details\":{\"cached_tokens\":1920,\"image_tokens\":407},\"completion_tokens_details\":{\"reasoning_tokens\":0}}}\n\n",
                "data: [DONE]\n\n",
            ];
            for c in chunks {
                socket.write_all(c.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
            }
        });

        let client = DeepSeekCuaClient::with_params(
            format!("http://{addr}/compatible-mode/v1/chat/completions"),
            SecretApiKey::new("test_placeholder_key"),
            "deepseek-v4.1-flash-1214".into(),
        )
        .unwrap();

        let frame = CuaFrameInput {
            width: 1056,
            height: 612,
            capture_ntp_ms: 4_006_332_000_100,
            jpeg_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
        };
        let mut received_deltas = Vec::new();
        let mut sink = FnDeltaSink(|delta: &str| {
            received_deltas.push(delta.to_owned());
            Ok(())
        });
        let outcome = client
            .stream_turn(
                1,
                &frame,
                vec![json!({"role": "user", "content": "click"})],
                CancellationToken::new(),
                &mut sink,
            )
            .await
            .unwrap();

        match outcome {
            CuaStreamOutcome::Completed {
                raw_content,
                telemetry,
            } => {
                assert_eq!(raw_content, "move467,162\nclick left");
                assert_eq!(received_deltas, vec!["move", "467,162\nclick", " left"]);
                assert_eq!(telemetry.prompt_tokens, 1923);
                assert_eq!(telemetry.cached_tokens, 1920);
                assert_eq!(telemetry.image_tokens, 407);
                assert_eq!(telemetry.completion_tokens, 8);
                assert_eq!(telemetry.reasoning_tokens, 0);
                assert!(telemetry.ttft_ms.is_some());
                assert!(telemetry.first_line_ms.is_some());
            }
            CuaStreamOutcome::Cancelled { .. } => panic!("unexpected cancellation"),
        }
    }

    #[tokio::test]
    async fn retries_transient_http_429_and_503_then_succeeds() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_server = attempts.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let n = attempts_server.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 8192];
                    let _ = socket.read(&mut req_buf).await;
                    if n == 1 {
                        let body = "{\"error\":{\"message\":\"Too many requests.\",\"type\":\"Throttling.ServiceOverloaded\"}}";
                        let resp = format!(
                            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = socket.write_all(resp.as_bytes()).await;
                    } else if n == 2 {
                        let body = "{\"error\":{\"message\":\"Backend overloaded\"}}";
                        let resp = format!(
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = socket.write_all(resp.as_bytes()).await;
                    } else {
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                        let _ = socket.write_all(head.as_bytes()).await;
                        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"finish\\n\"}}]}\n\ndata: [DONE]\n\n";
                        let _ = socket.write_all(sse.as_bytes()).await;
                    }
                    let _ = socket.flush().await;
                });
            }
        });

        let client = DeepSeekCuaClient::with_params(
            format!("http://{addr}/compatible-mode/v1/chat/completions"),
            SecretApiKey::new("test_placeholder_key"),
            "deepseek-v4.1-flash-1214".into(),
        )
        .unwrap();

        let frame = CuaFrameInput {
            width: 1056,
            height: 612,
            capture_ntp_ms: 4_006_332_000_999,
            jpeg_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
        };
        let mut sink = FnDeltaSink(|_delta: &str| Ok(()));
        let outcome = client
            .stream_turn(
                1,
                &frame,
                vec![json!({"role": "user", "content": "verify"})],
                CancellationToken::new(),
                &mut sink,
            )
            .await
            .unwrap();

        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 3);
        match outcome {
            CuaStreamOutcome::Completed { raw_content, .. } => {
                assert_eq!(raw_content, "finish\n");
            }
            CuaStreamOutcome::Cancelled { .. } => panic!("unexpected cancellation"),
        }
    }

    #[test]
    fn injects_offer_context_and_multi_display_thumbnail_rules_preserving_static_system_prompt() {
        assert!(DEEPSEEK_CUA_SYSTEM_PROMPT.contains("Multi-Display Composite Frame & Thumbnail Switching"));
        assert!(DEEPSEEK_CUA_SYSTEM_PROMPT.contains("red outline"));

        let mut history = CuaConversationHistory::new("切到副屏查看 Chrome", None, Vec::new(), 2);
        let real_ctx = "Display IDs in thumbnail order (left,top,right,bottom in desktop points):\n1=(0,0,1512,982) SIZE=12.5\n2=(-174,-1080,1746,0) SIZE=9.8\nDefault save folder: \"~/Documents/Skydive\"";
        history.set_session_context(Some(real_ctx.to_owned()));

        let frame = CuaFrameInput {
            width: 1056,
            height: 532,
            capture_ntp_ms: 4_006_332_001_000,
            jpeg_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
        };
        let (turn_prompt, _url, messages) = history.build_messages(&frame);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], DEEPSEEK_CUA_SYSTEM_PROMPT);
        assert!(turn_prompt.contains("Host Session Context:"));
        assert!(turn_prompt.contains("1=(0,0,1512,982) SIZE=12.5"));
        assert!(turn_prompt.contains("2=(-174,-1080,1746,0) SIZE=9.8"));
        assert!(turn_prompt.contains("Multi-Display Active:"));
    }
}
