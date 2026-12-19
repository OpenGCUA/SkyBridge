import AppKit
import SwiftUI

// MARK: - Multi-Provider Demo Server Tab Body (Inside Unified Agent Server Card)

struct DemoServerTabView: View {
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

    private var trimmedKeyDraft: String {
        vm.demoApiKeyDraft.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var canStartEditingPreset: Bool {
        editingPreset.isOfflineFake || !editingPreset.key_required || editingPreset.key_configured || !trimmedKeyDraft.isEmpty
    }

    private var normalizedVoiceLaneDraft: String {
        DemoVoiceLane.normalized(vm.demoVoiceProviderDraft)
    }

    private var effectiveRealtimeVoicePreset: ManagedAgentProviderPreset? {
        vm.effectiveRealtimeVoicePreset(for: editingPreset.id, voiceLane: normalizedVoiceLaneDraft)
    }

    private var hasAnyOverrideDraft: Bool {
        let hasVoiceOverride = !editingPreset.isOfflineFake && (
            normalizedVoiceLaneDraft != DemoVoiceLane.auto.rawValue
                || !vm.demoSttUrlDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        )
        return !vm.demoCuaModelDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || !vm.demoVoiceModelDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || !vm.demoBaseUrlDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || hasVoiceOverride
    }

    private var hasUnsavedChanges: Bool {
        if !editingPreset.isOfflineFake && !trimmedKeyDraft.isEmpty {
            return true
        }
        if vm.selectedDemoProviderId != activeProviderId {
            return true
        }
        let savedCua = status.managed_local_agent_cua_model ?? ""
        let expectedCua = (savedCua == editingPreset.default_cua_model) ? "" : savedCua
        if vm.demoCuaModelDraft.trimmingCharacters(in: .whitespacesAndNewlines) != expectedCua {
            return true
        }
        if !editingPreset.isOfflineFake {
            let savedVoiceProvider = DemoVoiceLane.normalized(status.managed_local_agent_voice_provider)
            if normalizedVoiceLaneDraft != savedVoiceProvider {
                return true
            }
            let savedStt = (status.managed_local_agent_stt_url ?? "")
                .trimmingCharacters(in: .whitespacesAndNewlines)
            if vm.demoSttUrlDraft.trimmingCharacters(in: .whitespacesAndNewlines) != savedStt {
                return true
            }
        }
        if let voicePreset = effectiveRealtimeVoicePreset {
            let savedVoice = status.managed_local_agent_voice_model ?? ""
            let expectedVoice = (savedVoice == (voicePreset.default_voice_model ?? "")) ? "" : savedVoice
            if vm.demoVoiceModelDraft.trimmingCharacters(in: .whitespacesAndNewlines) != expectedVoice {
                return true
            }
        }
        if editingPreset.custom_base_url_supported {
            let savedBase = status.managed_local_agent_base_url ?? ""
            let expectedBase = (savedBase == editingPreset.default_base_url) ? "" : savedBase
            if vm.demoBaseUrlDraft.trimmingCharacters(in: .whitespacesAndNewlines) != expectedBase {
                return true
            }
        }
        return false
    }

    private var primaryActionTitle: String {
        if status.managed_local_agent_running {
            return l10n.text("Save & Restart", "保存并重启")
        }
        if hasUnsavedChanges {
            return l10n.text("Save & Start", "保存并启动")
        }
        return l10n.text("Start", "启动")
    }

    private var quickPickModels: [DiscoveredModelInfo] {
        if let discovered = vm.discoveredModelsByProvider[editingPreset.id], !discovered.isEmpty {
            return discovered
        }
        return editingPreset.fallbackCuratedModels.map { slug in
            DiscoveredModelInfo(
                id: slug,
                name: slug,
                supports_vision: true,
                context_length: nil,
                recommended: slug == editingPreset.default_cua_model
            )
        }
    }

    private var activeCuaModelSlug: String {
        let trimmed = vm.demoCuaModelDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? editingPreset.default_cua_model : trimmed
    }

    private var isSttUrlOptionalForEditingPreset: Bool {
        editingPreset.supportsStt
            || editingPreset.id == "deepseek"
            || editingPreset.id == "openai"
            || editingPreset.id == "gemini"
    }

    var body: some View {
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

                capabilityPill(effectiveCapabilityBadge)
                    .fixedSize()
            }

            // API Key Input (hidden for keyless Offline Demo / Fake)
            if !editingPreset.isOfflineFake {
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
                        .onSubmit {
                            guard canStartEditingPreset, !vm.isUpdatingDemoAgent else { return }
                            Task { await vm.saveDemoConfig(andStart: true) }
                        }
                }
            }

