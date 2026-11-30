import Foundation

/// Native side of the Logs tab. Same shape as logbuf.py: every line gets an
/// increasing id and the page polls `logs(since)` for anything newer.
enum Log {
    private static let lock = NSLock()
    private static var lines: [(id: Int, text: String)] = []
    private static var nextID = 1
    private static let cap = 1000

    static func info(_ message: String) { add("[decoy] " + message) }
    static func error(_ message: String) { add("[decoy] error: " + message) }

    static func add(_ text: String) {
        NSLog("%@", text)
        lock.lock()
        lines.append((nextID, text))
        nextID += 1
        if lines.count > cap { lines.removeFirst(lines.count - cap) }
        lock.unlock()
    }

    static func since(_ id: Int) -> [[String: Any]] {
        lock.lock()
        defer { lock.unlock() }
        return lines.filter { $0.id > id }.map { ["id": $0.id, "text": $0.text] }
    }
}

/// idevice writes its own log to a file; this tails that file into the Logs tab
/// so library errors (tunnel, pairing, image mounting) show up in the app.
final class IdeviceLogTail {
    static let shared = IdeviceLogTail()
    let url = URL.documentsDirectory.appendingPathComponent("idevice.log")
    private var offset: UInt64 = 0
    private var timer: Timer?

    func start() {
        try? FileManager.default.removeItem(at: url)
        let path = strdup(url.path)
        _ = idevice_init_logger(Disabled, Info, path)
        free(path)
        timer = Timer.scheduledTimer(withTimeInterval: 1.5, repeats: true) { [weak self] _ in self?.poll() }
    }

    private func poll() {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return }
        defer { try? handle.close() }
        guard let end = try? handle.seekToEnd(), end > offset else { return }
        try? handle.seek(toOffset: offset)
        guard let data = try? handle.readToEnd() else { return }
        offset = end
        String(decoding: data, as: UTF8.self)
            .split(separator: "\n")
            .forEach { Log.add("[idevice] " + $0) }
    }
}
