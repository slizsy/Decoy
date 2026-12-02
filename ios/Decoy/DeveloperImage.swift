import Foundation

/// Location simulation lives on Apple's developer disk image, which iOS drops
/// on every reboot. Desktop Decoy gets it mounted by pymobiledevice3; here the
/// phone downloads the public image once and mounts it on itself.
///
/// iOS 26.4+ ships it as a cryptex, earlier versions use the personalized
/// image - same split StikDebug makes.
enum DeveloperImage {
    private static let source = "https://github.com/doronz88/DeveloperDiskImage/raw/refs/heads/main/PersonalizedImages/"

    static var usesCryptex: Bool {
        let v = ProcessInfo.processInfo.operatingSystemVersion
        return v.majorVersion > 26 || (v.majorVersion == 26 && v.minorVersion >= 4)
    }

    private static var folder: String { usesCryptex ? "Xcode_iOS_DDI_Cryptex" : "Xcode_iOS_DDI_Personalized" }

    private static var fileNames: [String] {
        let base = ["BuildManifest.plist", "Image.dmg", "Image.dmg.trustcache"]
        return usesCryptex ? base + ["Image.dmg.cryptex_info", "Image.dmg.root_hash"] : base
    }

    static var dir: URL {
        URL.documentsDirectory.appendingPathComponent("DDI", isDirectory: true).appendingPathComponent(folder, isDirectory: true)
    }

    private static var doneMarker: URL { dir.appendingPathComponent(".complete") }

    // MARK: -

    static func ensureMounted(adapter: OpaquePointer, handshake: OpaquePointer, progress: (String) -> Void) throws {
        if try isMounted(adapter: adapter, handshake: handshake) {
            Log.info("developer disk image already mounted")
            return
        }
        try download(progress: progress)
        progress("mounting developer disk image...")
        if usesCryptex {
            try installCryptex(adapter: adapter, handshake: handshake)
        } else {
            try mountPersonalized(adapter: adapter, handshake: handshake)
        }
        Log.info("developer disk image mounted")
    }

    private static func isMounted(adapter: OpaquePointer, handshake: OpaquePointer) throws -> Bool {
        if usesCryptex {
            var installed: UnsafeMutablePointer<InstalledCryptexC>?
            if let err = cryptexd_installed_ddi(adapter, handshake, &installed) {
                let msg = err.pointee.message.map { String(cString: $0) } ?? "?"
                idevice_error_free(err)
                Log.info("cryptex query failed (\(msg)), asking the image mounter instead")
            } else {
                defer { cryptexd_free_installed_cryptex(installed) }
                if installed != nil { return true }
            }
        }

        var client: OpaquePointer?
        try check(image_mounter_connect_rsd(adapter, handshake, &client), "couldn't reach the image mounter")
        defer { image_mounter_free(client) }

        var devices: UnsafeMutablePointer<plist_t?>?
        var count = 0
        try check(image_mounter_copy_devices(client, &devices, &count), "couldn't list mounted images")
        if let devices {
            for i in 0..<count { plist_free(devices[i]) }
            idevice_data_free(UnsafeMutableRawPointer(devices).assumingMemoryBound(to: UInt8.self),
                              UInt(count * MemoryLayout<plist_t?>.stride))
        }
        return count > 0
    }

    // MARK: download

    private static func download(progress: (String) -> Void) throws {
        if FileManager.default.fileExists(atPath: doneMarker.path) { return }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        for (i, name) in fileNames.enumerated() {
            progress("downloading developer image (\(i + 1)/\(fileNames.count))...")
            try fetch(URL(string: source + folder + "/" + name)!, to: dir.appendingPathComponent(name))
        }
        FileManager.default.createFile(atPath: doneMarker.path, contents: Data())
    }

    private static func fetch(_ url: URL, to dest: URL) throws {
        let sem = DispatchSemaphore(value: 0)
        var failure: Error?
        URLSession.shared.downloadTask(with: url) { tmp, response, error in
            defer { sem.signal() }
            if let error { failure = error; return }
            guard let tmp, let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
                failure = PhoneError("download failed (\((response as? HTTPURLResponse)?.statusCode ?? 0)) for \(url.lastPathComponent)")
                return
            }
            do {
                try? FileManager.default.removeItem(at: dest)
                try FileManager.default.moveItem(at: tmp, to: dest)
            } catch { failure = error }
        }.resume()
        sem.wait()
        if let failure { throw failure }
    }

    // MARK: mount

    private static func installCryptex(adapter: OpaquePointer, handshake: OpaquePointer) throws {
        var assets: OpaquePointer?
        try check(cryptex1_assets_load(dir.path, &assets), "developer image files are unreadable")
        defer { cryptex1_assets_free(assets) }
        try check(cryptexd_install_ddi(adapter, handshake, assets, nil), "couldn't install the developer image")
    }

    private static func mountPersonalized(adapter: OpaquePointer, handshake: OpaquePointer) throws {
        let image = try Data(contentsOf: dir.appendingPathComponent("Image.dmg"), options: .alwaysMapped)
        let trust = try Data(contentsOf: dir.appendingPathComponent("Image.dmg.trustcache"), options: .alwaysMapped)
        let manifest = try Data(contentsOf: dir.appendingPathComponent("BuildManifest.plist"), options: .alwaysMapped)

        let chipID = try uniqueChipID(adapter: adapter, handshake: handshake)

        var client: OpaquePointer?
        try check(image_mounter_connect_rsd(adapter, handshake, &client), "couldn't reach the image mounter")
        defer { image_mounter_free(client) }

        let err = image.withUnsafeBytes { img in
            trust.withUnsafeBytes { tc in
                manifest.withUnsafeBytes { bm in
                    image_mounter_mount_personalized_rsd(
                        client, adapter, handshake,
                        img.bindMemory(to: UInt8.self).baseAddress, image.count,
                        tc.bindMemory(to: UInt8.self).baseAddress, trust.count,
                        bm.bindMemory(to: UInt8.self).baseAddress, manifest.count,
                        nil, chipID)
                }
            }
        }
        try check(err, "couldn't mount the developer image")
    }

    private static func uniqueChipID(adapter: OpaquePointer, handshake: OpaquePointer) throws -> UInt64 {
        var lockdown: OpaquePointer?
        try check(lockdownd_connect_rsd(adapter, handshake, &lockdown), "couldn't reach lockdownd")
        defer { lockdownd_client_free(lockdown) }
        var value: plist_t?
        try check(lockdownd_get_value(lockdown, "UniqueChipID", nil, &value), "couldn't read the chip id")
        defer { plist_free(value) }
        var id: UInt64 = 0
        plist_get_uint_val(value, &id)
        guard id != 0 else { throw PhoneError("chip id came back empty") }
        return id
    }
}
