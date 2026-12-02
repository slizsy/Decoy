# Decoy

Spoof your iPhone's location from your Windows PC, Mac or Linux computer, or from the iPhone itself. Click a map,
your phone goes there, and Find My believes it. Made by slizsy.

The desktop app talks to your phone over USB using Apple's own developer location tools, so
Find My, Maps, Weather, and everything else see the fake spot. It's a single native app written
in Rust: no Python, no installer, and no admin prompt.

## Features

- Click the map, search a place, or type exact coordinates to teleport
- Travel mode: draw a route and move along it at walk, run, bike, or drive speed
- GPS drift: a small realistic wobble so the position isn't perfectly still
- Saved spots you can jump back to in one click
- Schedule: move to a spot (or back to real GPS) at a date and time, once, daily, on weekdays
  or on weekends. Works on desktop and in the iPhone app
- Windows: keeps running in the system tray when you close the window, and can start with
  Windows, so the decoy and your schedule keep going
- iPhone tab: installs and sets up the iPhone app over USB (see below)
- Five themes (Signal, Midnight, Terminal, Mono, Daylight)
- Live Logs tab that shows every error and every call the UI makes

## Requirements

- An iPhone on iOS 17 or newer, with a USB cable
- **Windows 10 or 11** with the **Apple Devices** app from the Microsoft Store (or iTunes from
  apple.com). It installs Apple's USB service; without it Windows can't see the phone at all.
- **or a Mac** (macOS 11 or newer, Apple silicon or Intel).
- **or Linux** (x86_64 or ARM64) with `usbmuxd`, WebKitGTK 4.1 and libayatana-appindicator.
  The `.deb` pulls them in; for the `.tar.gz` on Debian/Ubuntu:
  `sudo apt install usbmuxd libwebkit2gtk-4.1-0 libayatana-appindicator3-1`.
- Windows on ARM is supported too. The Mac and Linux builds are newer and less tested than
  Windows x64.

## One-time phone setup

1. Plug the iPhone into the computer, unlock it, and tap **Trust**.
   - On Windows, open the **Apple Devices** app first so the Trust prompt appears.
2. On the phone: Settings > Privacy & Security > Developer Mode > on, then restart.
   - If the Developer Mode switch isn't there, connect once in Decoy (or open Xcode on a Mac)
     and check again.

## Get the app

