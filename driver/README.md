# Bredvid display driver (spike)

Bredvid's own Windows display driver: a UMDF IddCx driver that creates a virtual monitor for
each connected tablet or phone and hands every frame Windows composes for it straight to
`bredvid-host`, without Desktop Duplication. It exists to find out whether DRM video (F1 TV in
Edge, PlayReady) reaches the tablet: that video is black in every Windows capture API
(Desktop Duplication, GDI, Windows Graphics Capture), but Super Display shows it because its
own IddCx driver reads the frames out of the IddCx swap chain. This driver does the same.

Status: a spike on the `display-driver` branch. The default host (VDD + Desktop Duplication)
is unchanged; only `bredvid-host --capture idd` uses this driver. The tray app and the
installer don't know about it yet. Owner's test steps: [`TESTING.txt`](TESTING.txt).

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
| Monitor EDID | manufacturer `BVD`, name `Bredvid` |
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
   only because no verb left takes a handle value from the caller (point 4).
3. **`IOCTL_CREATE_NAMED_RING` (`0xB10`, `CAP_NAMED_RING`).** Rubylight's host creates the
   frame ring's textures, header section and event and duplicates the handles into the
   driver's WUDFHost. A standard user can't: WUDFHost runs as LocalService, so
   `OpenProcess(PROCESS_DUP_HANDLE)` is denied, and a user outside session 0 can't create a
   section in the `Global\` namespace. So the driver creates the ring itself
   (`driver/src/named_ring.rs`): it makes the section, the event and the keyed-mutex
   textures on the adapter the host names (the GPU that renders the monitor, from
   `IOCTL_QUERY_MONITOR`), as named objects `Global\BredvidDisplay-<random nonce>-header`,
   `-event`, `-slot<n>`, each with the security descriptor
   `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGWGX;;;IU)`: interactive users may open them but not
   change their DACL or owner (`GX` is what gives the event `SYNCHRONIZE`). WUDFHost runs in
   session 0, where `Global\` needs no privilege. It initialises the header as a host would
   and hands the objects straight to `RingHandles` and `Monitor::set_ring`, so the swap-chain
   worker and the keyed-mutex hand-over are exactly Rubylight's. The reply carries the nonce; the host opens the objects by name
   (`OpenFileMapping`, `OpenEvent`, `ID3D11Device1::OpenSharedResourceByName`).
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

Nothing else in the driver changed. Without the hardware cursor code IddCx never gets hardware
cursor caps, so Windows draws the pointer into the frames.

## How frames reach the host

1. `bredvid-host --capture idd` opens the control interface (`CM_Get_Device_Interface_List`
   for the GUID) and checks `IOCTL_GET_INFO` (magic, protocol, `CAP_NAMED_RING`).
2. Per session: `IOCTL_ADD` at the device's size and refresh rate (the session key is a hash
   of the device ID), then `IOCTL_QUERY_MONITOR` until Windows has assigned a swap chain and
   the driver reports the render GPU. All of this happens before STREAM_START, so a missing
   or failing driver refuses the connection with a reason the tablet shows.
3. The capture thread creates its D3D11 device on the render GPU, has the driver create a
   4-slot named ring there and opens it by name.
4. The driver copies each IddCx frame into a free slot (keyed mutex key 0), releases it with
   key 1, publishes it in the header and sets the event. The host takes the newest published
   slot with key 1, copies it into the video processor's input and releases it with key 0.
   Then it is the same NV12 conversion and Media Foundation encoder as Desktop Duplication,
   including the 1 fps idle refresh.
5. `IOCTL_HEARTBEAT` every second keeps the monitor alive (the driver reaps a silent owner's
   monitors after 10 s, and all of them when its last handle closes); `IOCTL_REMOVE` when the
   session ends unplugs it.

## Build

GitHub Actions builds it: [`.github/workflows/driver.yml`](../.github/workflows/driver.yml)
runs on pull requests and pushes to `main` that touch `driver/**` (or by hand), on `windows-2022`
(which has the WDK 10.0.26100 that matches its SDK), with LLVM for bindgen and the pinned
`1.98.1-x86_64-pc-windows-msvc` toolchain. It builds the **unsigned** package, checks the DLL
is not linked with `/INTEGRITYCHECK`, and uploads the artifact `bredvid-display-<sha>`: the
package, `install-local.ps1`, `nefconc.exe` (NefCon v1.21.1, checked by sha256),
`TESTING.txt`, this README and the licenses.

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
run elevated on the PC:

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
  the PC. `install-local.ps1` checks for them first, installs nothing and says why.
- Windows 11 23H2 (build 22631) or later: the driver needs IddCx 1.10.
- Rubylight verified it on Windows 26200 with Memory Integrity on. Bredvid's copy has not run
  on any PC yet.

`install-local.ps1 -Uninstall` removes the device, every package and the certificate.

## Known gaps (spike)

- Protected content may still be black if Windows wants output protection (OPM/HDCP) from the
  display: the driver has no `EvtIddCxMonitorOPM*` callbacks. That is what the test finds out.
- Any interactive user on the PC may open the control device and the frame-ring objects (the
  `IU` grant). On the device that only reaches the caller's own monitors, but another
  logged-on user (fast user switching, RDP) could open this user's ring and read its frames:
  the names are random but `\BaseNamedObjects` lists them. Narrowing the ring objects to the
  requesting user (its SID via `WdfRequestImpersonate`) comes before the driver is the
  default.
- The monitor is always called "Bredvid" (one EDID name for every device).
- If Windows shows the display at another size than asked, the session ends after 3 s with a
  message instead of following the new size; HDR on the display ends it too.
