# Bredvid

Use an Android tablet or phone as an extra monitor for your PC, over USB or Wi-Fi, similar to Super Display.

**Status:** milestone 1, a spike. Windows host, display only (touch and pen come later).

```
Virtual Display Driver ──> bredvid-host (Desktop Duplication + the GPU's H.264 encoder) ──TCP──> Android app (MediaCodec)
```

- `host/`: Rust, no ffmpeg. Finds the virtual monitor, captures it with Desktop Duplication, converts and encodes it on the GPU (Media Foundation), and streams H.264 to up to four devices at once, each on its own virtual display (see [Several devices](#several-devices)).
- `host-ui/`: Bredvid for Windows, the tray app (`bredvid.exe`, Tauri 2) around the host library.
- `android/`: Kotlin, no dependencies. Decodes the stream full-screen with low-latency MediaCodec.
- `installer/`: the Windows installer (Inno Setup), see [Install on Windows](#install-on-windows).
- `driver/`: spike, not used by default: Bredvid's own display driver (an IddCx driver renamed from Rubylight's, MIT OR Apache-2.0), which hands `bredvid-host --capture idd` its frames directly, to see whether DRM video that every capture API shows black reaches the tablet. Built by GitHub Actions and signed on the PC it's installed on; see [`driver/README.md`](driver/README.md).
- `web/`: the project's web page. Static files, no build step; preview it with `python3 -m http.server --directory web`. The two window screenshots in `web/img/` are `host-ui/frontend` opened as `index.html?fixture=streaming` at 1000×780 (2x scale), once dark and once light. Capture them from a copy whose `fixtures/streaming.json` has the PC's name and address replaced (`STUDY-PC`, `192.168.1.10`), so the real ones aren't published.
- Wire protocol: [`host/src/protocol.rs`](host/src/protocol.rs); pairing rules: [`host/src/pairing.rs`](host/src/pairing.rs).

## Install on Windows

`bredvid-setup-<version>.exe` sets up the PC side in one go, with one UAC prompt (it needs administrator rights for the driver and the firewall):

- **Bredvid** (the tray app) and `bredvid-host.exe` (the console host, for diagnostics) in `C:\Program Files\Bredvid`, with adb next to them for USB, so there's nothing else to install.
- **The Virtual Display Driver** (26.12.3), silently, if no VDD device exists yet. A VDD you already have is left as it is, whatever its version. Setup adds the driver's publisher (SignPath Foundation) to the computer's Trusted Publishers so Windows doesn't ask, then installs the driver with nefcon. If that fails, Bredvid is still installed and Setup tells you how to install the driver yourself.
- **VDD's settings file** with common tablet and phone resolutions added. When Setup installs the driver, the file (and the driver's logs) live in `C:\ProgramData\Bredvid\Display`, set through VDD's `VDDPATH` registry value, so nothing named VirtualDisplayDriver appears on `C:\`. A VDD you had before keeps its own place (`C:\VirtualDisplayDriver` or wherever `VDDPATH` points), and an existing settings file is never replaced. Setup lets local users change that file and its folder, so Bredvid can add your device's resolution without asking for administrator rights.
- **Windows Firewall rules** that let devices on private and work (domain) networks reach Bredvid (TCP and UDP, port 7373 by default). On a public network Windows asks as usual.
- A Start menu shortcut, a desktop shortcut if you tick it, and **Launch Bredvid** on the last page (it runs as you, not as administrator). Start with Windows is a setting inside Bredvid.

Windows SmartScreen warns "Windows protected your PC" because Bredvid isn't code-signed yet: click **More info**, then **Run anyway**. Bredvid's window needs the WebView2 runtime, which is built into Windows 11 and current Windows 10; Setup doesn't install it.

**Upgrade:** run the newer Setup. It closes Bredvid (and the adb it started) first and keeps your settings, paired devices and driver.

**Uninstall:** Settings → Apps → Bredvid → Uninstall. It closes Bredvid and removes the program, its shortcuts, the firewall rules and the start-with-Windows entry, then asks whether to remove the Virtual Display Driver too (No unless you choose Yes). It leaves `%APPDATA%\Bredvid` (settings, paired devices, log: delete that folder to forget every device) and the driver with its settings if you kept it. Removing the driver also removes `C:\ProgramData\Bredvid\Display`; a settings file in another folder stays.

**Silent:** `bredvid-setup-<version>.exe /VERYSILENT /SUPPRESSMSGBOXES /LOG=setup.log`; uninstall with `"C:\Program Files\Bredvid\unins000.exe" /VERYSILENT` (add `/REMOVEVDD=yes` to remove the driver too). Setup always writes a log to `%TEMP%` ("Setup Log <date> #<n>.txt", including the driver step); nefcon's own log is `C:\Program Files\Bredvid\driver\nefcon-install.log`.

**Building it** (on Linux, no Windows needed): build the two Windows exes first (`host-ui/build-windows.sh` for `bredvid.exe`, and `bredvid-host.exe` for `x86_64-pc-windows-gnullvm`), then run `installer/build-installer.sh`. It downloads the dependencies pinned in `installer/deps.lock` (VDD, nefcon, Android platform-tools, Inno Setup, portable Wine; each checked against its sha256), sets up Wine with Inno Setup 6 under `/mnt/tank/toolchains/bredvid-installer` the first time, compiles `installer/bredvid.iss` and writes `installer/out/bredvid-setup-<version>.exe`. `--ui`, `--host` and `--version` override the defaults; `--help` lists everything. The bundled programs' licenses are in `installer/THIRD-PARTY-NOTICES.txt`, which Setup installs next to Bredvid.

## Windows host

The steps for running the host from source, without the installer:

1. Install the [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases): run Virtual Driver Control as administrator, choose **Install Driver**, and set the display count to 1 (the host adds displays when more devices connect).
2. In **Settings → System → Display**, place the virtual display next to your main screen. Its resolution is set for you when a device connects (see [Automatic resolution](#automatic-resolution)).
3. For USB, install the Android platform tools (Wi-Fi needs nothing):

   ```powershell
   winget install Google.PlatformTools
   ```

4. Run the host:

   ```powershell
   cd host
   cargo run --release -- --list   # the VDD display is marked [virtual]
   cargo run --release
   ```

   For Wi-Fi, allow it through the firewall when Windows asks. `--help` lists the options (port, encoder, bitrate, fps, display). `--encoder nvenc` or `--encoder x264` use the older ffmpeg pipeline instead, which needs ffmpeg on the PATH.

### Automatic resolution

When a device connects and the virtual display isn't its size, the host makes them match before it streams. If Windows already offers the device's resolution for the virtual display, it switches to it (the display keeps that resolution afterwards). If not, it first adds the mode to the Virtual Display Driver's `vdd_settings.xml` (in the folder VDD's `VDDPATH` registry value points to: `C:\ProgramData\Bredvid\Display` when Bredvid's Setup installed the driver, otherwise usually `C:\VirtualDisplayDriver`; only a `<resolution>` entry is added, the rest of the file stays as it is) and reloads the driver, which takes the virtual display away for a moment. Your screens may go dark briefly while Windows switches. If only administrators may write to that folder, Windows asks once (a UAC prompt) to let Bredvid add the mode, and the tablet says so: allow it, then connect again. If anything else goes wrong, the host streams at the current size as before and the log says why. To turn it off, switch off **Match the device's resolution** in the tray app's settings, or start `bredvid-host` with `--keep-resolution`.

### Several devices

Up to four devices can stream at once, and each gets a virtual display of its own, so the desktop extends onto all of them. A device gets the same display as last time, so it comes back where you put it (the host keeps which device had which in `displays.json`, next to `pairing.json`). When every virtual display is in use, the host raises `<monitors><count>` in VDD's `vdd_settings.xml` and reloads the driver. So the first time a second device connects, every screen on a virtual display, the first device's too, may go dark for a moment while the driver adds one; the first device keeps streaming, or reconnects by itself. Windows usually puts the new display to the right of the others: arrange them in **Settings → System → Display**. If only administrators may write to the settings file, Windows asks once to let Bredvid add a display, and the device says so: allow it, then connect again. If the driver can't add one, the new device is turned away with a message that says why; disconnect a device, or add a display in Virtual Driver Control. A fifth device is turned away with a message; disconnect one first. The same device connecting again (say, Wi-Fi and then USB) replaces its own stream. Bredvid never removes a display it added; lower the count in Virtual Driver Control if you want fewer. With `--output A:O` the console host captures that one display, and the newest device takes over, as before.

## Bredvid for Windows (tray app)

`bredvid.exe` (in `host-ui/`) is the same host with a window and a tray icon instead of a console. `bredvid-host.exe` (in `host/`) stays the console program with the flags above; both use port 7373, so run one at a time (the tray app keeps retrying and says so in its window while the port is taken).

- It lives in the tray: closing the window hides it; **Quit** is in the tray menu, along with the current status and **Disconnect** (**Disconnect all** while several devices stream). Left-click the icon to open the window. A second launch just opens the running one.
- When a device on the network asks to pair, the window pops up with the code.
- **Disconnect** (or forgetting a device that's streaming) tells the tablet, which goes back to its start screen instead of reconnecting. With several devices, each has its own **Disconnect** in the window.
- Settings (bitrate, frame rate, match the device's resolution, connect on USB, start with Windows) are saved in `%APPDATA%\Bredvid\settings.json`, next to `pairing.json`. Start with Windows launches it hidden in the tray (`bredvid.exe --minimized`).
- Its log is `%APPDATA%\Bredvid\bredvid.log` (the previous run's is `bredvid.old.log`): the lines `bredvid-host` would print.
- The window shows your displays as Windows arranges them, with each device's display lit and where it sits ("Now: right of display 2"; move it in Windows' display settings), one line on what's happening with the one thing to do about it (Disconnect, open display settings when the sizes still don't match, get the Virtual Display Driver), the live bitrate, the paired devices with **Forget**, and the settings. It follows Windows' light or dark mode.
- Needs Windows 10 or later with the WebView2 runtime (built into Windows 11 and current Windows 10).
- The window's font is [Mona Sans](https://github.com/github/mona-sans) (SIL Open Font License 1.1, `host-ui/frontend/fonts/OFL.txt`).

Building it (cross-compiled from Linux with llvm-mingw; one exe that needs only system DLLs): `host-ui/build-windows.sh`. Details: `plan/host-ui.md`.

## Android app

```powershell
cd android
./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

- **USB:** turn on USB debugging on the tablet and have adb on the PC (`winget install Google.PlatformTools`). With the host running, plugging the tablet in opens Bredvid and connects over the cable on its own; the first time, allow USB debugging for the PC on the tablet's screen. If the tablet was streaming over Wi-Fi, it switches to USB. (By hand: `adb reverse tcp:7373 tcp:7373`, then type `127.0.0.1` into the app's address field.)
- **Wi-Fi:** with the host running on a PC in the same network, the app finds that PC and connects to it on launch if it's the only one. The first time, the PC asks for pairing (see below).

What the app shows:

- **Start screen:** "Looking for your PC…" until a PC answers. If it can't connect by itself (more than one PC, or after you went back), it lists the PCs, each marked "paired" or "asks for a code once": tap the one to use. Under the list is a field for typing the PC's address (`host` or `host:port`). The corner shows what the tablet tells the PC about itself: its name, size and refresh rate.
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

## Testing without a tablet or VDD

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
