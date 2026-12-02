import Foundation
import UIKit

/// The iOS twin of api.py. The web UI calls these by the same names with the
/// same arguments and gets the same JSON back, so app.js doesn't care which
/// platform it's on. Pushes back to the page (travel progress, toasts) use the
/// same window.decoy.* hooks.
final class Api {
    static let speeds: [String: Double] = ["walk": 1.4, "run": 3.3, "bike": 6.0, "drive": 13.4]
    static let tick: TimeInterval = 0.3
    static let resendEvery: TimeInterval = 4

    weak var host: WebHost?
    private let phone = Phone.shared
    private let spots = Spots()
    private let schedule = Schedule()

    init() {
        schedule.start { [weak self] item in self?.fireScheduled(item) }
        if schedule.pending { KeepAlive.shared.start() }
    }

    // touched only on phone.queue
    private var last: (lat: Double, lon: Double)?
    private var resendTimer: DispatchSourceTimer?

    // travel runs on its own thread so Stop can interrupt it
    private let travelLock = NSLock()
    private var travelGen = 0

    typealias Reply = (Any?) -> Void

    func call(_ name: String, _ args: [Any], reply: @escaping Reply) {
        switch name {
        case "status": reply(status())
        case "setup_status": reply(setupStatus())
        case "import_pairing": importPairing(reply)
        case "open_vpn_app": openVPNApp(); reply(["ok": true])
        case "tunnel_service_status": reply(["installed": false])
        case "logs": reply(Log.since(int(args, 0)))

        case "connect": connect(reply)
        case "set_location": setLocation(dbl(args, 0), dbl(args, 1), quiet: false, reply)
        case "jitter": setLocation(dbl(args, 0), dbl(args, 1), quiet: true, reply)
        case "clear_location": clearLocation(reply)
        case "last_location":
            phone.queue.async {
                if let l = self.last { reply(["lat": l.lat, "lon": l.lon]) } else { reply(nil) }
            }

        case "list_spots": reply(spots.all())
        case "add_spot": reply(spots.add(str(args, 0), dbl(args, 1), dbl(args, 2)))
        case "rename_spot": spots.rename(str(args, 0), str(args, 1)); reply(["ok": true])
        case "remove_spot": spots.remove(str(args, 0)); reply(["ok": true])

        case "list_schedule": reply(schedule.all())
        case "add_schedule":
            let r = schedule.add(args.first as? [String: Any] ?? [:])
            if schedule.pending { KeepAlive.shared.start() }
            reply(r)
        case "toggle_schedule":
            schedule.setEnabled(str(args, 0), args.count > 1 && (args[1] as? Bool ?? false))
            if schedule.pending { KeepAlive.shared.start() }
            reply(["ok": true])
        case "remove_schedule": schedule.remove(str(args, 0)); reply(["ok": true])
        case "app_settings": reply(["platform": "ios", "background": true, "startup": false])

        case "start_travel": reply(startTravel(args.first as? [[Any]] ?? [], str(args, 1)))
        case "stop_travel": stopTravel(); reply(["ok": true])

        default: reply(["ok": false, "error": "unknown call \(name)"])
        }
    }

    // MARK: connection

    private func status() -> [String: Any] {
        guard phone.connected else { return ["state": "disconnected", "detail": "", "info": [:]] }
        return ["state": "connected", "detail": "",
                "info": ["name": "This iPhone", "ios": UIDevice.current.systemVersion]]
    }

    private func setupStatus() -> [String: Any] {
        let adopted = adoptDroppedPairing()
        return ["platform": "ios", "pairing": Phone.hasPairingFile, "vpn": VPN.isUp(), "adopted": adopted]
    }

