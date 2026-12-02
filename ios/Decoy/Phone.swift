import Foundation
import Darwin
import UIKit

struct PhoneError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

/// Turns an idevice error into a Swift error and frees it.
func check(_ err: UnsafeMutablePointer<IdeviceFfiError>?, _ what: String) throws {
    guard let err else { return }
    let detail = err.pointee.message.map { String(cString: $0) } ?? "code \(err.pointee.code)"
    idevice_error_free(err)
    throw PhoneError("\(what): \(detail)")
}

/// The iOS counterpart of device.py. Instead of a computer reaching the phone
/// over USB, the phone reaches itself: LocalDevVPN loops traffic sent to
/// 10.7.0.1 back into the device, so the phone's Remote Pairing service sees an
/// outside host. We open an RPPairing tunnel with the imported pairing file,
/// make sure the developer disk image is mounted, then drive the same DVT
/// location-simulation service Decoy uses on desktop.
///
/// Every idevice call happens on `queue`, one at a time.
final class Phone {
    static let shared = Phone()
    static let loopbackIP = "10.7.0.1"

    let queue = DispatchQueue(label: "decoy.phone", qos: .userInitiated)

    private var adapter: OpaquePointer?
    private var handshake: OpaquePointer?
    private var remoteServer: OpaquePointer?
    private var locationSim: OpaquePointer?

    private(set) var connected = false   // read from any thread for status polls

    // Application Support, not Documents: Documents is visible in the Files app
    // and this file is the credential that lets anything talk to the phone
    static var pairingURL: URL {
        let dir = URL.applicationSupportDirectory
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("pairing.plist")
    }
    static var hasPairingFile: Bool { FileManager.default.fileExists(atPath: pairingURL.path) }

    // MARK: connect / disconnect (call on `queue`)

    func connect(progress: (String) -> Void) throws {
        if connected { return }
        guard Self.hasPairingFile else {
            throw PhoneError("import your pairing file first (Position tab)")
        }
        guard VPN.isUp() else {
            throw PhoneError("turn on LocalDevVPN, then tap the status chip again")
        }

        progress("opening tunnel...")
        try openTunnel()

        do {
            progress("checking developer disk image...")
            try DeveloperImage.ensureMounted(adapter: adapter!, handshake: handshake!, progress: progress)

            progress("starting location service...")
            try check(remote_server_connect_rsd(adapter, handshake, &remoteServer), "couldn't reach developer services")
            try check(location_simulation_new(remoteServer, &locationSim), "couldn't start location simulation")
        } catch {
            teardown()
            throw error
        }
        connected = true
        Log.info("connected to this iPhone")
    }

    private func openTunnel() throws {
        var pairing: OpaquePointer?
        try check(rp_pairing_file_read(Self.pairingURL.path, &pairing), "pairing file is unreadable")
        defer { rp_pairing_file_free(pairing) }

        let port = RemotePairingPort.resolve()
        Log.info("remote pairing at \(Self.loopbackIP):\(port)")

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        inet_pton(AF_INET, Self.loopbackIP, &addr.sin_addr)

        let err = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                tunnel_create_rppairing(
                    sa, socklen_t(MemoryLayout<sockaddr_in>.size), "Decoy",
                    pairing, nil, nil, &adapter, &handshake)
            }
        }
        if let err {
            teardown()
            try check(err, "couldn't open the tunnel (is LocalDevVPN on and the pairing file current?)")
        }
        guard adapter != nil, handshake != nil else {
            teardown()
            throw PhoneError("tunnel opened without handles")
        }
        // a pair-verify that fell back to pair-setup updates the file in place; keep it
        if let e = rp_pairing_file_write(pairing, Self.pairingURL.path) { idevice_error_free(e) }
    }

    func teardown() {
        // the location client borrows the remote server, so it goes first
        if let locationSim { location_simulation_free(locationSim) }
        if let remoteServer { remote_server_free(remoteServer) }
        if let handshake { rsd_handshake_free(handshake) }
        if let adapter { adapter_free(adapter) }
        locationSim = nil; remoteServer = nil; handshake = nil; adapter = nil
        connected = false
    }

    // MARK: the actual point of all this (call on `queue`)

    func set(_ lat: Double, _ lon: Double) throws {
        if !connected { try connect(progress: { _ in }) }
        do {
            try check(location_simulation_set(locationSim, lat, lon), "set location failed")
        } catch {
            // vpn dropped / app was suspended too long: reconnect once and retry
            Log.error("\(error.localizedDescription) - reconnecting")
            teardown()
            try connect(progress: { _ in })
            try check(location_simulation_set(locationSim, lat, lon), "set location failed")
        }
    }

    func clear() throws {
        guard connected else { return }
        defer { teardown() }
        try check(location_simulation_clear(locationSim), "couldn't restore real GPS")
    }
}

enum VPN {
    /// True when a VPN tunnel interface is up with an IPv4 address, which is
    /// what LocalDevVPN looks like from inside the phone.
    static func isUp() -> Bool {
        var first: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&first) == 0, let first else { return false }
        defer { freeifaddrs(first) }
        var cur: UnsafeMutablePointer<ifaddrs>? = first
        while let ifa = cur {
            let name = String(cString: ifa.pointee.ifa_name)
            if name.hasPrefix("utun"),
               ifa.pointee.ifa_flags & UInt32(IFF_UP) != 0,
               let a = ifa.pointee.ifa_addr, a.pointee.sa_family == UInt8(AF_INET) {
                return true
            }
            cur = ifa.pointee.ifa_next
        }
        return false
    }
}
