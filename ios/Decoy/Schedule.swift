import Foundation

/// Scheduled moves, same format as desktop schedule.py so the web UI is shared:
/// { id, name, time "HH:MM", date "YYYY-MM-DD", repeat once|daily|weekdays|weekends,
///   action move|restore, lat, lon, enabled, last "YYYY-MM-DD HH:MM" }
/// They fire while the app is alive; KeepAlive holds it in the background
/// while anything is scheduled.
final class Schedule {
    static let grace: TimeInterval = 10 * 60
    private let url = URL.documentsDirectory.appendingPathComponent("schedule.json")
    private let lock = NSLock()
    private var items: [[String: Any]]
    private var timer: DispatchSourceTimer?

    init() {
        if let data = try? Data(contentsOf: url),
           let list = try? JSONSerialization.jsonObject(with: data) as? [[String: Any]] {
            items = list
        } else {
            items = []
        }
    }

    // MARK: date helpers

    private static let dayFmt: DateFormatter = {
        let f = DateFormatter(); f.locale = Locale(identifier: "en_US_POSIX"); f.dateFormat = "yyyy-MM-dd"; return f
    }()
    private static let keyFmt: DateFormatter = {
        let f = DateFormatter(); f.locale = Locale(identifier: "en_US_POSIX"); f.dateFormat = "yyyy-MM-dd HH:mm"; return f
    }()
    private static let isoFmt: DateFormatter = {
        let f = DateFormatter(); f.locale = Locale(identifier: "en_US_POSIX"); f.dateFormat = "yyyy-MM-dd'T'HH:mm"; return f
    }()

    private static func occurs(_ it: [String: Any], on day: Date) -> Bool {
        let weekday = Calendar.current.component(.weekday, from: day)   // 1 = Sunday
        switch it["repeat"] as? String ?? "once" {
        case "once": return it["date"] as? String == dayFmt.string(from: day)
        case "weekdays": return (2...6).contains(weekday)
        case "weekends": return weekday == 1 || weekday == 7
        default: return true
        }
    }

    private static func at(_ day: Date, _ hhmm: String) -> Date? {
        let parts = hhmm.split(separator: ":").compactMap { Int($0) }
        guard parts.count >= 2, (0..<24).contains(parts[0]), (0..<60).contains(parts[1]) else { return nil }
        return Calendar.current.date(bySettingHour: parts[0], minute: parts[1], second: 0, of: day)
    }

    private static func nextRun(_ it: [String: Any], now: Date = Date()) -> Date? {
        guard it["enabled"] as? Bool ?? true, let time = it["time"] as? String else { return nil }
        let horizon = (it["repeat"] as? String ?? "once") == "once" ? 400 : 8
        for i in 0..<horizon {
            guard let day = Calendar.current.date(byAdding: .day, value: i, to: now), occurs(it, on: day),
                  let t = at(day, time) else { continue }
            if t >= now.addingTimeInterval(-grace) && it["last"] as? String != keyFmt.string(from: t) { return t }
        }
        return nil
    }

    // MARK: api

    func all() -> [[String: Any]] {
        lock.lock(); defer { lock.unlock() }
        return items.map { it in
            var out = it
            out["next"] = Self.nextRun(it).map { Self.isoFmt.string(from: $0) } ?? NSNull()
            return out
        }
    }

    func add(_ raw: [String: Any]) -> [String: Any] {
        let action = raw["action"] as? String == "restore" ? "restore" : "move"
        let time = String((raw["time"] as? String ?? "").prefix(5))
        guard Self.at(Date(), time) != nil else { return ["ok": false, "error": "check the time"] }
        let lat = (raw["lat"] as? NSNumber)?.doubleValue, lon = (raw["lon"] as? NSNumber)?.doubleValue
        if action == "move" && (lat == nil || lon == nil) { return ["ok": false, "error": "pick where to move to"] }
        let repeatMode = ["once", "daily", "weekdays", "weekends"].contains(raw["repeat"] as? String ?? "") ? raw["repeat"] as! String : "once"
        let name = (raw["name"] as? String ?? "").trimmingCharacters(in: .whitespaces)
        var item: [String: Any] = [
            "id": String(UUID().uuidString.lowercased().prefix(8)),
            "name": name.isEmpty ? (action == "restore" ? "Restore real GPS" : "Scheduled move") : name,
            "time": time, "date": raw["date"] as? String ?? Self.dayFmt.string(from: Date()),
            "repeat": repeatMode, "action": action, "enabled": true, "last": NSNull(),
        ]
        if let lat, let lon { item["lat"] = lat; item["lon"] = lon }
        lock.lock(); items.append(item); save(); lock.unlock()
        return ["ok": true, "item": item]
    }

    func setEnabled(_ id: String, _ on: Bool) {
        lock.lock()
        for i in items.indices where items[i]["id"] as? String == id {
            items[i]["enabled"] = on
            if on { items[i]["last"] = NSNull() }
        }
        save(); lock.unlock()
    }

    func remove(_ id: String) {
        lock.lock(); items.removeAll { $0["id"] as? String == id }; save(); lock.unlock()
    }

    var pending: Bool {
        lock.lock(); defer { lock.unlock() }
        return items.contains { $0["enabled"] as? Bool ?? true }
    }

    /// Items due now; marks them fired.
    private func due(_ now: Date = Date()) -> [[String: Any]] {
        lock.lock(); defer { lock.unlock() }
        var fire: [[String: Any]] = []
        for i in items.indices {
            let it = items[i]
            guard it["enabled"] as? Bool ?? true, Self.occurs(it, on: now),
                  let time = it["time"] as? String, let t = Self.at(now, time) else { continue }
            let key = Self.keyFmt.string(from: t)
            if t <= now && now <= t.addingTimeInterval(Self.grace) && it["last"] as? String != key {
                items[i]["last"] = key
                if it["repeat"] as? String == "once" { items[i]["enabled"] = false }
                fire.append(items[i])
            }
        }
        if !fire.isEmpty { save() }
        return fire
    }

    /// Checks every 15 s and calls `fire` for anything due.
    func start(fire: @escaping ([String: Any]) -> Void) {
        guard timer == nil else { return }
        let t = DispatchSource.makeTimerSource(queue: .global(qos: .utility))
        t.schedule(deadline: .now() + 2, repeating: 15)
        t.setEventHandler { [weak self] in
            self?.due().forEach(fire)
        }
        t.resume()
        timer = t
    }

    private func save() {
        if let data = try? JSONSerialization.data(withJSONObject: items, options: [.prettyPrinted]) {
            try? data.write(to: url, options: .atomic)
        }
    }
}
