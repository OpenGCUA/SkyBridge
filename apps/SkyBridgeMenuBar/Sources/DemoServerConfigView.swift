import AppKit
import SwiftUI

// MARK: - Multi-Provider Demo Server Quick-Start Section

struct DemoServerSectionView: View {
    @ObservedObject var vm: BridgeViewModel
    let status: BridgeStatusResponse
    @ObservedObject private var l10n = AppLocalization.shared

    private var providers: [ManagedAgentProviderPreset] {
        vm.availableDemoProviders
    }

    private var activeProviderId: String {
        status.managed_local_agent_provider ?? "dashscope"
    }

    private var activePreset: ManagedAgentProviderPreset {
        providers.first(where: { $0.id == activeProviderId })
            ?? ManagedAgentProviderPreset.dashscopeFallback
    }

    private var editingPreset: ManagedAgentProviderPreset {
        providers.first(where: { $0.id == vm.selectedDemoProviderId })
            ?? activePreset
    }

    private var activeReadyToStart: Bool {
        if let ready = status.managed_local_agent_ready_to_start {
            return ready
        }
        return !activePreset.key_required || (status.managed_local_agent_key_configured ?? false)
    }

    private var trimmedKeyDraft: String {
        vm.demoApiKeyDraft.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var canStartEditingPreset: Bool {
        !editingPreset.key_required || editingPreset.key_configured || !trimmedKeyDraft.isEmpty
    }

    private var hasAnyOverrideDraft: Bool {
        !vm.demoCuaModelDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || !vm.demoVoiceModelDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || !vm.demoBaseUrlDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            headerRow

            if vm.showDemoKeyEditor {
                configEditorPanel
                    .padding(.top, 2)
                    .transition(.opacity.combined(with: .move(edge: .top)))
            }
        }
        .animation(.easeInOut(duration: 0.16), value: vm.showDemoKeyEditor)
    }

    // MARK: - Header Row

