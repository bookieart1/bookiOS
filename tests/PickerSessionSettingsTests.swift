/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
import Foundation

@main
struct PickerSessionSettingsTests {
    static func main() throws {
        // Decode the same shape as the production picker, including an
        // ordinary switch and a choice that must not be affected by bulk edits.
        let data = Data("""
        [
          {"label":"Network","footer":"","choices":null,"defaultValue":0,"tests":[]},
          {"label":"Height","footer":"","choices":null,"defaultValue":0,
           "tests":[{"name":"A","identifier":"a","action":"open"}]},
          {"label":"Scale","footer":"","choices":["1","2","3"],"defaultValue":0,"tests":[]},
          {"label":"Position","footer":"","choices":null,"defaultValue":0,
           "tests":[{"name":"A","identifier":"a","action":"open"},{"name":"B","identifier":"b","action":"open"}]}
        ]
        """.utf8)
        let options = try JSONDecoder().decode([PickerQuickOption].self, from: data)
        let suite = "PickerTests." + UUID().uuidString
        let store = UserDefaults(suiteName: suite)!
        defer { store.removePersistentDomain(forName: suite) }
        func reopened() -> PickerSessionSettings {
            let result = PickerSessionSettings(defaults: store)
            result.restoreExperiments(options)
            return result
        }
        let first = reopened()
        first.set(options[0], to: 1)
        first.set(options[2], to: 2)
        first.setExperiments(options, enabled: true)
        let second = reopened()
        precondition(second.launchValues(options, identifier: "a") == [0, 1, 0, 1])
        precondition(second.launchValues(options, identifier: "other") == [0, 0, 0, 0])
        second.set(options[1], to: 0)
        precondition(reopened().launchValues(options, identifier: "a") == [0, 0, 0, 1])
        second.setExperiments(options, enabled: false)
        precondition(reopened().overrides.isEmpty)
        second.setExperiments(options, enabled: true)
        second.reset()
        precondition(reopened().overrides.isEmpty)
        store.set(["Network", "Scale", "retired", "Height"], forKey: "iDared.enabledExperiments.v1")
        precondition(reopened().launchValues(options, identifier: "a") == [0, 1, 0, 0])
        let session = PickerSessionSettings()
        precondition(session.overrides.isEmpty)
        func launch(_ game: String) -> [Int] {
            session.launchValues(options, identifier: game)
        }
        precondition(launch("a") == [0, 0, 0, 0])
        session.set(options[2], to: 2)
        session.set(options[1], to: 1)
        session.set(options[3], to: 1)
        precondition(launch("A") == [0, 1, 2, 1])
        precondition(launch("other") == [0, 0, 2, 0])
        precondition(launch("b") == [0, 0, 2, 1])
        precondition(launch("a") == [0, 1, 2, 1])
        session.set(options[3], to: 0)
        precondition(launch("a") == [0, 1, 2, 0])
        session.setExperiments(options, enabled: true)
        precondition(launch("a") == [0, 1, 2, 1])
        session.set(options[0], to: 1)
        let fresh = try JSONDecoder().decode([PickerQuickOption].self, from: data)
        let reordered = [fresh[3], fresh[2], fresh[1], fresh[0]]
        precondition(session.launchValues(reordered, identifier: "b") == [1, 2, 0, 1])
        session.setExperiments(options, enabled: false)
        precondition(launch("a") == [1, 0, 2, 0])
        precondition(PickerSessionSettings().launchValues(options, identifier: "a") == [0, 0, 0, 0])
        session.setExperiments(options, enabled: true)
        session.reset()
        precondition(launch("a") == [0, 0, 0, 0])
        let tilt = PickerQuickOption(label: "Tilt", footer: "", choices: nil, defaultValue: 1, tests: [])
        session.set(tilt, to: 0)
        precondition(session.value(for: tilt) == 0)
        session.reset()
        precondition(session.value(for: tilt) == 1)
        precondition(session.overrides.isEmpty)
        print("Picker session tests passed: fresh defaults, replay, scope, scale, all on/off, reset, default-on switch")
    }
}
