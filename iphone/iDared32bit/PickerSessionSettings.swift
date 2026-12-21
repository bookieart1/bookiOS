/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

import Combine
import Foundation

/// A choice (`choices` set) or a switch. Values are a choice's index, or
/// 1 for a switch that's on.
struct PickerQuickOption: Decodable {
    let label: String
    let footer: String
    let choices: [String]?
    let defaultValue: Int
    struct Comparison: Decodable {
        let identifier: String
        let name: String
        let action: String
    }
    let tests: [Comparison]
}

/// Main-thread picker state. Keyed by the fixed labels in this binary so that
/// a new picker or a reordered option list cannot reset or shift selections.
/// Store only nondefault values and never retain a picker, library or icon.
final class PickerSessionSettings: ObservableObject {
    static let shared = PickerSessionSettings(defaults: .standard)
    private static let savedKey = "iDared.enabledExperiments.v1"
    private let defaults: UserDefaults?
    private var experimentLabels: Set<String> = []
    private var restored = false

    init(defaults: UserDefaults? = nil) {
        self.defaults = defaults
    }

    // Whitelist the current binary's experimental switches. A stale label
    // must never change a regular setting or enable network access.
    func restoreExperiments(_ options: [PickerQuickOption]) {
        guard !restored, !options.isEmpty else { return }
        restored = true
        experimentLabels = Set(options.filter {
            !$0.tests.isEmpty && $0.choices == nil && $0.defaultValue == 0
        }.map(\.label))
        let saved = defaults?.stringArray(forKey: Self.savedKey) ?? []
        var next = overrides
        for label in saved where experimentLabels.contains(label) {
            next[label] = 1
        }
        if next != overrides { overrides = next }
    }

    private func saveExperiments() {
        guard restored else { return }
        let enabled = experimentLabels.filter { overrides[$0] == 1 }
        if enabled.isEmpty {
            defaults?.removeObject(forKey: Self.savedKey)
        } else {
            defaults?.set(enabled.sorted(), forKey: Self.savedKey)
        }
    }
    @Published private(set) var overrides: [String: Int] = [:]

    func value(for option: PickerQuickOption) -> Int {
        overrides[option.label] ?? option.defaultValue
    }

    func set(_ option: PickerQuickOption, to value: Int) {
        guard self.value(for: option) != value else { return }
        overrides[option.label] = value == option.defaultValue ? nil : value
        if !option.tests.isEmpty { saveExperiments() }
    }

    func setExperiments(_ options: [PickerQuickOption], enabled: Bool) {
        var next = overrides
        for option in options where !option.tests.isEmpty {
            next[option.label] = enabled ? 1 : nil
        }
        overrides = next
        saveExperiments()
    }

    func reset() {
        overrides = [:]
        defaults?.removeObject(forKey: Self.savedKey)
    }

    func launchValues(_ options: [PickerQuickOption], identifier: String) -> [Int] {
        let game = identifier.lowercased()
        return options.map { option in
            if option.tests.isEmpty { return value(for: option) }
            guard option.tests.contains(where: { $0.identifier.lowercased() == game }) else { return 0 }
            return value(for: option)
        }
    }
}