    /// Desktop Decoy's "iPhone app" tab copies a fresh pairing file into our
    /// Documents over USB. Pick it up, move it somewhere private, and say so.
    private func adoptDroppedPairing() -> Bool {
        let drop = URL.documentsDirectory.appendingPathComponent("decoy-pairing.plist")
        guard let data = try? Data(contentsOf: drop) else { return false }
        defer { try? FileManager.default.removeItem(at: drop) }
        do {
            try installPairing(data)
            Log.info("pairing file from desktop Decoy imported")
            return true
        } catch {
            Log.error("pairing file from desktop Decoy was rejected: \(error.localizedDescription)")
            return false
        }
    }

    /// Validates an RPPairing file with idevice, then stores it.
    private func installPairing(_ data: Data) throws {
        if let dict = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
           dict["HostID"] != nil || dict["DeviceCertificate"] != nil {
            // the usual lockdown pairing file (iloader, SideStore, Sideloadly) - wrong kind
            throw PhoneError("that's a regular pairing file - Decoy needs a remote pairing file. Plug the phone into desktop Decoy and use the iPhone app tab")
        }
        var handle: OpaquePointer?
        let err = data.withUnsafeBytes { buf in
            rp_pairing_file_from_bytes(buf.bindMemory(to: UInt8.self).baseAddress, UInt(data.count), &handle)
        }
        try check(err, "that isn't a usable pairing file")
        rp_pairing_file_free(handle)
        try data.write(to: Phone.pairingURL, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        phone.queue.async { self.phone.teardown() }
    }

    private func connect(_ reply: @escaping Reply) {
        phone.queue.async {
            do {
                try self.phone.connect { self.toast($0) }
                reply(["ok": true, "info": ["name": "This iPhone", "ios": UIDevice.current.systemVersion]])
            } catch {
                Log.error(error.localizedDescription)
                reply(["ok": false, "error": error.localizedDescription])
            }
        }
    }

    private func importPairing(_ reply: @escaping Reply) {
        DispatchQueue.main.async {
            self.host?.pickPairingFile { url in
                guard let url else { return reply(["ok": false, "error": "no file picked"]) }
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                do {
                    try self.installPairing(Data(contentsOf: url))
                    Log.info("pairing file imported")
                    reply(["ok": true])
                } catch {
                    reply(["ok": false, "error": error.localizedDescription])
                }
            }
        }
    }

    private func openVPNApp() {
        DispatchQueue.main.async {
            UIApplication.shared.open(URL(string: "https://apps.apple.com/app/id6755608044")!)
        }
    }

    // MARK: single position

    private func setLocation(_ lat: Double, _ lon: Double, quiet: Bool, _ reply: @escaping Reply) {
        if !quiet { stopTravel() }
        phone.queue.async {
            do {
                try self.phone.set(lat, lon)
                self.last = (lat, lon)
                self.startResending()
                KeepAlive.shared.start()
                reply(["ok": true])
            } catch {
                if !quiet { Log.error(error.localizedDescription) }
                reply(["ok": false, "error": error.localizedDescription])
            }
        }
    }

    private func clearLocation(_ reply: @escaping Reply) {
        stopTravel()
        phone.queue.async {
            self.stopResending()
            self.last = nil
            if !self.schedule.pending { KeepAlive.shared.stop() }
            do {
                try self.phone.clear()
                reply(["ok": true])
            } catch {
                reply(["ok": false, "error": error.localizedDescription])
            }
        }
    }

    /// Re-sends the current position every few seconds so the decoy survives
    /// short connection blips. Runs on phone.queue.
    private func startResending() {
        guard resendTimer == nil else { return }
        let t = DispatchSource.makeTimerSource(queue: phone.queue)
        t.schedule(deadline: .now() + Self.resendEvery, repeating: Self.resendEvery)
        t.setEventHandler { [weak self] in
            guard let self, let last = self.last, !self.isTravelling else { return }
            do { try self.phone.set(last.lat, last.lon) } catch {
                Log.error("keep-alive resend failed: \(error.localizedDescription)")
            }
        }
        t.resume()
        resendTimer = t
    }

    private func stopResending() {
        resendTimer?.cancel()
        resendTimer = nil
    }

    // MARK: travel

    private var isTravelling: Bool {
        travelLock.lock(); defer { travelLock.unlock() }
        return travelActive
    }
    private var travelActive = false

    private func startTravel(_ waypoints: [[Any]], _ mode: String) -> [String: Any] {
        stopTravel()
        let pts = waypoints.compactMap { w -> (Double, Double)? in
            guard w.count >= 2, let a = (w[0] as? NSNumber)?.doubleValue, let b = (w[1] as? NSNumber)?.doubleValue else { return nil }
            return (a, b)
        }
        guard pts.count >= 2 else { return ["ok": false, "error": "drop at least two points for a route"] }
        let speed = Self.speeds[mode] ?? Self.speeds["walk"]!

        travelLock.lock()
        travelGen += 1
        let gen = travelGen
        travelActive = true
        travelLock.unlock()

        KeepAlive.shared.start()
        Thread.detachNewThread { self.runTravel(pts, speed: speed, gen: gen) }
        return ["ok": true]
    }

    private func stillCurrent(_ gen: Int) -> Bool {
        travelLock.lock(); defer { travelLock.unlock() }
        return travelGen == gen
    }

    func stopTravel() {
        travelLock.lock()
        travelGen += 1
        travelActive = false
        travelLock.unlock()
    }

    private func runTravel(_ pts: [(Double, Double)], speed: Double, gen: Int) {
        defer {
            travelLock.lock()
            if travelGen == gen { travelActive = false }
            travelLock.unlock()
        }
        for (lat, lon, done) in Geo.walk(pts, speed: speed, interval: Self.tick) {
            guard stillCurrent(gen) else {
                push("decoy.onTravel", ["lat": lat, "lon": lon, "done": done, "stopped": true])
                return
            }
            var failure: Error?
            phone.queue.sync {
                do {
                    try self.phone.set(lat, lon)
                    self.last = (lat, lon)
                    self.startResending()
                } catch { failure = error }
            }
            if let failure {
                push("decoy.onToast", ["msg": "travel stopped: \(failure.localizedDescription)", "kind": "error"])
                push("decoy.onTravel", ["done": done, "stopped": true])
                return
            }
            push("decoy.onTravel", ["lat": lat, "lon": lon, "done": done, "stopped": false])
            Thread.sleep(forTimeInterval: Self.tick)
        }
        push("decoy.onTravel", ["done": 1.0, "finished": true])
    }

    // MARK: helpers

    // MARK: schedule

    /// Runs a due scheduled move: reconnects if needed (LocalDevVPN must be on),
    /// then moves or restores, and tells the page so the map follows.
    private func fireScheduled(_ item: [String: Any]) {
        let name = item["name"] as? String ?? "scheduled move"
        Log.info("schedule: firing \(name)")
        stopTravel()
        phone.queue.async {
            do {
                if !self.phone.connected { try self.phone.connect { _ in } }
                if item["action"] as? String == "restore" {
                    self.stopResending()
                    self.last = nil
                    try self.phone.clear()
                    if !self.schedule.pending { KeepAlive.shared.stop() }
                } else {
                    let lat = (item["lat"] as? NSNumber)?.doubleValue ?? 0
                    let lon = (item["lon"] as? NSNumber)?.doubleValue ?? 0
                    try self.phone.set(lat, lon)
                    self.last = (lat, lon)
                    self.startResending()
                    KeepAlive.shared.start()
                }
                self.push("decoy.onScheduled", item)
            } catch {
                Log.error("schedule: \(name) failed: \(error.localizedDescription)")
                self.push("decoy.onToast", ["msg": "\(name): \(error.localizedDescription)", "kind": "error"])
            }
        }
    }

    private func toast(_ msg: String) { push("decoy.onToast", ["msg": msg, "kind": "info"]) }

    func push(_ fn: String, _ payload: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: payload),
              let json = String(data: data, encoding: .utf8) else { return }
        DispatchQueue.main.async { self.host?.evaluate("\(fn)(\(json))") }
    }

