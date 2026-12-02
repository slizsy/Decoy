import AVFoundation
import CoreLocation

/// The fake location only lasts while our connection to the location service is
/// open, and iOS suspends apps a few seconds after you leave them. While a decoy
/// is active we hold two background modes: a silent audio loop (mixed with
/// other audio, so your music keeps playing) and background location updates.
final class KeepAlive: NSObject, CLLocationManagerDelegate {
    static let shared = KeepAlive()

    private var engine: AVAudioEngine?
    private let location = CLLocationManager()
    private(set) var active = false

    override init() {
        super.init()
        location.delegate = self
        location.desiredAccuracy = kCLLocationAccuracyThreeKilometers
        location.distanceFilter = CLLocationDistanceMax
        location.pausesLocationUpdatesAutomatically = false
        NotificationCenter.default.addObserver(
            self, selector: #selector(audioInterrupted(_:)),
            name: AVAudioSession.interruptionNotification, object: nil)
    }

    func start() {
        DispatchQueue.main.async {
            guard !self.active else { return }
            self.active = true
            self.startAudio()
            if self.location.authorizationStatus == .notDetermined {
                self.location.requestWhenInUseAuthorization()
            }
            self.location.allowsBackgroundLocationUpdates = true
            self.location.showsBackgroundLocationIndicator = true
            self.location.startUpdatingLocation()
            Log.info("background keep-alive on")
        }
    }

    func stop() {
        DispatchQueue.main.async {
            guard self.active else { return }
            self.active = false
            self.engine?.stop()
            self.engine = nil
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
            self.location.stopUpdatingLocation()
            self.location.allowsBackgroundLocationUpdates = false
            Log.info("background keep-alive off")
        }
    }

    private func startAudio() {
        do {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(.playback, options: [.mixWithOthers])
            try session.setActive(true)

            let engine = AVAudioEngine()
            let player = AVAudioPlayerNode()
            let format = engine.mainMixerNode.outputFormat(forBus: 0)
            engine.attach(player)
            engine.connect(player, to: engine.mainMixerNode, format: format)
            // one second of silence, looped forever
            let frames = AVAudioFrameCount(format.sampleRate)
            guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frames) else { return }
            buffer.frameLength = frames
            if let channels = buffer.floatChannelData {      // buffers aren't guaranteed to start zeroed
                for c in 0..<Int(format.channelCount) { channels[c].update(repeating: 0, count: Int(frames)) }
            }
            try engine.start()
            player.scheduleBuffer(buffer, at: nil, options: .loops)
            player.play()
            self.engine = engine
        } catch {
            Log.error("silent audio failed: \(error.localizedDescription)")
        }
    }

    @objc private func audioInterrupted(_ note: Notification) {
        guard active,
              let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
              AVAudioSession.InterruptionType(rawValue: raw) == .ended else { return }
        DispatchQueue.main.async {
            self.engine?.stop()
            self.engine = nil
            self.startAudio()
        }
    }

    func locationManager(_ manager: CLLocationManager, didUpdateLocations locations: [CLLocation]) {}
    func locationManager(_ manager: CLLocationManager, didFailWithError error: Error) {}
}
