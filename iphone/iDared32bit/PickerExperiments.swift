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

/// Only the selected labels survive picker recreation. Labels come from the
/// fixed quick-option table in this binary. Never retain a picker or its icons.
final class PickerExperiments: ObservableObject {
    static let shared = PickerExperiments()
    @Published private(set) var enabled = Set<String>()

    static func labels(in options: [PickerQuickOption]) -> [String] {
        options.filter { !$0.tests.isEmpty }.map(\.label)
    }

    func set(_ label: String, enabled value: Bool) {
        if value { enabled.insert(label) } else { enabled.remove(label) }
    }

    func setAll(_ labels: [String], enabled value: Bool) {
        enabled = value ? Set(labels) : []
    }

    func launchValues(_ options: [PickerQuickOption], ordinary: [Int], identifier: String) -> [Int] {
        let game = identifier.lowercased()
        return options.enumerated().map { i, option in
            if option.tests.isEmpty { return ordinary[i] }
            guard enabled.contains(option.label) else { return 0 }
            return option.tests.contains { $0.identifier.lowercased() == game } ? 1 : 0
        }
    }
}
