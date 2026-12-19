import AppKit
import SwiftUI

// MARK: - Dedicated First-Run Onboarding View

struct OnboardingView: View {
    @ObservedObject var vm: BridgeViewModel
    @ObservedObject private var l10n = AppLocalization.shared

    private var step1ReadyBinding: Binding<Bool> {
        Binding(
            get: { vm.chatGPTSignedInChecked && vm.skydivePermissionsChecked },
            set: { newValue in
                vm.chatGPTSignedInChecked = newValue
                vm.skydivePermissionsChecked = newValue
            }
        )
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            headerSection

            step1Card

            step2Card

            if let msg = vm.bannerMessage {
                Label(msg, systemImage: "exclamationmark.circle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 2)
            }

            primaryCTAButton

            footerBar
        }
        .padding(14)
        .frame(width: 368)
        .onAppear {
            vm.refreshInstalledApps()
            Task { await vm.refreshStatus() }
        }
    }

    // MARK: - Header

    private var headerSection: some View {
        HStack(spacing: 10) {
            ZStack {
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(
                        LinearGradient(
                            colors: [Color.accentColor, Color.indigo],
                            startPoint: .topLeading,
                            endPoint: .bottomTrailing
                        )
                    )
                    .frame(width: 32, height: 32)
                    .shadow(color: Color.accentColor.opacity(0.24), radius: 4, y: 1.5)

                Image(systemName: "point.3.filled.connected.trianglepath.dotted")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(.white)
            }

            Text(l10n.text("Welcome to SkyBridge", "欢迎使用 SkyBridge"))
                .font(.headline)
                .lineLimit(1)

            Spacer(minLength: 4)

            if vm.onboardingCompleted && vm.showOnboardingManually {
                Button {
                    withAnimation(.easeInOut(duration: 0.2)) {
                        vm.dismissManualOnboarding()
                    }
                } label: {
                    Text(l10n.text("Done", "返回"))
                        .font(.caption2.weight(.medium))
                }
                .buttonStyle(.bordered)
                .controlSize(.mini)
            }

            Button {
                l10n.toggle()
            } label: {
                HStack(spacing: 3) {
                    Image(systemName: "globe")
                        .font(.system(size: 10, weight: .medium))
                    Text(l10n.language.shortCode)
                        .font(.caption2.weight(.semibold))
                }
                .foregroundStyle(.secondary)
                .padding(.horizontal, 7)
                .padding(.vertical, 3)
                .background(.quaternary.opacity(0.65), in: Capsule())
            }
            .buttonStyle(.plain)
            .help(l10n.text("Switch language (English / 简体中文)", "切换语言（简体中文 / English）"))
        }
    }

    // MARK: - Step 1: Skydive Ready