    private func dbl(_ a: [Any], _ i: Int) -> Double { i < a.count ? ((a[i] as? NSNumber)?.doubleValue ?? 0) : 0 }
    private func int(_ a: [Any], _ i: Int) -> Int { i < a.count ? ((a[i] as? NSNumber)?.intValue ?? 0) : 0 }
    private func str(_ a: [Any], _ i: Int) -> String { i < a.count ? (a[i] as? String ?? "\(a[i])") : "" }
}

/// Port of geo.py's route walker.
enum Geo {
    static let earthR = 6_371_000.0

    static func haversine(_ a: (Double, Double), _ b: (Double, Double)) -> Double {
        let (la1, lo1, la2, lo2) = (a.0 * .pi / 180, a.1 * .pi / 180, b.0 * .pi / 180, b.1 * .pi / 180)
        let h = pow(sin((la2 - la1) / 2), 2) + cos(la1) * cos(la2) * pow(sin((lo2 - lo1) / 2), 2)
        return 2 * earthR * asin(sqrt(h))
    }

    /// (lat, lon, doneFraction) every `interval` seconds along the route at `speed` m/s.
    static func walk(_ pts: [(Double, Double)], speed: Double, interval: Double) -> [(Double, Double, Double)] {
        guard pts.count >= 2 else { return [] }
        let segs = (0..<pts.count - 1).map { haversine(pts[$0], pts[$0 + 1]) }
        let total = segs.reduce(0, +)
        guard total > 0 else { return [] }
        let step = speed * interval
        var out: [(Double, Double, Double)] = []
        var travelled = 0.0
        while travelled < total {
            var d = travelled, seg = 0
            while seg < segs.count && d > segs[seg] { d -= segs[seg]; seg += 1 }
            if seg >= segs.count { break }
            let t = segs[seg] > 0 ? d / segs[seg] : 0
            let a = pts[seg], b = pts[seg + 1]
            out.append((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, min(travelled / total, 1)))
            travelled += step
        }
        out.append((pts.last!.0, pts.last!.1, 1))
        return out
    }
}

