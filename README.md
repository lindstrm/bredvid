# Bredvid

Use an Android tablet or phone as an extra monitor for your PC, over USB or Wi-Fi, similar to Super Display.

**Status:** 0.2.0 ([download](https://github.com/lindstrm/bredvid/releases/latest)). Windows host, display only (touch and pen come later).

```
Bredvid display driver ──> bredvid-host (the GPU's H.264 encoder) ──TCP──> Android app (MediaCodec)
```

- `host/`: Rust, no ffmpeg. Has Bredvid's display driver make a display for each device that connects, takes that display's frames from the driver, converts and encodes them on the GPU (Media Foundation), and streams H.264 to up to four devices at once (see [Several devices](#several-devices)).
- `host-ui/`: Bredvid for Windows, the tray app (`bredvid.exe`, Tauri 2) around the host library.
- `android/`: Kotlin, no dependencies. Decodes the stream full-screen with low-latency MediaCodec.
- `installer/`: the Windows installer (Inno Setup), see [Install on Windows](#install-on-windows).
- `driver/`: Bredvid's display driver, an IddCx driver renamed from Rubylight's (MIT OR Apache-2.0), built by GitHub Actions and signed on the PC it's installed on; see [The display driver](#the-display-driver) and [`driver/README.md`](driver/README.md).
- `web/`: the project's web page. Static files, no build step; preview it with `python3 -m http.server --directory web`. The two window screenshots in `web/img/` are `host-ui/frontend` opened as `index.html?fixture=streaming` at 1000×780 (2x scale), once dark and once light. The fixtures use a made-up PC (`STUDY-PC`, `192.168.1.10`), so no real name or address is published. `web/img/og.png` is the link preview: the page's brand, headline and desk drawing rendered at 1200×630 in the dark theme, so remake it the same way if the design changes.
- Wire protocol: [`host/src/protocol.rs`](host/src/protocol.rs); pairing rules: [`host/src/pairing.rs`](host/src/pairing.rs).

## Install on Windows

`bredvid-setup-<version>.exe` (from [Releases](https://github.com/lindstrm/bredvid/releases/latest)) sets up the PC side in one go, with one UAC prompt (it needs administrator rights for the driver and the firewall). It needs Windows 11 23H2 or later:

- **Bredvid** (the tray app) and `bredvid-host.exe` (the console host, for diagnostics) in `C:\Program Files\Bredvid`, with adb next to them for USB, so there's nothing else to install.
- **Bredvid's display driver**, the part that makes the extra display your tablet shows. Setup installs it silently in the background (see [The display driver](#the-display-driver) for how it gets signed). If Windows refuses it (Smart App Control, S mode, an App Control policy) or the install fails, Setup says why and finishes anyway; Bredvid then has nothing to show until the driver is there, and its window says so.
- **Windows Firewall rules** that let devices on private and work (domain) networks reach Bredvid (TCP and UDP, port 7373 by default). On a public network Windows asks as usual.
- A Start menu shortcut, a desktop shortcut if you tick it, and **Launch Bredvid** on the last page (it runs as you, not as administrator). Start with Windows is a setting inside Bredvid.

Windows SmartScreen warns "Windows protected your PC" because Setup isn't code-signed yet: click **More info**, then **Run anyway**. Bredvid's window needs the WebView2 runtime, which is built into Windows 11; Setup doesn't install it.

**Upgrade:** run the newer Setup. It closes Bredvid (and the adb it started) first and keeps your settings and paired devices. An older Bredvid installed the [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) (VDD) and kept its settings in `C:\ProgramData\Bredvid\Display`; Bredvid doesn't use it any more, so Setup removes that driver, the SignPath certificate it trusted for it, and that folder. A VDD you installed yourself (its settings anywhere else, usually `C:\VirtualDisplayDriver`) is left alone: Bredvid no longer touches it, and its displays stay until you remove them in Virtual Driver Control.

**Uninstall:** Settings → Apps → Bredvid → Uninstall. It closes Bredvid and removes the program, its shortcuts, the firewall rules, the start-with-Windows entry and the display driver (the device, its package and the certificate Setup made for it). It leaves `%APPDATA%\Bredvid` (settings, paired devices, log: delete that folder to forget every device).

**Silent:** `bredvid-setup-<version>.exe /VERYSILENT /SUPPRESSMSGBOXES /LOG=setup.log`; uninstall with `"C:\Program Files\Bredvid\unins000.exe" /VERYSILENT`. Setup always writes a log to `%TEMP%` ("Setup Log <date> #<n>.txt"); the driver step's own output is in it, on the lines that start with `driver:`.

**Building it** (on Linux, no Windows needed): build the two Windows exes first (`host-ui/build-windows.sh` for `bredvid.exe`, and `bredvid-host.exe` for `x86_64-pc-windows-gnullvm`), then run `installer/build-installer.sh`. It downloads what `installer/deps.lock` pins (Android platform-tools, Inno Setup and portable Wine, and the display driver package, each checked against its sha256; the driver package is a zip of one GitHub Actions run of `driver.yml`, published as a pre-release asset so it downloads without signing in and doesn't expire like the run's artifact), sets up Wine with Inno Setup 6 under `/mnt/tank/toolchains/bredvid-installer` the first time, compiles `installer/bredvid.iss` and writes `installer/out/bredvid-setup-<version>.exe`. `deps.lock` says how to publish and pin a newer driver package; `--driver DIR` builds with an unzipped driver artifact instead. `--ui`, `--host` and `--version` override the other defaults; `--help` lists everything. The bundled programs' licenses are in `installer/THIRD-PARTY-NOTICES.txt`, which Setup installs next to Bredvid along with Bredvid's own license (`LICENSE.txt`).

## The display driver

Bredvid has its own Windows display driver ([`driver/`](driver/README.md)). When a device connects, Bredvid asks the driver for a display at exactly the device's resolution and refresh rate; Windows shows it as a monitor called "Bredvid", and the driver hands every frame Windows draws for it straight to Bredvid. When the device disconnects, the display goes away. So there are no idle virtual displays, no resolutions to set up, and nothing to switch while you work.

- **Protected video plays.** Because the frames come from the driver instead of a screen capture, video that Windows blacks out in captures (F1 TV in Edge, and other PlayReady streams) shows on the tablet.
- **Each device keeps its place.** Windows remembers a display's position per monitor, and the driver gives each device the same monitor identity every time (an EDID serial number and container ID derived from the device's ID), so put the tablet where you want it once (drag it in Bredvid's window, or in **Settings → System → Display**) and it comes back there, after a reboot too.
- **Needs** Windows 11 23H2 or later (the driver uses IddCx 1.10), and a PC that allows a driver signed on that PC: not S mode, Smart App Control off, no App Control (WDAC) policy against it.
- **How it gets signed:** Windows only installs a driver that is signed by a certificate it trusts, and Bredvid has no paid code-signing certificate. So Setup makes one on your PC: it creates a fresh self-signed certificate, signs the driver's catalog with it, adds the certificate to the computer's trusted roots and trusted publishers, and deletes the certificate's private key before it finishes. Nobody, Bredvid included, can sign anything else with it after that, and no other PC trusts it. Windows does not need test mode for this and Secure Boot stays on; Smart App Control, S mode and App Control policies accept only publishers they already know, which is why they refuse it. Uninstalling removes the certificate again.
- If Windows shows a device's display at another size than the device's (someone picked another resolution for it), Bredvid stops that stream after a few seconds with a message saying so, and the window offers **Open display settings**.
- **Only your own desktop is streamed.** The driver's displays and frames belong to the Windows user whose Bredvid asked for them. A display sits at the PC's screen, though, so if the PC switches to another Windows user (fast user switching), Bredvid stops streaming within a second with "Windows switched to another user; connect again when you're back", and turns devices away until you are. Devices still plugged in over USB then reconnect by themselves; over Wi-Fi, connect again from the tablet. Locking the PC (Win+L) doesn't stop it.

## Windows host

The steps for running the host from source, without the installer:

1. Install the display driver: run Setup once, or install a driver package from GitHub Actions by hand ([`driver/TESTING.txt`](driver/TESTING.txt)).
2. For USB, install the Android platform tools (Wi-Fi needs nothing):

   ```powershell
   winget install Google.PlatformTools
   ```

3. Run the host:

   ```powershell
   cd host
   cargo run --release -- --list   # displays the driver made are marked [bredvid]
   cargo run --release
   ```

   For Wi-Fi, allow it through the firewall when Windows asks. When a device connects, its display appears in **Settings → System → Display**; place it where you want it. `--help` lists the options (port, encoder, bitrate, fps). `--output A:O` streams an existing display instead (one from `--list`, through Desktop Duplication, one device at a time); only then do `--encoder nvenc` or `--encoder x264` work, the older ffmpeg pipeline, which needs ffmpeg on the PATH.

### Several devices

Up to four devices can stream at once, and each gets a display of its own from the driver, at its own resolution, so the desktop extends onto all of them. Windows usually puts a new display to the right of the others the first time; drag them where you want them in Bredvid's window (or in **Settings → System → Display**), and each device comes back where you put it. A fifth device is turned away with a message; disconnect one first. The same device connecting again (say, Wi-Fi and then USB) replaces its own stream. With `--output A:O` the console host streams that one display, and the newest device takes over, as before.

## Bredvid for Windows (tray app)

`bredvid.exe` (in `host-ui/`) is the same host with a window and a tray icon instead of a console. `bredvid-host.exe` (in `host/`) stays the console program with the flags above; both use port 7373, so run one at a time (the tray app keeps retrying and says so in its window while the port is taken).

- It lives in the tray: closing the window hides it; **Quit** is in the tray menu, along with the current status and **Disconnect** (**Disconnect all** while several devices stream). Left-click the icon to open the window. A second launch just opens the running one.
- When a device on the network asks to pair, the window pops up with the code.
- **Disconnect** (or forgetting a device that's streaming) tells the tablet, which goes back to its start screen instead of reconnecting. With several devices, each has its own **Disconnect** in the window.
- Settings (bitrate, frame rate, connect on USB, start with Windows) are saved in `%APPDATA%\Bredvid\settings.json`, next to `pairing.json`. Start with Windows launches it hidden in the tray (`bredvid.exe --minimized`).
- Its log is `%APPDATA%\Bredvid\bredvid.log` (the previous run's is `bredvid.old.log`): the lines `bredvid-host` would print.
- The window shows your displays as Windows arranges them, with each connected device's display lit and where it sits ("Now: right of display 2"), one line on what's happening with the one thing to do about it (Disconnect, open display settings, run Setup again when the driver is missing), the live bitrate, the paired devices with **Forget**, and the settings. The footer says whether Bredvid's display driver is ready or not installed. It follows Windows' light or dark mode.
- A device's display is drawn at the device's real size next to your monitors (the app sends its screen size in millimetres, the monitors' EDID gives theirs; a display from an older app is drawn at its pixel size). Drag it to another side of your monitors and Windows moves it there: it snaps level with a monitor's top, bottom or centre (its ends, above and below) when close, and never lands on another display. Windows remembers the arrangement, so the device comes back there.
- Needs Windows 11 23H2 or later for the display driver, and the WebView2 runtime (built into Windows 11).
- The window's font is [Mona Sans](https://github.com/github/mona-sans) (SIL Open Font License 1.1, `host-ui/frontend/fonts/OFL.txt`).

Building it (cross-compiled from Linux with llvm-mingw; one exe that needs only system DLLs): `host-ui/build-windows.sh`. Details: `plan/host-ui.md`.

## Android app

Install `bredvid-<version>.apk` from [Releases](https://github.com/lindstrm/bredvid/releases/latest) (Android 11 or later): open it on the device and allow installs from that app, or run `adb install bredvid-<version>.apk`. To build it yourself:

```powershell
cd android
./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

- **USB:** turn on USB debugging on the tablet and have adb on the PC (`winget install Google.PlatformTools`). With the host running, plugging the tablet in opens Bredvid and connects over the cable on its own; the first time, allow USB debugging for the PC on the tablet's screen. If the tablet was streaming over Wi-Fi, it switches to USB. After a switch to another Windows user and back, a tablet that's still plugged in reconnects the same way. (By hand: `adb reverse tcp:7373 tcp:7373`, then type `127.0.0.1` into the app's address field.)
- **Wi-Fi:** with the host running on a PC in the same network, the app finds that PC and connects to it on launch if it's the only one. The first time, the PC asks for pairing (see below).

What the app shows:

- **Start screen:** "Looking for your PC…" until a PC answers. If it can't connect by itself (more than one PC, or after you went back), it lists the PCs, each marked "paired" or "asks for a code once": tap the one to use. A PC on the other end of the USB cable comes first, marked "USB cable" instead of an address. Under the list is a field for typing the PC's address (`host` or `host:port`). The corner shows what the tablet tells the PC about itself: its name, size and refresh rate.
- **Connecting:** "Connecting to" the PC's name, with its address, the link (USB cable or Wi-Fi) and the size being asked for. **Cancel** goes back to the list.
- **The picture:** full screen, with nothing of the app over it. Tap it to show the PC's name, the link, the picture's size, fps, bitrate and decode time, and a **Disconnect** button; tap again to hide them. The host only sends frames when the screen changes, so fps drops when nothing moves. Back disconnects too.
- **When the stream drops** (the cable is pulled, Wi-Fi is lost), the app says why and looks for the PC again for 8 seconds, over USB first, then Wi-Fi. If nothing connects, the list comes back under that sentence.
- **When the stream is ended on the PC,** the app says so and doesn't reconnect by itself. An error from the PC is shown in the PC's own words, above the list.

The app's font is [Mona Sans](https://github.com/github/mona-sans) (SIL Open Font License 1.1; the license is in the APK as `assets/MonaSans-OFL.txt`, next to `MonaSans-SOURCE.txt`, which says where the font file came from).

## Pairing

The PC only streams to devices it has paired with, so nobody else on the network can watch your screen.

- **USB pairs by itself.** The first time the tablet connects over the cable, the PC gives it a key. From then on it can connect over Wi-Fi too, with no code.
- **Over Wi-Fi, the first time,** the tablet asks for a code and the host prints one, for example `Galaxy Tab S6 wants to pair: enter 482913 on it (valid for 2 minutes)`. Type it on the tablet, on the app's own keys (digits from a keyboard work too). The sixth digit sends the code; there's no OK to press. **Cancel** or Back returns to the list. Only one code is valid at a time, and after 5 wrong tries the PC refuses every code until that one expires: the tablet says so and its digit keys stop working, so cancel and connect again once the code has expired.
- **Unpair:** in the tray app, forget the device in its window. With the console host: close it, delete `pairing.json`, and start it again; that unpairs every device. The file is in `%APPDATA%\Bredvid\` on Windows and `~/.config/bredvid/` on Linux; the host prints its path when it starts.

Pairing decides who may connect; it doesn't encrypt the video. Use Bredvid on networks you trust.

## Testing without a tablet

The test pattern still uses ffmpeg (`testsrc2`), so it needs ffmpeg on the PATH.

```powershell
cd host
cargo run -- --test        # streams a test pattern instead of the desktop; works on any OS
cargo run --example probe -- 127.0.0.1:7373 2560x1600 300 out.h264   # a client that saves the stream
```

From `127.0.0.1` the probe counts as a USB device and pairs by itself. With `--test`, several probes can stream at once, each with its own `--device ID` and test pattern. To try Wi-Fi pairing, connect to the PC's LAN address and keep the key in a file:

```powershell
cargo run --example probe -- 192.168.1.10:7373 1280x800 120 out.h264 --device test --secret-file test.key               # the host prints a code
cargo run --example probe -- 192.168.1.10:7373 1280x800 120 out.h264 --device test --secret-file test.key --code 482913 # pairs, then streams
```

## License

Bredvid is free software under the [GNU General Public License v3.0](LICENSE) (GPL-3.0-only): you may use, change and share it, and anything you distribute that is built from it must be GPL-3.0 too, with its source.

The display driver in [`driver/`](driver/) is the exception: like the Rubylight driver it comes from, it is available under the MIT license or the Apache License 2.0, at your option ([`driver/NOTICE`](driver/NOTICE)). Mona Sans, the font in the tray app and the Android app, is under the SIL Open Font License 1.1.