    private var step1Card: some View {
        MenuControlCard {
            VStack(alignment: .leading, spacing: 9) {
                HStack(spacing: 8) {
                    OnboardingStepBadge(number: 1, isComplete: vm.isStep1Complete)

                    Text(l10n.text("Skydive Ready", "Skydive 就绪"))
                        .font(.subheadline.weight(.semibold))

                    Spacer()
                }

                VStack(spacing: 6) {
                    appDetectionRow(
                        name: "ChatGPT",
                        installed: vm.chatGPTInstalled,
                        missingStatusText: l10n.text("Install", "未安装"),
                        openButtonTitle: l10n.text("Open", "打开"),
                        missingButtonTitle: l10n.text("Install", "下载"),
                        action: {
                            vm.openChatGPTAppOrDownload()
                        }
                    )

                    appDetectionRow(
                        name: "Skydive",
                        installed: vm.skydiveInstalled,
                        missingStatusText: l10n.text("Missing", "未安装"),
                        openButtonTitle: l10n.text("Open", "打开"),
                        missingButtonTitle: l10n.text("Open", "打开"),
                        action: {
                            if vm.skydiveInstalled {
                                Task { await vm.openSkydiveApp() }
                            } else {
                                vm.openChatGPTAppOrDownload()
                            }
                        }
                    )
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
                .background(
                    Color(nsColor: .textBackgroundColor).opacity(0.45),
                    in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                )

                VStack(alignment: .leading, spacing: 4) {
                    OnboardingCheckboxRow(
                        isChecked: step1ReadyBinding,
                        title: l10n.text(
                            "ChatGPT signed in & Skydive permissions granted",
                            "已登录 ChatGPT 并授予 Skydive 权限"
                        )
                    )

                    HStack {
                        Spacer().frame(width: 22)
                        Button {
                            vm.openPrivacySecuritySettings()
                        } label: {
                            HStack(spacing: 2) {
                                Text(l10n.text("Privacy Settings", "隐私设置"))
                                Image(systemName: "arrow.up.right")
                                    .font(.system(size: 8.5, weight: .semibold))
                            }
                            .font(.caption2.weight(.medium))
                            .foregroundStyle(Color.accentColor)
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
        }
    }

    private func appDetectionRow(
        name: String,
        installed: Bool,
        missingStatusText: String,
        openButtonTitle: String,
        missingButtonTitle: String,
        action: @escaping () -> Void
    ) -> some View {
        HStack(spacing: 7) {
            Image(systemName: installed ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                .symbolRenderingMode(.hierarchical)
                .font(.caption)
                .foregroundStyle(installed ? .green : .orange)

            Text(name)
                .font(.caption.weight(.medium))
                .foregroundStyle(.primary)

            if !installed {
                Text(missingStatusText)
                    .font(.caption2.weight(.medium))
                    .foregroundStyle(.orange)
            }

            Spacer(minLength: 4)

            Button(installed ? openButtonTitle : missingButtonTitle) {
                action()
            }
            .buttonStyle(.bordered)
            .controlSize(.mini)
        }
    }

    // MARK: - Step 2: System Auth

    private var step2Card: some View {
        let upgradeNeeded = (vm.status?.watchdog_update_required == true)
        let caTrusted = vm.isLocalCATrusted
        let watchdogReady = vm.isRouteWatchdogReady
        let isLoading = !vm.bridgeOnline || vm.isRunningBootstrap

        return MenuControlCard {
            VStack(alignment: .leading, spacing: 9) {
                HStack(spacing: 8) {
                    OnboardingStepBadge(number: 2, isComplete: vm.isStep2Complete)

                    Text(l10n.text("System Auth", "系统授权"))
                        .font(.subheadline.weight(.semibold))

                    Spacer()

                    if vm.isStep2Complete {
                        HStack(spacing: 3) {
                            Image(systemName: "checkmark.circle.fill")
                                .font(.caption2)
                            Text(l10n.text("Ready", "已就绪"))
                                .font(.caption.weight(.semibold))
                        }
                        .foregroundStyle(.green)
                    }
                }

                HStack(spacing: 8) {
                    inlineStatusChip(
                        title: l10n.text("Root CA", "根证书"),
                        isReady: caTrusted,
                        isLoading: isLoading
                    )

                    Text("·")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary.opacity(0.55))

                    inlineStatusChip(
                        title: l10n.text("Route Watchdog", "路由守护"),
                        isReady: watchdogReady,
                        isLoading: isLoading
                    )

                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
                .background(
                    Color(nsColor: .textBackgroundColor).opacity(0.45),
                    in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                )

                if !vm.bridgeOnline {
                    Button {
                        vm.launchLocalBridgeDaemon()
                    } label: {
                        Label(
                            l10n.text("Start Bridge Daemon", "启动 Bridge 守护进程"),
                            systemImage: "bolt.fill"
                        )
                        .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.regular)
                } else if !vm.isStep2Complete {
                    Button {
                        vm.runPrivilegedRouteScript(action: upgradeNeeded ? "upgrade-watchdog" : "bootstrap")
                    } label: {
                        HStack(spacing: 6) {
                            if vm.isRunningBootstrap {
                                ProgressView()
                                    .controlSize(.small)
                            } else {
                                Image(systemName: "wand.and.stars")
                            }
                            if upgradeNeeded {
                                Text(vm.isRunningBootstrap
                                     ? l10n.text("Updating…", "正在更新…")
                                     : l10n.text("Update Watchdog…", "更新路由守护…"))
                            } else {
                                Text(vm.isRunningBootstrap
                                     ? l10n.text("Authorizing…", "正在授权…")
                                     : l10n.text("One-Click Setup…", "一键授权…"))
                            }
                        }
                        .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.regular)
                    .disabled(vm.isRunningBootstrap)
                }
            }
        }
    }

    private func inlineStatusChip(
        title: String,
        isReady: Bool,
        isLoading: Bool
    ) -> some View {
        HStack(spacing: 5) {
            if isReady {
                Image(systemName: "checkmark.circle.fill")
                    .symbolRenderingMode(.hierarchical)
                    .font(.caption)
                    .foregroundStyle(.green)
            } else if isLoading {
                ProgressView()
                    .controlSize(.mini)
                    .frame(width: 12, height: 12)
            } else {
                Image(systemName: "circle")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }

            Text(title)
                .font(.caption.weight(.medium))
                .foregroundStyle(isReady ? .primary : .secondary)
        }
    }

    // MARK: - Primary CTA

    private var primaryCTAButton: some View {
        Button {
            withAnimation(.easeInOut(duration: 0.22)) {
                vm.completeOnboarding()
            }
        } label: {
            HStack(spacing: 5) {
                Text(l10n.text("Continue", "进入 SkyBridge"))
                    .font(.subheadline.weight(.semibold))
                Image(systemName: "arrow.right")
                    .font(.caption.weight(.bold))
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 2)
        }
        .buttonStyle(.borderedProminent)
        .controlSize(.large)
        .disabled(!vm.canCompleteOnboarding)
    }

    // MARK: - Minimal Footer

    private var footerBar: some View {
        HStack(spacing: 8) {
            Spacer()

            Button {
                vm.refreshInstalledApps()
                Task { await vm.refreshStatus() }
            } label: {
                Text(l10n.text("Re-check", "重新检测"))
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)

            Text("·")
                .font(.caption2)
                .foregroundStyle(.tertiary)

            Button(role: .destructive) {
                vm.stopOwnedBridgeDaemon()
                NSApplication.shared.terminate(nil)
            } label: {
                Text(l10n.text("Quit", "退出"))
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)

            Spacer()
        }
    }
}

// MARK: - Onboarding Subcomponents

private struct OnboardingStepBadge: View {
    let number: Int
    let isComplete: Bool

    var body: some View {
        ZStack {
            Circle()
                .fill(isComplete ? Color.green : Color.accentColor)

            if isComplete {
                Image(systemName: "checkmark")
                    .font(.system(size: 10, weight: .bold))
                    .foregroundStyle(.white)
            } else {
                Text("\(number)")
                    .font(.system(size: 11, weight: .bold, design: .rounded))
                    .foregroundStyle(.white)
            }
        }
        .frame(width: 20, height: 20)
        .fixedSize()
    }
}

private struct OnboardingCheckboxRow: View {
    @Binding var isChecked: Bool
    let title: String

    var body: some View {
        Button {
            withAnimation(.easeInOut(duration: 0.14)) {
                isChecked.toggle()
            }
        } label: {
            HStack(alignment: .center, spacing: 7) {
                Image(systemName: isChecked ? "checkmark.square.fill" : "square")
                    .symbolRenderingMode(.hierarchical)
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(isChecked ? Color.accentColor : Color.secondary)

                Text(title)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.primary)
                    .fixedSize(horizontal: false, vertical: true)

                Spacer(minLength: 0)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}