/// Port of store.py: saved spots in a JSON file in the app's Documents folder.
final class Spots {
    private let url = URL.documentsDirectory.appendingPathComponent("spots.json")
    private let lock = NSLock()
    private var items: [[String: Any]]

    init() {
        if let data = try? Data(contentsOf: url),
           let list = try? JSONSerialization.jsonObject(with: data) as? [[String: Any]] {
            items = list
        } else {
            items = [
                ["id": "eiffel00", "name": "Eiffel Tower", "lat": 48.8584, "lon": 2.2945],
                ["id": "shibuya0", "name": "Shibuya Crossing", "lat": 35.6595, "lon": 139.7005],
                ["id": "vegas000", "name": "Las Vegas Strip", "lat": 36.1147, "lon": -115.1728],
            ]
        }
    }

    func all() -> [[String: Any]] { lock.lock(); defer { lock.unlock() }; return items }

    func add(_ name: String, _ lat: Double, _ lon: Double) -> [String: Any] {
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        let item: [String: Any] = ["id": String(UUID().uuidString.lowercased().prefix(8)),
                                   "name": trimmed.isEmpty ? "Unnamed" : trimmed, "lat": lat, "lon": lon]
        lock.lock(); items.append(item); save(); lock.unlock()
        return item
    }

    func rename(_ id: String, _ name: String) {
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty else { return }
        lock.lock()
        for i in items.indices where items[i]["id"] as? String == id { items[i]["name"] = trimmed }
        save(); lock.unlock()
    }

    func remove(_ id: String) {
        lock.lock(); items.removeAll { $0["id"] as? String == id }; save(); lock.unlock()
    }

    private func save() {
        if let data = try? JSONSerialization.data(withJSONObject: items, options: .prettyPrinted) {
            try? data.write(to: url, options: .atomic)
        }
    }
}
