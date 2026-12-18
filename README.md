<a name="top"></a>

<div align="center">

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/skybridge-logo-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/skybridge-logo-light.svg">
    <img src="assets/skybridge-logo-dark.svg" alt="SkyBridge" height="42" align="absmiddle">
  </picture>
  &nbsp;SkyBridge
</h1>

### Bridging Every Computer-Use Agent to Skydive.

[![Download SkyBridge for macOS](https://img.shields.io/badge/DOWNLOAD-SKYBRIDGE%20FOR%20MACOS-000000?style=for-the-badge&logo=apple&logoColor=white&labelColor=555555)](https://github.com/OpenGCUA/SkyBridge/releases/latest)

[**Install**](#install) · [Demo](#demo) · [Screenshots](#screenshots) · [Architecture](#architecture) · [Custom Server](#custom-server) · [License](#license)

<br>

<img src="assets/skybridge-hero.gif" alt="SkyBridge — Switch Skydive.app between OpenAI Official and Gemini, Qwen, DeepSeek, Kimi, or Your Custom Computer-Use Agent" width="820">

</div>

<br>

**Point `Skydive.app` at any Computer-Use Agent server you run. One click back to official.**

**SkyBridge** routes `Skydive.app` to any custom `HTTP + WebRTC` agent server—local or remote, zero binary patching. It bundles a macOS menu bar switcher (`SkyBridge.app`, English / 中文), a reusable Rust protocol & server SDK, a native Trajectory Inspector (`⌘H`), and a Quick-Start reference demo server.

> [!NOTE]
> Independent MIT open-source project, not affiliated with or endorsed by OpenAI. Does not distribute or patch `Skydive.app`.

<a name="install"></a>

## ⬇️ Install

**Requirements:** macOS 14+ (Apple Silicon) with **ChatGPT** and **Skydive (`Skydive.app`)** installed.

> [!IMPORTANT]
> **Before installing or enabling SkyBridge:** make sure you have already installed both **ChatGPT** and **Skydive (`Skydive.app`)**, and completed **Skydive's initial onboarding** (signing in and granting macOS Screen Recording, Accessibility, and Microphone permissions).

[![Download SkyBridge for macOS](https://img.shields.io/badge/DOWNLOAD-SKYBRIDGE%20FOR%20MACOS-000000?style=for-the-badge&logo=apple&logoColor=white&labelColor=555555)](https://github.com/OpenGCUA/SkyBridge/releases/latest)

1. Open the downloaded `.dmg`, drag **SkyBridge.app** into `/Applications`, and launch it.
2. Click the menu bar icon → **One-Click Setup** (one-time macOS authorization installs the local CA and lease-based route watchdog scoped strictly to `Skydive.app`).
3. *(Optional)* Under **Demo Server**, click the key icon, paste your `DASHSCOPE_API_KEY`, and click **Save & Start**.
4. Flip the main power toggle **ON** (Custom) or **OFF** (Official passthrough) anytime—no repeated password prompts.

<details>
<summary><b>Build from source or run the standalone Demo Server</b></summary>

Requires [Rust](https://rustup.rs/) and Xcode Command Line Tools:

```bash
git clone https://github.com/OpenGCUA/SkyBridge.git && cd SkyBridge
./scripts/package_dmg.sh   # -> target/SkyBridge-0.1.0-arm64.dmg
```

Or run the standalone demo server on any local/remote host:

```bash
cp .env.example .env   # set DASHSCOPE_API_KEY
cargo build --release -p omni-deepseek-cascade
DASHSCOPE_API_KEY="sk-..." ./target/release/omni-deepseek-cascade \
  --host 127.0.0.1 --port 8765 --trace-dir ./logs/model_traces
```

Verify with `curl -s http://127.0.0.1:8765/healthz`, enter `http://127.0.0.1:8765` in **SkyBridge**, and toggle **ON**.

</details>

<a name="demo"></a>

## 🎬 Demo

Voice-to-GUI transit planning on Amap (`ditu.amap.com`) and structured summary synthesis in macOS **TextEdit**, driven end-to-end through `Skydive.app` + **SkyBridge**:

[![Skydive.app bridged via SkyBridge driving Chrome (Amap) and macOS TextEdit.](assets/demo-amap-transit.jpg)](assets/demo-amap-transit.mp4)

[▶ Watch full demo (0:49)](assets/demo-amap-transit.mp4)

<a name="screenshots"></a>

## 🖼️ Menu Bar App & Trajectory Inspector

One-click Custom ↔ Official switching, preset management, built-in demo server controls, and frame-accurate trajectory replay (`⌘H`):

<table>
<tr>
<td align="center" width="50%">
<b>Custom Agent Server (ON)</b><br><br>
<img src="assets/screenshot-menubar-custom.png" alt="SkyBridge Menu Bar App — Custom Mode ON" width="340">
</td>
<td align="center" width="50%">
<b>Official Direct Passthrough (OFF)</b><br><br>
<img src="assets/screenshot-menubar-official.png" alt="SkyBridge Menu Bar App — Official Mode OFF" width="340">
</td>
</tr>
</table>

![SkyBridge Trajectory Inspector — frame-accurate action overlay, multimodal timeline, and per-step latency metrics.](assets/screenshot-trajectory-inspector.png)

<a name="architecture"></a>

## 🏗️ Architecture

![SkyBridge Architecture](assets/architecture.svg)

| Layer | Path | Role |
| --- | --- | --- |
| **Menu Bar App** | [`apps/SkyBridgeMenuBar/`](apps/SkyBridgeMenuBar/) | SwiftUI switcher (EN / 中文), Quick-Start key config, and Trajectory Inspector (`⌘H`). |
| **Local Bridge** | [`crates/sky-bridge/`](crates/sky-bridge/) | Per-app Split-TLS (`:8443`) & `SOCKS5` (`:1086`), lease-based route watchdog, SQLite vault isolation, and `CoreAudio` playout. |
| **Protocol Layer** | [`crates/sky-bridge-protocol/`](crates/sky-bridge-protocol/) | Native `HTTP + WebRTC` signaling, H.264/Opus media pipeline, and streaming `og` action compiler. |
| **Server Kit** | [`crates/sky-bridge-server-kit/`](crates/sky-bridge-server-kit/) | `AgentSessionContext`, adaptive frame settle gating, turn preemption, and v2 MP4/M4A trace API. |
| **Demo Server** | [`agents/omni-deepseek-cascade/`](agents/omni-deepseek-cascade/) | Reference cascade agent (`Qwen3.8-Omni` voice + `DeepSeek-V4.1-Flash` visual CUA). |

<a name="custom-server"></a>

## 🔌 Plug In Your Own Agent Server

1. Implement `sky_bridge_protocol::SkyBridgeAgentBackend` (per-session `SkyBridgeSessionHandler`).
2. Wrap sessions with `sky_bridge_server_kit::AgentSessionContext` for settle-gated frames and barge-in preemption.
3. Mount `sky_bridge_protocol::axum_router` + `sky_bridge_server_kit::build_trace_api_router` so `⌘H` replays your trajectories automatically.

Reference implementation: [`agents/omni-deepseek-cascade/src/`](agents/omni-deepseek-cascade/src/).

## 🛡️ Safety & Cleanup

- **Zero stale routes**: Route Watchdog restores `/etc/hosts` and `pf` automatically on switch-off, quit, or crash.
- **Credential hygiene**: Local API keys use `0600` permissions and are redacted from recorded traces.
- **Clean uninstall**: Click `⋯ → Full Uninstall (Remove Local CA)…` in the menu bar, then trash `SkyBridge.app`.

<a name="license"></a>

## ⚖️ License

[MIT License](LICENSE) · PRs welcome (run `cargo test --workspace` before opening a PR).

<div align="center">
<br>
<sub>SkyBridge Contributors · <a href="#top">Back to top ↑</a></sub>
</div>
