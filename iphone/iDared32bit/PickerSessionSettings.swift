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
    var pickerDefault: Int { tests.isEmpty ? defaultValue : 1 }
    func accepts(_ value: Int) -> Bool {
        if let choices = choices { return choices.indices.contains(value) }
        return value == 0 || value == 1
    }
}

/// Main-thread picker state. Keyed by the fixed labels in this binary so that
/// a new picker or a reordered option list cannot reset or shift selections.
/// Store only nondefault values and never retain a picker, library or icon.
final class PickerSessionSettings: ObservableObject {
    static let shared = PickerSessionSettings()
    private static let key = "iDared.picker.gameSettings.v1"
    private static let network = "Network access"
    private let defaults: UserDefaults
    @Published private(set) var overrides: [String: Int]

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        var saved = defaults.dictionary(forKey: Self.key) as? [String: Int] ?? [:]
        saved.removeValue(forKey: Self.network)
        self.overrides = saved
    }

    private func save(_ next: [String: Int]) {
        var persistent = next
        // Network access remains explicit for each process.
        persistent.removeValue(forKey: Self.network)
        if persistent.isEmpty {
            defaults.removeObject(forKey: Self.key)
        } else {
            defaults.set(persistent, forKey: Self.key)
        }
        overrides = next
    }

    func value(for option: PickerQuickOption) -> Int {
        guard let saved = overrides[option.label], option.accepts(saved) else {
            return option.pickerDefault
        }
        return saved
    }

    func set(_ option: PickerQuickOption, to value: Int) {
        guard option.accepts(value), self.value(for: option) != value else { return }
        var next = overrides
        next[option.label] = value == option.pickerDefault ? nil : value
        save(next)
    }

    func setExperiments(_ options: [PickerQuickOption], enabled: Bool) {
        var next = overrides
        for option in options where !option.tests.isEmpty {
            next[option.label] = enabled ? nil : 0
        }
        save(next)
    }

    func reset() {
        save([:])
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
