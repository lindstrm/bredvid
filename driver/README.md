# Bredvid display driver

Bredvid's own Windows display driver: a UMDF IddCx driver that creates a display for each
connected tablet or phone and hands every frame Windows composes for it straight to Bredvid
(`bredvid.exe` or `bredvid-host`), without a screen-capture API. Every Bredvid session streams
one: the display exists only while its device is connected, made at the device's exact
resolution and refresh rate, and removed when it leaves.

Because the frames come out of the IddCx swap chain, DRM video shows on the tablet. That video
(F1 TV in Edge, PlayReady) is black in every Windows capture API (Desktop Duplication, GDI,
Windows Graphics Capture); Super Display shows it because its own IddCx driver reads the swap
chain too. Tested 2026-12-06 on an RTX 4070 SUPER with a Galaxy Tab S6: 2560x1600 at 60 Hz,
F1 TV visible, no output-protection callbacks needed.

Bredvid Setup installs it (signed on the PC, see [the trick](#the-trick-signed-on-the-users-pc)).
Installing and testing the package by hand: [`TESTING.txt`](TESTING.txt).

## Credits

This is a renamed copy of [Rubylight](https://github.com/RamazanKara/Rubylight)'s
`rust/drivers/rubylight-vdisplay` and `rubylight-vdisplay-proto` by Ramazan Kara (commit
`a8929e5`), which are based on [punktfunk](https://github.com/unom/punktfunk)'s `pf-vdisplay`
and `pf-driver-proto` by Enrico Bühler. Both are MIT OR Apache-2.0
([`LICENSE-MIT`](LICENSE-MIT), [`LICENSE-APACHE`](LICENSE-APACHE), [`NOTICE`](NOTICE)).
Only those two directories were copied; the rest of Rubylight (GPL-3.0), including its host
side, was not, and Bredvid's host side (`host/src/idd.rs`) is written from the contract crate
and Rubylight's driver README. Almost all of the driver is their work: the IddCx adapter and
monitors, modes and EDID, the owner-scoped control plane and watchdog, the swap-chain worker,
the frame ring, sleep and device recovery, and the install-on-the-PC signing trick.

## Layout

- `bredvid-display/`: the driver's own cargo workspace (Windows, MSVC + WDK only).
  - `driver/`: the driver (cdylib `bredvid_display.dll`).
  - `wdk-iddcx/`: typed IddCx wrappers (from punktfunk).
  - `vendor/`: windows-drivers-rs 0.5.1 with IddCx bindings (`vendor/README.md`).
  - `bredvid_display.inx`: the INF template; `build-package.ps1` stamps it.
  - `build-package.ps1`, `driver-env.ps1`: build the package (`target\package`).
  - `install-local.ps1`: signs and installs a package on the PC it runs on (below).
- `bredvid-display-proto/`: the host-driver contract (IOCTLs, wire structs, frame ring,
  modes, EDID). Pure `no_std` Rust; `host/` uses it as a path dependency and its tests run on
  Linux (`cargo test` in that directory).

| | |
|---|---|
| Hardware ID | `Root\BredvidDisplay` |
| UMDF service | `BredvidDisplay` |
| Files | `bredvid_display.inf`, `bredvid_display.dll`, `bredvid_display.cat` |
| Control interface | `{b1ffb301-5738-4226-96c9-1653348bc4da}`, IOCTL functions `0xB00`-`0xB05`, `0xB07`-`0xB0B`, `0xB10` |
| Monitor EDID | manufacturer `BVD`, product 1 (`MONITOR\BVD0001`), name `Bredvid`, serial per device |
| Install state | `HKLM\SOFTWARE\Bredvid\Display` (`LocalSigner`) |
| Driver log tag, knobs | `[bvdd]`, `BVDD_DEBUG_LOG` etc., file `bvdd-driver.log` |

None of these collide with Rubylight, punktfunk, libvirtualdisplay or the Virtual Display
Driver (`Root\MttVDD`), so they can all be installed side by side.

## What Bredvid changed

1. **Identity.** Every name in the table above, the magics (`BVDD`, `BVDDRING`), the
   adapter's endpoint name ("Bredvid Display Adapter"), the INF strings, the self-signed
   certificate's subject and the install script's messages.
2. **Who may open the control device.** Rubylight's host is a service, so its INF admits only
   SYSTEM and administrators. Bredvid's host runs unelevated as the logged-in user, so the INF
   sets `HKR,,Security` to `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)`: interactive users get
   read and write, which `CreateFile(GENERIC_READ | GENERIC_WRITE)` and the
   `FILE_ANY_ACCESS` IOCTLs need. Network logons and other services stay out. That is safe
   only because no verb left takes a handle value from the caller (point 4) and every verb
   is scoped to the user who sent it (point 7).
3. **`IOCTL_CREATE_NAMED_RING` (`0xB10`, `CAP_NAMED_RING`).** Rubylight's host creates the
   frame ring's textures, header section and event and duplicates the handles into the
   driver's WUDFHost. A standard user can't: WUDFHost runs as LocalService, so
   `OpenProcess(PROCESS_DUP_HANDLE)` is denied, and a user outside session 0 can't create a
   section in the `Global\` namespace. So the driver creates the ring itself
   (`driver/src/named_ring.rs`): it makes the section, the event and the keyed-mutex
   textures on the adapter the host names (the GPU that renders the monitor, from
   `IOCTL_QUERY_MONITOR`), as named objects `Global\BredvidDisplay-<random nonce>-header`,
   `-event`, `-slot<n>`, each with the security descriptor
   `D:P(A;;GA;;;SY)(A;;GRGWGX;;;<SID>)`, where `<SID>` is the user who sent the request
   (point 7): only SYSTEM and that user may open them, and the user can't change their DACL
   or owner (`GX` is what gives the event `SYNCHRONIZE`). WUDFHost runs in session 0, where
   `Global\` needs no privilege. It initialises the header as a host would
   and hands the objects straight to `RingHandles` and `Monitor::set_ring`, so the swap-chain
   worker and the keyed-mutex hand-over are exactly Rubylight's. The reply carries the nonce;
   the host opens the objects by name (`OpenFileMapping`, `OpenEvent`, `ID3D11Device1::OpenSharedResourceByName`).
4. **No verb takes a handle from the caller.** Rubylight's `IOCTL_SET_FRAME_RING`,
   `IOCTL_SET_FENCE_RING` and `IOCTL_SET_HARDWARE_CURSOR` take raw handle values and adopt
   whatever they point to in WUDFHost. That was safe for Rubylight, whose device only SYSTEM
   and administrators can open and whose host duplicates real handles in. Here interactive
   users can open the device and can't duplicate handles in, so all those verbs could do is
   aim the driver at handles WUDFHost already holds (another monitor's ring), which it would
   then write into and close. Bredvid's host never used them, so they are gone, together with
   the fence ring and the hardware cursor code only they reached; their numbers answer
   `STATUS_NOT_SUPPORTED`. `IOCTL_ADD`'s reply no longer carries WUDFHost's pid, which
   Rubylight's host duplicated handles into, and the protocol version is 2.
5. **Build.** `driver/build.rs` no longer compiles Rubylight's VERSIONINFO resource: it came
   from a file outside the driver's directory and existed for SignPath. The version is the
   INF's `DriverVer`. The windows crate gets `Win32_Security_Authorization` and
   `Win32_Security_Cryptography` for the named ring.
6. **A device is the same monitor every time (`CAP_DEVICE_IDENTITY`).** Rubylight names a
   monitor after its connector slot (EDID serial = container ID = slot), so whichever device
   connects first is "monitor 1" to Windows. Bredvid's driver takes the EDID serial
   (`edid::session_serial`) and the container ID (`modes::session_container_guid`) from the
   ADD's 64-bit session key instead, which Bredvid's host derives from the device ID; the slot
   stays the connector index. The mode callbacks find a monitor by that serial (the newest,
   should a restarted host's monitor briefly overlap its predecessor's), and the mode history
   that lets a monitor return to an earlier size is kept per user and serial, so per device.
   Since the serial alone picks the monitor and the key is no secret (the driver log shows
   it), a live serial belongs to one user: an `IOCTL_ADD` whose key matches another user's
   live monitor is answered busy until that monitor departs. The host
   refuses a driver without the capability bit ("older than this Bredvid; run Bredvid Setup
   again"). See [a device's identity](#a-devices-identity-in-windows).
7. **Every request is scoped to the Windows user who sent it.** Rubylight scopes every verb to
   the calling process. Because the control device admits every interactive user, Bredvid's
   driver also reads which user sent each request, from the request itself: it calls
   `WdfRequestImpersonate`, opens the impersonated thread's token in the callback
   (`driver/src/caller.rs`) and reads the token's user SID once impersonation has ended. The
   INF allows it with `UmdfImpersonationLevel=Impersonation`, and the host's `CreateFile`
   grants it (no `SECURITY_SQOS_PRESENT`). The driver asks for that level only and opens the
   token as the client; a handle that grants less is refused. Nothing comes from the
   request's bytes, so a caller can't claim to be someone else. With that SID:
   - a monitor records the user whose `IOCTL_ADD` made it, and every later verb on it
     (`QUERY_MONITOR`, `HEARTBEAT`, `CREATE_NAMED_RING`, `REMOVE`, `UPDATE_MODES`, the ring
     clears, `CLEAR_ALL`) must come from the same process *and* the same user. A request that
     names a monitor another user added gets `STATUS_NOT_FOUND`, a recycled process id
     included, just as the same user's other processes do: nobody learns whether another
     user's monitor exists.
   - each named ring's objects admit SYSTEM and that user only (point 3). There is no
     administrators ACE: an elevated host of the same user is covered by the user's ACE, and
     an administrator can take the frames with privileges whatever the DACL says.
   - a request whose user can't be read is refused with `STATUS_ACCESS_DENIED` (fail closed),
     and the driver log says why. Of the verbs Bredvid's host sends, no other answer has that
     status. Only `IOCTL_GET_INFO`, which tells nothing about anyone, answers without a user.
     The host turns the refusal into "Bredvid's display driver refused the request: it
     couldn't confirm which Windows user sent it".

   The heartbeat reap is unchanged: a host that stops sending loses its monitors after 10 s,
   and all of them when its last handle closes. Nothing on the wire changed, so the protocol
   version stays 2.

Nothing else in the driver changed. Without the hardware cursor code IddCx never gets hardware
cursor caps, so Windows draws the pointer into the frames.

## How frames reach the host

1. When a device connects, the host opens the control interface
   (`CM_Get_Device_Interface_List` for the GUID) and checks `IOCTL_GET_INFO` (magic,
   protocol, `CAP_NAMED_RING`, `CAP_DEVICE_IDENTITY`). No interface: the device is refused
   with "Bredvid's display driver isn't installed; run Bredvid Setup again".
2. `IOCTL_ADD` at the device's size and refresh rate, keyed by a hash of the device ID, then
   `IOCTL_QUERY_MONITOR` until Windows has assigned a swap chain and the driver reports the
   render GPU. All of this happens before STREAM_START, so a missing or failing driver
   refuses the connection with a reason the tablet shows. The host then looks the new display
   up by its display path (the adapter LUID and target ID from the ADD reply) to learn its
   `\\.\DISPLAYn` name for the tray app.
3. The capture thread creates its D3D11 device on the render GPU, has the driver create a
   4-slot named ring there and opens it by name.
4. The driver copies each IddCx frame into a free slot (keyed mutex key 0), releases it with
   key 1, publishes it in the header and sets the event. The host takes the newest published
   slot with key 1, copies it into the video processor's input and releases it with key 0.
   Then it is the same NV12 conversion and Media Foundation encoder as before, including the
   1 fps idle refresh.
5. `IOCTL_HEARTBEAT` every second keeps the monitor alive (the driver reaps a silent owner's
   monitors after 10 s, and all of them when its last handle closes); `IOCTL_REMOVE` when the
   session ends unplugs it. The same device connecting again (Wi-Fi, then USB) replaces its
   own display.

## A device's identity in Windows

Windows remembers a display's position, scale, resolution and HDR setting per monitor, in its
display database (`HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers\Configuration` and
`Connectivity`, `MonitorDataStore`; scale in `HKCU\Control Panel\Desktop\PerMonitorSettings`).
Microsoft doesn't document the key format, but the key names are built from the monitor's EDID:
the manufacturer and product code, the serial number, the week and year of manufacture and the
EDID checksum (`BVD0001<serial>_<week>_<year>_<checksum>`, plus a hash). The device instance of
the monitor (`DISPLAY\BVD0001\...`) is tied to the container ID, and the IddCx documentation
asks for a connector index that stays the same across reboots.

So each of these is stable per device:

- **EDID serial:** 32 bits folded from the device's 64-bit key (a hash of its device ID), so it
  survives reconnects, a host restart and a reboot, and two devices differ.
- **The rest of the EDID:** the preferred timing is the device's mode and nothing else in it
  changes, so the same device asking for the same size gets a byte-identical EDID, checksum
  included.
- **Container ID:** from the same key, so Windows reuses the monitor's device instance instead
  of piling up "ghost" monitors.
- **Connector slot:** the host asks for slot `1 + key mod 15` (not exclusively), so a device
  usually lands on the same connector and target ID too; two devices that hash to the same
  slot at the same time get the lowest free one instead.

Prior art: Apollo's SudoVDA gives each client its own EDID serial and container ID but takes
the first free connector, and keeps a per-client arrangement that way, which is why the EDID
identity is the part that matters most. Not yet seen on Bredvid's own hardware: whether a device
that lands on another slot keeps its place.

## Build

GitHub Actions builds it: [`.github/workflows/driver.yml`](../.github/workflows/driver.yml)
runs on pull requests and on pushes to `main` that touch `driver/**` (or by hand), on
`windows-2022` (which has the WDK 10.0.26100 that matches its SDK), with LLVM for bindgen
and the pinned `1.98.1-x86_64-pc-windows-msvc` toolchain. It builds the **unsigned**
package, checks the DLL is not linked with `/INTEGRITYCHECK`, and uploads the artifact
`bredvid-display-<sha>`: the package, `install-local.ps1`, `nefconc.exe` (NefCon v1.21.1,
checked by sha256), `TESTING.txt`, this README and the licenses. The installer's build script
takes the package that one such run built, pinned by sha256 in `installer/deps.lock`.

On a Windows PC with Visual Studio Build Tools (x64 C++), WDK 10.0.26100 matching the SDK,
LLVM and rustup:

```powershell
cd driver\bredvid-display
.\build-package.ps1            # unsigned package in target\package
.\build-package.ps1 -TestSign  # or signed with a throwaway certificate kept in target\signing
```

The driver can't be built on Linux (wdk-sys runs bindgen against the WDK). The contract
crate's tests run anywhere: `cd driver/bredvid-display-proto && cargo test`.

## The trick: signed on the user's PC

A UMDF driver needs no Microsoft signature. Plug and Play installs a package whose catalog
chains to a certificate in the machine's `Root` store with its signer in `TrustedPublisher`,
and WUDFHost loads a DLL without an embedded signature as long as it is not linked with
`/INTEGRITYCHECK` (with it, WUDFHost fails with code 31; the vendored wdk-build leaves the
flag off for UMDF and `build-package.ps1` refuses a DLL that has it). So `install-local.ps1`,
run elevated on the PC (Bredvid Setup runs it, hidden):

1. creates a self-signed code-signing certificate with a non-exportable key in
   `LocalMachine\My`, signs the package's catalog with it, adds the certificate (public part
   only) to `Root` and `TrustedPublisher`, and deletes the key whatever happens;
2. installs the package (`pnputil /add-driver /install`) and creates the
   `Root\BredvidDisplay` device with `nefconc.exe` when there is none;
3. records the certificate's thumbprint in `HKLM\SOFTWARE\Bredvid\Display` (`LocalSigner`),
   deletes older packages and the previous install's certificate.

No test-signing mode, no Secure Boot change, no reboot, no paid certificate. Because the key
is gone before the script ends, the trusted certificate can sign nothing else, for Bredvid
or for anyone who breaks into it later; every PC trusts only its own certificate.

Limits:

- **Smart App Control, S mode and App Control for Business (WDAC)** refuse a driver signed on
  the PC. `install-local.ps1` checks for them first, installs nothing and says why (Setup
  shows that text and finishes without the driver).
- Windows 11 23H2 (build 22631) or later: the driver needs IddCx 1.10.
- Proven on the owner's PC (Windows 11, Secure Boot on, no test mode); Rubylight verified it
  on Windows 26200 with Memory Integrity on.

`install-local.ps1 -Uninstall` removes the device, every package and the certificate; Bredvid's
uninstaller runs it.

## Known gaps

- Any interactive user may still open the control device and add displays of their own (the
  INF's `IU` grant), but no longer reach another user's displays or frame rings (point 7).
  An IddCx display belongs to the console, though, so after a fast user switch a display the
  first user's host still keeps alive shows whoever is now at the console. The host guards
  against streaming that: once a second (with the heartbeat) it compares its own Windows
  session with `WTSGetActiveConsoleSessionId()` and ends the session when they differ
  ("Windows switched to another user; connect again when you're back"), and it refuses new
  sessions with the same words until its session is back at the console. So up to a second
  of the other user's desktop can still reach the tablet. Locking the PC keeps the session
  at the console and doesn't trip it. Not yet tried on hardware.
- The monitor is always called "Bredvid" (one EDID name for every device).
- If Windows shows the display at another size than the driver offered, the session ends after
  3 s with a message instead of following the new size; HDR on the display ends it too.
- Output protection (OPM/HDCP) callbacks are not implemented. PlayReady in Edge didn't ask for
  them; a player that insists on HDCP may still stay black.
