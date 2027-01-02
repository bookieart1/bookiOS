/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
import Foundation

@main
struct PickerSessionSettingsTests {
    static func main() throws {
        // A legacy tests field must have no effect on defaults or launch values.
        let lifetime = PickerLifetimeSample()
        precondition(lifetime.previous == nil)
        var retained: NSObject? = NSObject()
        do {
            let window = NSObject()
            let controller = NSObject()
            lifetime.observe(window: window, controller: controller, model: retained!)
        }
        withExtendedLifetime(retained) {
            precondition(lifetime.previous == "previous picker window=false controller=false model=true")
        }
        retained = nil
        precondition(lifetime.previous == "previous picker window=false controller=false model=false")
        var requests = [Int]()
        let pages = PickerPageCache<NSObject>(count: 372) { i in
            requests.append(i)
            return NSObject()
        }
        precondition(requests.isEmpty)
        precondition(pages.image(at: -1) == nil && pages.image(at: 372) == nil)
        let first = pages.image(at: 371)
        precondition(first != nil && requests == [371])
        precondition(pages.image(at: 0) != nil && requests == [371, 0])
        pages.close()
        pages.close()
        precondition(pages.image(at: 371) == nil && pages.image(at: 1) == nil)
        precondition(pages.loads == 2 && requests.count == 2)

        let data = Data("""
        [
          {"label":"Network access","footer":"","choices":null,"defaultValue":0},
          {"label":"Height","footer":"","choices":null,"defaultValue":0,
           "tests":[{"name":"A","identifier":"a","action":"open"}]},
          {"label":"Scale","footer":"","choices":["1","2","3"],"defaultValue":0,"tests":[]},
          {"label":"Position","footer":"","choices":null,"defaultValue":0,
           "tests":[{"name":"A","identifier":"a","action":"open"},{"name":"B","identifier":"b","action":"open"}]}
        ]
        """.utf8)
        let options = try JSONDecoder().decode([PickerQuickOption].self, from: data)
        let suite = "picker-test-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        func reopen() -> PickerSessionSettings {
            PickerSessionSettings(defaults: UserDefaults(suiteName: suite)!)
        }
        let session = reopen()
        precondition(session.overrides.isEmpty)
        precondition(session.launchValues(options) == [0, 0, 0, 0])
        session.set(options[2], to: 2)
        session.set(options[1], to: 1)
        session.set(options[3], to: 1)
        precondition(session.launchValues(options) == [0, 1, 2, 1])
        session.set(options[3], to: 0)
        precondition(reopen().launchValues(options) == [0, 1, 2, 0])
        session.set(options[2], to: 99)
        precondition(session.value(for: options[2]) == 2)
        session.set(options[0], to: 1)
        let reordered = Array(options.reversed())
        precondition(session.launchValues(reordered) == [0, 2, 1, 1])
        precondition(reopen().launchValues(reordered) == [0, 2, 1, 0])
        session.reset()
        precondition(reopen().launchValues(options) == [0, 0, 0, 0])
        let tilt = PickerQuickOption(label: "Tilt", footer: "", choices: nil, defaultValue: 1)
        session.set(tilt, to: 0)
        precondition(reopen().value(for: tilt) == 0)
        session.reset()
        precondition(session.value(for: tilt) == 1)
        precondition(session.overrides.isEmpty)
        let es2 = PickerQuickOption(label: "OpenGL ES 2", footer: "", choices: nil, defaultValue: 1)
        precondition(reopen().value(for: es2) == 1)
        session.set(es2, to: 0)
        session.set(options[0], to: 1)
        let restored = reopen()
        precondition(restored.launchValues([options[0], es2]) == [0, 0])
        restored.set(es2, to: 1)
        precondition(reopen().value(for: es2) == 1)
        restored.set(es2, to: 0)
        restored.reset()
        precondition(reopen().value(for: es2) == 1)
        print("Picker session tests passed: fresh defaults, legacy metadata ignored, scale, network isolation, reset, default-on switch")
    }
}
