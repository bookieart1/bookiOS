/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

import Combine
import Foundation

/// Sample the previous picker only when the next one starts. UIKit can
/// legitimately keep views alive until the current run loop has drained.
final class PickerLifetimeSample {
    private weak var window: AnyObject?
    private weak var controller: AnyObject?
    private weak var model: AnyObject?
    private var sampled = false

    func observe(window: AnyObject, controller: AnyObject, model: AnyObject) {
        self.window = window
        self.controller = controller
        self.model = model
        sampled = true
    }

    var previous: String? {
        guard sampled else { return nil }
        return "previous picker window=\(window != nil) controller=\(controller != nil) model=\(model != nil)"
    }
}

/// The picker receives a synchronous image source valid only during its
/// call into Swift. Invalidate it before returning to Rust. Detached views
/// must not load another image, even one previously in the cache.
final class PickerPageCache<Value: AnyObject> {
    private var source: ((Int) -> Value?)?
    private let cache = NSCache<NSNumber, Value>()
    private let count: Int
    private(set) var loads = 0

    init(count: Int, source: @escaping (Int) -> Value?) {
        self.count = count
        self.source = source
        cache.countLimit = 96
    }

    func image(at index: Int) -> Value? {
        guard Thread.isMainThread, index >= 0, index < count, let source else { return nil }
        let key = NSNumber(value: index)
        if let image = cache.object(forKey: key) { return image }
        guard let image = source(index) else { return nil }
        loads += 1
        cache.setObject(image, forKey: key)
        return image
    }

    func close() {
        source = nil
        cache.removeAllObjects()
    }
}

/// A choice (`choices` set) or a switch. Values are a choice's index, or
/// 1 for a switch that's on.
struct PickerQuickOption: Decodable {
    let label: String
    let footer: String
    let choices: [String]?
    let defaultValue: Int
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
            return option.defaultValue
        }
        return saved
    }

    func set(_ option: PickerQuickOption, to value: Int) {
        guard option.accepts(value), self.value(for: option) != value else { return }
        var next = overrides
        next[option.label] = value == option.defaultValue ? nil : value
        save(next)
    }

    func reset() {
        save([:])
    }

    func launchValues(_ options: [PickerQuickOption]) -> [Int] {
        options.map { value(for: $0) }
    }
}
