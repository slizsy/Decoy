import Foundation
import Network
import Darwin

/// Finds the port this iPhone's Remote Pairing service listens on. It's
/// advertised over Bonjour as _remotepairing._tcp; other Macs and iPhones on
/// the same Wi-Fi advertise it too, so we only accept a result that resolves to
/// this phone (loopback or one of our own addresses). Falls back to the usual
/// port if nothing turns up in time.
enum RemotePairingPort {
    static let fallback: UInt16 = 49152

    static func resolve(timeout: TimeInterval = 4) -> UInt16 {
        if let port = Finder().run(timeout: timeout) { return port }
        Log.info("remote pairing not found over bonjour, trying \(fallback)")
        return fallback
    }
}

private final class Finder {
    private let q = DispatchQueue(label: "decoy.bonjour")
    private let done = DispatchSemaphore(value: 0)
    private var browser: NWBrowser?
    private var connections: [NWConnection] = []
    private var tried = Set<String>()
    private var port: UInt16?
    private var finished = false
    private let ownAddresses = Finder.localIPv4Addresses()

    func run(timeout: TimeInterval) -> UInt16? {
        q.async { self.start() }
        _ = done.wait(timeout: .now() + timeout)
        return q.sync {
            finished = true
            browser?.cancel()
            connections.forEach { $0.cancel() }
            return port
        }
    }

    private func start() {
        let params = NWParameters.tcp
        params.includePeerToPeer = true
        let browser = NWBrowser(for: .bonjour(type: "_remotepairing._tcp", domain: "local."), using: params)
        self.browser = browser
        browser.browseResultsChangedHandler = { [weak self] results, _ in
            guard let self, !self.finished else { return }
            for result in results {
                let key = "\(result.endpoint)|\(result.interfaces.map(\.name))"
                guard !self.tried.contains(key) else { continue }
                self.tried.insert(key)
                let onLoopback = result.interfaces.contains { $0.type == .loopback || $0.name.hasPrefix("lo") }
                self.probe(result.endpoint, onLoopback: onLoopback)
            }
        }
        browser.start(queue: q)
    }

    private func probe(_ endpoint: NWEndpoint, onLoopback: Bool) {
        let conn = NWConnection(to: endpoint, using: .tcp)
        connections.append(conn)
        conn.stateUpdateHandler = { [weak self, weak conn] state in
            guard let self, let conn, !self.finished, self.port == nil else { return }
            guard case .ready = state,
                  case let .hostPort(host, port)? = conn.currentPath?.remoteEndpoint else { return }
            let hostText = "\(host)".split(separator: "%").first.map(String.init) ?? ""
            let isThisPhone = onLoopback || hostText.hasPrefix("127.") || hostText == "::1"
                || self.ownAddresses.contains(hostText)
            guard isThisPhone else { return }
            self.port = port.rawValue
            self.done.signal()
        }
        conn.start(queue: q)
    }

    static func localIPv4Addresses() -> Set<String> {
        var out = Set<String>()
        var first: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&first) == 0, let first else { return out }
        defer { freeifaddrs(first) }
        var cur: UnsafeMutablePointer<ifaddrs>? = first
        while let ifa = cur {
            if let sa = ifa.pointee.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET) {
                var buf = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
                sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { sin in
                    var a = sin.pointee.sin_addr
                    _ = inet_ntop(AF_INET, &a, &buf, socklen_t(INET_ADDRSTRLEN))
                }
                out.insert(String(cString: buf))
            }
            cur = ifa.pointee.ifa_next
        }
        return out
    }
}