    private var headerRow: some View {
        HStack(spacing: 10) {
            ControlIconWell(
                symbol: "sparkles",
                tint: status.managed_local_agent_running ? .indigo : .secondary
            )

            VStack(alignment: .leading, spacing: 1.5) {
                HStack(spacing: 5) {
                    Text(l10n.text("Demo Server", "内置 Demo Server"))
                        .font(.subheadline)
                        .lineLimit(1)

                    Text(shortProviderLabel(for: activePreset.id))
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(.indigo)
                        .padding(.horizontal, 5)
                        .padding(.vertical, 1)
                        .background(Color.indigo.opacity(0.12), in: Capsule())

                    if !(status.managed_local_agent_voice_supported ?? activePreset.voice_supported) {
                        Text(l10n.text("Typed", "文本"))
                            .font(.system(size: 8.5, weight: .medium))
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 4.5)
                            .padding(.vertical, 1)
                            .background(Color.secondary.opacity(0.12), in: Capsule())
                    }
                }

                Text(statusSubtitle)
                    .font(status.managed_local_agent_running ? .caption2.monospaced() : .caption2)
                    .foregroundStyle(statusSubtitleColor)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }

            Spacer(minLength: 4)

            Button {
                vm.toggleDemoConfigEditor()
            } label: {
                Image(systemName: vm.showDemoKeyEditor ? "slider.horizontal.3" : (activeReadyToStart ? "slider.horizontal.3" : "key"))
                    .font(.caption)
                    .foregroundStyle(vm.showDemoKeyEditor ? .indigo : (activeReadyToStart ? .secondary : .orange))
            }
            .buttonStyle(.plain)
            .help(l10n.text("Provider & API key settings", "配置模型提供商与 API Key"))

            Toggle("", isOn: Binding(
                get: { status.managed_local_agent_running },
                set: { val in Task { await vm.toggleManagedLocalAgent(start: val) } }
            ))
            .labelsHidden()
            .toggleStyle(.switch)
            .controlSize(.small)
            .disabled(vm.isUpdatingDemoAgent)
        }
    }

    private var statusSubtitle: String {
        if status.managed_local_agent_running {
            let model = status.managed_local_agent_cua_model ?? activePreset.default_cua_model
            return l10n.text(
                "Running · \(model) · :8765",
                "运行中 · \(model) · :8765"
            )
        }
        if activeReadyToStart {
            if !activePreset.key_required {
                return l10n.text("Local endpoint ready", "本地接口就绪")
            }
            if let hint = status.managed_local_agent_key_hint, !hint.isEmpty {
                return l10n.text("Key ready (\(hint))", "已配置 Key (\(hint))")
            }
            return l10n.text("Ready to start", "配置已就绪")
        }
        return l10n.text("API key required", "需配置 API Key")
    }

    private var statusSubtitleColor: Color {
        if status.managed_local_agent_running || activeReadyToStart {
            return .secondary
        }
        return .orange
    }

    // MARK: - Compact Multi-Provider Config Editor

    private var configEditorPanel: some View {
        VStack(alignment: .leading, spacing: 8) {
            // Provider Picker + Capability Pill on one clean row
            HStack(spacing: 8) {
                Picker("", selection: Binding(
                    get: { vm.selectedDemoProviderId },
                    set: { newId in vm.selectDemoProvider(newId) }
                )) {
                    ForEach(providers) { preset in
                        Text(providerPickerTitle(for: preset))
                            .tag(preset.id)
                    }
                }
                .labelsHidden()
                .pickerStyle(.menu)
                .controlSize(.small)
                .frame(maxWidth: .infinity, alignment: .leading)

                capabilityPill(voiceSupported: editingPreset.voice_supported)
                    .fixedSize()
            }

            // API Key Input
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 5) {
                    Text(editingPreset.key_required
                         ? l10n.text("API Key", "API Key")
                         : l10n.text("API Key (Optional)", "API Key（可选）"))
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(.secondary)

                    if editingPreset.key_configured {
                        Text(l10n.text("✓ Saved", "✓ 已保存"))
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(.green)
                    }

                    Spacer(minLength: 4)

                    if let helpURLString = editingPreset.key_help_url,
                       let helpURL = URL(string: helpURLString) {
                        Button {
                            NSWorkspace.shared.open(helpURL)
                        } label: {
                            HStack(spacing: 2) {
                                Text(l10n.text("Get Key", "获取 Key"))
                                Image(systemName: "arrow.up.right")
                                    .font(.system(size: 8.5, weight: .semibold))
                            }
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(Color.accentColor)
                        }
                        .buttonStyle(.plain)
                    }
                }

                SecureField(apiKeyPlaceholder(for: editingPreset), text: $vm.demoApiKeyDraft)
                    .textFieldStyle(.roundedBorder)
                    .font(.caption.monospaced())
            }

            // Collapsible Advanced Model & Endpoint Overrides
            DisclosureGroup(isExpanded: $vm.showDemoAdvancedOptions) {
                VStack(alignment: .leading, spacing: 6) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(l10n.text("Model", "模型"))
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(.secondary)
                        TextField(editingPreset.default_cua_model, text: $vm.demoCuaModelDraft)
                            .textFieldStyle(.roundedBorder)
                            .font(.caption.monospaced())
                    }

                    if editingPreset.voice_supported {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(l10n.text("Voice Model", "语音模型"))
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(.secondary)
                            TextField(editingPreset.default_voice_model ?? "", text: $vm.demoVoiceModelDraft)
                                .textFieldStyle(.roundedBorder)
                                .font(.caption.monospaced())
                        }
                    }

                    if editingPreset.custom_base_url_supported {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(l10n.text("Base URL", "接口地址"))
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(.secondary)
                            TextField(editingPreset.default_base_url, text: $vm.demoBaseUrlDraft)
                                .textFieldStyle(.roundedBorder)
                                .font(.caption.monospaced())
                        }
                    }

                    if hasAnyOverrideDraft {
                        HStack {
                            Spacer()
                            Button(l10n.text("Reset", "恢复默认")) {
                                vm.demoCuaModelDraft = ""
                                vm.demoVoiceModelDraft = ""
                                vm.demoBaseUrlDraft = ""
                            }
                            .buttonStyle(.borderless)
                            .controlSize(.mini)
                            .font(.system(size: 10))
                        }
                    }
                }
                .padding(.top, 5)
            } label: {
                HStack(spacing: 4) {
                    Text(l10n.text("Model & Endpoint", "模型与地址"))
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(.secondary)
                    if hasAnyOverrideDraft {
                        Text(l10n.text("Custom", "已自定义"))
                            .font(.system(size: 9, weight: .semibold))
                            .foregroundStyle(.indigo)
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(Color.indigo.opacity(0.12), in: Capsule())
                    }
                }
            }

            // Action Row
            HStack(spacing: 8) {
                Button(status.managed_local_agent_running
                       ? l10n.text("Save & Restart", "保存并重启")
                       : l10n.text("Save & Start", "保存并启动")) {
                    Task { await vm.saveDemoConfig(andStart: true) }
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(vm.isUpdatingDemoAgent || !canStartEditingPreset)

                Spacer()

                if editingPreset.key_configured {
                    Button(l10n.text("Clear", "清除"), role: .destructive) {
                        Task { await vm.clearDemoApiKey(provider: editingPreset.id) }
                    }
                    .buttonStyle(.borderless)
                    .controlSize(.mini)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .disabled(vm.isUpdatingDemoAgent)
                }
            }
        }
        .padding(8)
        .background(
            Color(nsColor: .textBackgroundColor).opacity(0.45),
            in: RoundedRectangle(cornerRadius: 8, style: .continuous)
        )
    }

    // MARK: - Presentation Helpers

    private func capabilityPill(voiceSupported: Bool) -> some View {
        HStack(spacing: 3) {
            Image(systemName: voiceSupported ? "waveform" : "keyboard")
                .font(.system(size: 8.5, weight: .semibold))
            Text(voiceSupported
                 ? l10n.text("Voice + Vision", "语音 + 视觉")
                 : l10n.text("Typed", "文本"))
                .font(.system(size: 9.5, weight: .semibold))
        }
        .foregroundStyle(voiceSupported ? .teal : .secondary)
        .padding(.horizontal, 6)
        .padding(.vertical, 2.5)
        .background((voiceSupported ? Color.teal : Color.secondary).opacity(0.13), in: Capsule())
    }

    private func shortProviderLabel(for id: String) -> String {
        switch id {
        case "dashscope": return "DashScope"
        case "openai": return "OpenAI"
        case "gemini": return "Gemini"
        case "openrouter": return "OpenRouter"
        case "anthropic": return "Anthropic"
        case "deepseek": return "DeepSeek"
        case "local": return l10n.text("Local", "本地")
        default: return id.capitalized
        }
    }

    private func providerPickerTitle(for preset: ManagedAgentProviderPreset) -> String {
        let baseName: String
        switch preset.id {
        case "dashscope": baseName = "DashScope"
        case "openai": baseName = "OpenAI"
        case "gemini": baseName = "Gemini"
        case "openrouter": baseName = "OpenRouter"
        case "anthropic": baseName = "Anthropic"
        case "deepseek": baseName = "DeepSeek"
        case "local": baseName = l10n.text("Local (Ollama / vLLM)", "本地 (Ollama / vLLM)")
        default: baseName = preset.name
        }
        if preset.key_required && preset.key_configured {
            return "\(baseName) ✓"
        }
        return baseName
    }

    private func apiKeyPlaceholder(for preset: ManagedAgentProviderPreset) -> String {
        if !preset.key_required {
            return l10n.text("Optional for local", "本地模型可选")
        }
        if preset.key_configured {
            return l10n.text("Saved (leave blank to keep)", "已保存（留空沿用）")
        }
        switch preset.id {
        case "gemini": return "AIza..."
        default: return "sk-..."
        }
    }
}
