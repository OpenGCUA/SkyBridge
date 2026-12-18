import Foundation
import SwiftUI

enum AppLanguage: String, CaseIterable, Identifiable {
    case en = "en"
    case zhHans = "zh-Hans"

    var id: String { rawValue }

    var displayName: String {
        switch self {
        case .en: return "English"
        case .zhHans: return "简体中文"
        }
    }

    var shortCode: String {
        switch self {
        case .en: return "EN"
        case .zhHans: return "中文"
        }
    }

    static func resolveInitial() -> AppLanguage {
        if let env = ProcessInfo.processInfo.environment["SKY_BRIDGE_LANG"]?.lowercased() {
            if env.hasPrefix("en") { return .en }
            if env.hasPrefix("zh") { return .zhHans }
        }
        if let saved = UserDefaults.standard.string(forKey: "SkyBridgeAppLanguage"),
           let parsed = AppLanguage(rawValue: saved) {
            return parsed
        }
        if let preferred = Locale.preferredLanguages.first?.lowercased(),
           preferred.hasPrefix("zh") {
            return .zhHans
        }
        return .en
    }
}

final class AppLocalization: ObservableObject {
    static let shared = AppLocalization()

    @Published var language: AppLanguage {
        didSet {
            UserDefaults.standard.set(language.rawValue, forKey: "SkyBridgeAppLanguage")
            objectWillChange.send()
        }
    }

    private init() {
        self.language = AppLanguage.resolveInitial()
    }

    var isChinese: Bool {
        language == .zhHans
    }

    func text(_ en: String, _ zh: String) -> String {
        isChinese ? zh : en
    }

    func toggle() {
        language = isChinese ? .en : .zhHans
    }
}

/// Concise bilingual helper — automatically reflects `AppLocalization.shared.language`.
func L(_ en: String, _ zh: String) -> String {
    AppLocalization.shared.text(en, zh)
}
