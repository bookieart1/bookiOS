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
    static let shared = PickerSessionSettings()
    @Published private(set) var overrides: [String: Int] = [:]

    func value(for option: PickerQuickOption) -> Int {
        overrides[option.label] ?? option.defaultValue
    }

    func set(_ option: PickerQuickOption, to value: Int) {
        guard self.value(for: option) != value else { return }
        overrides[option.label] = value == option.defaultValue ? nil : value
    }

    func setExperiments(_ options: [PickerQuickOption], enabled: Bool) {
        var next = overrides
        for option in options where !option.tests.isEmpty {
            next[option.label] = enabled ? 1 : nil
        }
        overrides = next
    }

    func reset() {
        overrides = [:]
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
