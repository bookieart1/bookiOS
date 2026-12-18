/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
import Foundation

@main
struct PickerExperimentsTests {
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
        let labels = PickerExperiments.labels(in: options)
        precondition(labels == ["Height", "Position"])
        let session = PickerExperiments.shared
        precondition(session.enabled.isEmpty)
        session.set("Height", enabled: true)
        session.set("Position", enabled: true)
        precondition(session.enabled.count == 2)
        // A newly created picker has fresh ordinary settings and the same
        // experiment selection. Test old zero slots and stale positive slots.
        func launch(_ game: String) -> [Int] {
            PickerExperiments.shared.launchValues(options, ordinary: [0, 0, 2, 1], identifier: game)
        }
        precondition(launch("A") == [0, 1, 2, 1])
        precondition(launch("other") == [0, 0, 2, 0])
        precondition(launch("b") == [0, 0, 2, 1])
        precondition(launch("a") == [0, 1, 2, 1])
        session.set("Position", enabled: false)
        precondition(launch("a") == [0, 1, 2, 0])
        session.setAll(labels, enabled: true)
        precondition(launch("a") == [0, 1, 2, 1])
        let reordered = [options[3], options[2], options[1], options[0]]
        precondition(session.launchValues(reordered, ordinary: [0, 2, 0, 1], identifier: "b") == [1, 2, 0, 1])
        precondition(PickerExperiments().enabled.isEmpty)
        session.setAll(labels, enabled: false)
        precondition(launch("a") == [0, 0, 2, 0])
        precondition(session.enabled.isEmpty)
        print("Picker experiments passed: reopen, repeated launches, per-game filtering, ordinary options, all on/off, fresh process state")
    }
}
