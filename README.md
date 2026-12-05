# Bredvid

Use an Android tablet or phone as an extra monitor for your PC, over USB or Wi-Fi, similar to Super Display.

**Status:** milestone 1, a spike. Windows host, display only (touch and pen come later).

```
Virtual Display Driver ──> bredvid-host (Desktop Duplication + the GPU's H.264 encoder) ──TCP──> Android app (MediaCodec)
```

- `host/`: Rust, no ffmpeg. Finds the virtual monitor, captures it with Desktop Duplication, converts and encodes it on the GPU (Media Foundation), and streams H.264 to one client at a time (a new connection takes over).
- `android/`: Kotlin, no dependencies. Decodes the stream full-screen with low-latency MediaCodec.
- Wire protocol: [`host/src/protocol.rs`](host/src/protocol.rs).

## Windows host

1. Install the [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases): run Virtual Driver Control as administrator, choose **Install Driver**, and set the display count to 1.
2. In **Settings → System → Display**, set the virtual display to the device's resolution (Galaxy Tab S6: 2560×1600) and place it next to your main screen.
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

## Android app

```powershell
cd android
./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

- **USB:** turn on USB debugging on the tablet and have adb on the PC (`winget install Google.PlatformTools`). With the host running, plugging the tablet in opens Bredvid and connects over the cable on its own; the first time, allow USB debugging for the PC on the tablet's screen. If the tablet was streaming over Wi-Fi, it switches to USB. (By hand: `adb reverse tcp:7373 tcp:7373`, then connect to `127.0.0.1`.)
- **Wi-Fi:** with the host running on a PC in the same network, the app lists that PC and connects to it on launch if it's the only one. You can also type the PC's IP address.

Tap the picture to show fps, bitrate and decode time. The host only sends frames when the screen changes, so fps drops when nothing moves. Back disconnects.

## Testing without a tablet or VDD

The test pattern still uses ffmpeg (`testsrc2`), so it needs ffmpeg on the PATH.

```powershell
cd host
cargo run -- --test        # streams a test pattern instead of the desktop; works on any OS
cargo run --example probe -- 127.0.0.1:7373 2560x1600 300 out.h264   # a client that saves the stream
```