Download from the [latest release](https://github.com/slizsy/Decoy/releases/latest):

| | File |
|---|---|
| Windows (most PCs) | `Decoy.exe` |
| Windows on ARM | `Decoy-windows-arm64.exe` |
| Mac (Apple silicon + Intel) | `Decoy-macos.zip` |
| Linux x86_64 | `decoy_<version>_amd64.deb` or `Decoy-linux-x86_64.tar.gz` |
| Linux ARM64 | `decoy_<version>_arm64.deb` or `Decoy-linux-arm64.tar.gz` |
| iPhone | `Decoy.ipa` (easiest installed from the desktop app's iPhone tab) |

- **Windows:** a single `Decoy.exe`. SmartScreen may warn on first run (it's unsigned): click
  **More info > Run anyway**.
- **Mac:** unzip to get `Decoy.app` and drag it into Applications. First launch needs a
  right-click > **Open**, because it isn't signed with a paid Apple certificate.

- **Linux:** `sudo apt install ./decoy_*.deb`, then open Decoy from your app menu (or run
  `decoy`). Or unpack the `.tar.gz` and run `./decoy`.

To build them yourself: Actions tab > **Build apps** > **Run workflow**; the files are under
**Artifacts**. Pushing a tag like `v2.1` builds them and attaches them all to a new release.

Click the status chip in the top right to connect. The first connect after each phone reboot
downloads (once) and mounts Apple's developer disk image, which takes a moment.

## Build from source

Needs [Rust](https://rustup.rs). On Windows also the Apple Devices app; on Linux the `-dev`
packages for WebKitGTK 4.1, GTK 3, ayatana-appindicator and D-Bus (see `.github/workflows/build.yml`).

```bash
git clone https://github.com/slizsy/decoy.git
cd decoy/desktop
cargo run --release
```

To have the iPhone tab install the iPhone app without picking a file, put a `Decoy.ipa` in
`ios/` before building; it gets baked into the exe. `cargo test` runs the unit tests, and
`Decoy --check` (debug build, phone plugged in) runs an end-to-end check against your phone:
connect, move to the Eiffel Tower for a few seconds, restore real GPS.

## iPhone app (no computer after setup)

Decoy also comes as an iPhone app that moves the phone's location **from the phone itself**.
It's the same interface as the desktop app. Instead of a computer reaching the phone over USB,
the phone reaches its own developer service through a loopback VPN.

**Easiest: let desktop Decoy do it.** Open Decoy on your Windows PC or Mac, plug the iPhone in
with a cable, and go to the **iPhone** tab (phone icon):

1. Type your Apple ID email and press **Install & set up**.
2. Enter your password (and the two-factor code Apple sends). It goes only to Apple, to sign
   the app. Tick *Remember it* to skip this next time; it's kept in Windows Credential Manager or
   the macOS Keychain.
3. Decoy signs and installs the iPhone app, creates the pairing file over USB (tap **Trust** on
   the phone when it asks), copies it into the app, and opens the app. The app imports the
   pairing file by itself.
4. On the phone, turn on **[LocalDevVPN](https://apps.apple.com/app/id6755608044)** (free) and
   tap the status chip.

With a free Apple ID the app stops opening after **7 days**: plug in and press Install again.
**Send pairing file only** redoes just the pairing step (after resetting the phone or changing
its passcode). Signing uses the open-source [isideload](https://github.com/nab138/isideload)
library, the same one [iloader](https://iloader.app) uses, and Apple's sign-in goes through a
public anisette server just like those tools.

You still need **Developer Mode** on (see [One-time phone setup](#one-time-phone-setup)) and
iOS 17.4 or newer.

**By hand instead:** install `Decoy.ipa` (from the **Build iPhone app** workflow on the Actions
tab, artifact `Decoy-ios`, or from a release) with [SideStore](https://sidestore.io) or AltStore.
Then plug into desktop Decoy and press **Send pairing file only**. A regular pairing file from
iloader / SideStore won't work: Decoy needs a *remote* pairing file, which is what desktop Decoy
makes.

**Using it:** turn on LocalDevVPN, open Decoy, then tap the status chip. The first connect after
each reboot downloads (once) and mounts Apple's developer disk image, which takes a moment.
After that it works like the desktop app.

Keep Decoy running in the background: the fake location ends when the app is closed. It keeps
itself alive with silent audio (mixed, so your music still plays) and the background location
indicator while a decoy is active or anything is scheduled. Tap **Restore real GPS** to stop.

**Why LocalDevVPN is a separate app:** an app can only carry its own VPN with Apple's Network
Extension permission, which free Apple IDs can't sign. With a paid Apple developer account it
could be built into Decoy; with a free one it can't, so LocalDevVPN stays a free App Store
download.

**Building the iPhone app yourself** needs a Mac with Xcode, Rust and [XcodeGen](https://github.com/yonaskolb/XcodeGen):

```
cd ios
./build-idevice.sh      # builds the idevice C library for iPhone into ios/vendor
sips -z 1024 1024 ../web/icon.png --out Decoy/Assets.xcassets/AppIcon.appiconset/icon-1024.png
xcodegen && open Decoy.xcodeproj
```

## Troubleshooting

Open the **Logs** tab first. It shows the actual error.

- **"no iPhone found":** plug it in with a cable, unlock it, and look for a Trust prompt.
  On Windows, make sure the **Apple Devices** app is installed and sees the phone.
- **"couldn't open the developer connection":** Developer Mode is off, or the phone is locked.
- **"couldn't mount / install the developer image":** check your internet connection (the image
  is downloaded once, and Apple signs it for your phone), then try again.
- **App window is blank (Windows):** you need the **WebView2 runtime**. It ships with Windows 11
  and recent Windows 10; otherwise grab it from Microsoft's Edge WebView2 page.
- **Map is blank:** the map loads from the internet. Check your connection.
- **iPhone tab: "the iPhone didn't accept the pairing":** the phone shows a Trust prompt while
  the pairing file is made. Keep it unlocked and tap **Trust** right away, then try again.
- **iPhone tab: "Apple ID sign-in failed":** check the email and password (a saved password is
  dropped after a failure). The Logs tab shows Apple's exact error.
- **iPhone: "that's a regular pairing file":** it came from iloader / SideStore. Use desktop
  Decoy's **Send pairing file only** instead.
- **iPhone: "couldn't open the tunnel":** LocalDevVPN must be on, the phone unlocked, and the
  pairing file current. The first try may happen before you've answered the Local Network
  prompt, so tap the chip again after allowing it.
- **iPhone: location snaps back:** iOS suspended the app. Leave it open in the background (don't
  swipe it away) and allow location access so the keep-alive can run.

## Project layout

```
desktop/                    the desktop app (Rust)
  src/main.rs               window (tao + wry), tray, IPC to the web UI, --check
  src/api.rs                every call the UI makes (same names as the iPhone app's Api.swift)
  src/device.rs             USB connection to the phone and location simulation (idevice)
  src/ddi.rs                downloads and mounts Apple's developer disk image
  src/setup.rs              iPhone tab: Apple ID signing + install (isideload), pairing, launch
  src/schedule.rs           scheduled moves
  src/store.rs, geo.rs      saved spots and settings, route math
  src/startup.rs, logs.rs   start with Windows, Logs tab buffer
web/                        the interface (HTML, CSS, JS), shared by desktop and iPhone
ios/                        the iPhone app: Swift host for web/, talking to the phone via idevice
  project.yml               XcodeGen project spec
  build-idevice.sh          builds the pinned idevice C library for iPhone
assets/                     app icons (Decoy.icns for Mac, Decoy.ico for Windows)
.github/workflows/build.yml builds Windows, Mac and Linux apps (with the .ipa inside)
packaging/                  Linux desktop entry
.github/workflows/ios.yml   builds the unsigned iPhone .ipa
```

## Credits

- [idevice](https://github.com/jkcoxson/idevice) (MIT) talks to the iPhone, on desktop and in the iPhone app
- [isideload](https://github.com/nab138/isideload) (MIT) signs and installs the iPhone app
- [tao](https://github.com/tauri-apps/tao), [wry](https://github.com/tauri-apps/wry) and
  [tray-icon](https://github.com/tauri-apps/tray-icon) provide the window, web view and tray
- [pymobiledevice3](https://github.com/doronz88/pymobiledevice3) powered the original Python version
- [StikDebug](https://github.com/StikDebug/StikDebug) showed the on-device approach (LocalDevVPN +
  Remote Pairing tunnel + on-device disk image mounting) the iPhone app follows
- [DeveloperDiskImage](https://github.com/doronz88/DeveloperDiskImage) hosts the disk images Decoy mounts
- [Leaflet](https://leafletjs.com/) and [OpenStreetMap](https://www.openstreetmap.org/copyright) power the map
- [Space Grotesk](https://fonts.google.com/specimen/Space+Grotesk) and [JetBrains Mono](https://www.jetbrains.com/lp/mono/) for type

## License

GPL-3.0, see [LICENSE](LICENSE).