            // Collapsible Advanced Model & Endpoint Overrides
            DisclosureGroup(isExpanded: $vm.showDemoAdvancedOptions) {
                VStack(alignment: .leading, spacing: 6) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(l10n.text("Model", "模型"))
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(.secondary)
                        HStack(spacing: 4) {
                            TextField(editingPreset.default_cua_model, text: $vm.demoCuaModelDraft)
                                .textFieldStyle(.roundedBorder)
                                .font(.caption.monospaced())

                            if !quickPickModels.isEmpty || !editingPreset.isOfflineFake {
                                modelQuickPickMenu
                            }
                        }
                    }

                    if !editingPreset.isOfflineFake {
                        HStack(spacing: 6) {
                            Text(l10n.text("Voice", "语音通道"))
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(.secondary)
                            Spacer(minLength: 4)
                            Picker("", selection: $vm.demoVoiceProviderDraft) {
                                ForEach(DemoVoiceLane.allCases) { lane in
                                    Text(voiceLaneTitle(for: lane))
                                        .tag(lane.rawValue)
                                }
                            }
                            .labelsHidden()
                            .pickerStyle(.menu)
                            .controlSize(.mini)
                            .fixedSize()
                        }

                        if normalizedVoiceLaneDraft == DemoVoiceLane.stt.rawValue {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(isSttUrlOptionalForEditingPreset
                                     ? l10n.text("STT URL (Optional)", "STT 地址（可选）")
                                     : l10n.text("STT URL", "STT 地址"))
                                    .font(.system(size: 10, weight: .medium))
                                    .foregroundStyle(.secondary)
                                TextField("http://127.0.0.1:8178/v1/audio/transcriptions", text: $vm.demoSttUrlDraft)
                                    .textFieldStyle(.roundedBorder)
                                    .font(.caption.monospaced())
                            }
                        }
                    }

                    if let voicePreset = effectiveRealtimeVoicePreset {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(l10n.text("Voice Model", "语音模型"))
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(.secondary)
                            TextField(voicePreset.default_voice_model ?? "", text: $vm.demoVoiceModelDraft)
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
                                .onSubmit {
                                    vm.fetchDiscoveredModels(for: editingPreset.id, force: true)
                                }
                        }
                    }

                    if hasAnyOverrideDraft {
                        HStack {
                            Spacer()
                            Button(l10n.text("Reset", "恢复默认")) {
                                vm.demoCuaModelDraft = ""
                                vm.demoVoiceModelDraft = ""
                                vm.demoBaseUrlDraft = ""
                                vm.demoVoiceProviderDraft = DemoVoiceLane.auto.rawValue
                                vm.demoSttUrlDraft = ""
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

            // Action Row: Primary CTA + Stop (when running) + subtle Clear (when key saved)
            HStack(spacing: 8) {
                Button {
                    Task { await vm.saveDemoConfig(andStart: true) }
                } label: {
                    HStack(spacing: 5) {
                        if vm.isUpdatingDemoAgent {
                            ProgressView()
                                .controlSize(.mini)
                        }
                        Text(primaryActionTitle)
                    }
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(vm.isUpdatingDemoAgent || !canStartEditingPreset)

                if status.managed_local_agent_running {
                    Button(l10n.text("Stop", "停止")) {
                        Task { await vm.toggleManagedLocalAgent(start: false) }
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(vm.isUpdatingDemoAgent)
                }

                Spacer()

                if !editingPreset.isOfflineFake && editingPreset.key_configured {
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
        .onAppear {
            if vm.showDemoAdvancedOptions {
                vm.fetchDiscoveredModelsIfNeeded(for: vm.selectedDemoProviderId)
            }
        }
        .onChange(of: vm.showDemoAdvancedOptions) { _, isExpanded in
            if isExpanded {
                vm.fetchDiscoveredModelsIfNeeded(for: vm.selectedDemoProviderId)
            }
        }
        .onChange(of: vm.selectedDemoProviderId) { _, newProviderId in
            if vm.showDemoAdvancedOptions {
                vm.fetchDiscoveredModelsIfNeeded(for: newProviderId)
            }
        }
    }

    // MARK: - Subviews & Presentation Helpers

    private var modelQuickPickMenu: some View {
        Menu {
            ForEach(quickPickModels) { model in
                Button {
                    vm.demoCuaModelDraft = (model.id == editingPreset.default_cua_model) ? "" : model.id
                } label: {
                    let title = modelMenuLabel(for: model)
                    if model.id == activeCuaModelSlug {
                        Label(title, systemImage: "checkmark")
                    } else {
                        Text(title)
                    }
                }
            }

            if !editingPreset.isOfflineFake {
                Divider()
                Button {
                    vm.fetchDiscoveredModels(for: editingPreset.id, force: true)
                } label: {
                    Label(l10n.text("Refresh Models", "刷新模型列表"), systemImage: "arrow.clockwise")
                }
            }
        } label: {
            Group {
                if vm.isLoadingDiscoveredModels {
                    ProgressView()
                        .controlSize(.mini)
                } else {
                    Image(systemName: "chevron.down.circle")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(.secondary)
                }
            }
            .frame(width: 18, height: 18)
            .contentShape(Rectangle())
        }
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        .help(l10n.text("Pick a vision model", "快速选择视觉模型"))
    }

    private func modelMenuLabel(for model: DiscoveredModelInfo) -> String {
        if model.id == editingPreset.default_cua_model {
            return "\(model.id)\(l10n.text(" (Default)", "（默认）"))"
        }
        if model.recommended {
            return "\(model.id) ★"
        }
        return model.id
    }

    private enum DemoCapabilityBadge {
        case voiceVision
        case sttVision
        case offline
        case typed

        var icon: String {
            switch self {
            case .voiceVision: return "waveform"
            case .sttVision: return "mic"
            case .offline: return "wifi.slash"
            case .typed: return "keyboard"
            }
        }

        var color: Color {
            switch self {
            case .voiceVision: return .teal
            case .sttVision: return .indigo
            case .offline: return .secondary
            case .typed: return .secondary
            }
        }

        func title(_ l10n: AppLocalization) -> String {
            switch self {
            case .voiceVision: return l10n.text("Voice + Vision", "语音 + 视觉")
            case .sttVision: return l10n.text("STT + Vision", "STT + 视觉")
            case .offline: return l10n.text("Offline", "离线")
            case .typed: return l10n.text("Typed", "文本")
            }
        }
    }

    private var effectiveCapabilityBadge: DemoCapabilityBadge {
        if editingPreset.isOfflineFake {
            return .offline
        }
        switch normalizedVoiceLaneDraft {
        case DemoVoiceLane.openai.rawValue,
             DemoVoiceLane.gemini.rawValue,
             DemoVoiceLane.dashscope.rawValue:
            return .voiceVision
        case DemoVoiceLane.stt.rawValue:
            return .sttVision
        case DemoVoiceLane.none.rawValue:
            return .typed
        default:
            if editingPreset.supportsRealtimeVoice {
                return .voiceVision
            }
            if editingPreset.supportsStt {
                return .sttVision
            }
            return .typed
        }
    }

    private func capabilityPill(_ badge: DemoCapabilityBadge) -> some View {
        HStack(spacing: 3) {
            Image(systemName: badge.icon)
                .font(.system(size: 8.5, weight: .semibold))
            Text(badge.title(l10n))
                .font(.system(size: 9.5, weight: .semibold))
        }
        .foregroundStyle(badge.color)
        .padding(.horizontal, 6)
        .padding(.vertical, 2.5)
        .background(badge.color.opacity(0.13), in: Capsule())
    }

    private func voiceLaneTitle(for lane: DemoVoiceLane) -> String {
        switch lane {
        case .auto:
            return l10n.text("Auto", "自动")
        case .openai:
            let configured = providers.first(where: { $0.id == "openai" })?.key_configured == true
            return configured ? "OpenAI ✓" : "OpenAI"
        case .gemini:
            let configured = providers.first(where: { $0.id == "gemini" })?.key_configured == true
            return configured ? "Gemini ✓" : "Gemini"
        case .dashscope:
            let configured = providers.first(where: { $0.id == "dashscope" })?.key_configured == true
            return configured ? "DashScope ✓" : "DashScope"
        case .stt:
            return "STT"
        case .none:
            return l10n.text("Off", "关闭")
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
        case "fake": baseName = l10n.text("Offline Demo (Fake)", "离线演示 (Fake)")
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
