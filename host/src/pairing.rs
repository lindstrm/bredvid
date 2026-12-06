//! One-time pairing: which devices may connect over the network, and the
//! 6-digit code that lets a new one in. The protocol, the state machine and
//! its limits are written up in plan/pairing.md.
//!
//! - A device that proves it holds the secret this host gave it (`auth`) is
//!   let in, over USB or the LAN.
//! - A loopback peer (USB through `adb reverse`, or a local program) is
//!   trusted: without valid auth it gets a fresh secret and is let in, so
//!   plugging in once pairs the device for Wi-Fi as well.
//! - Anyone else on the LAN needs the code the host shows when they ask:
//!   one pending code at a time, tied to the device that asked, valid
//!   [`CODE_TTL`]. After [`MAX_WRONG_CODES`] wrong tries every code attempt
//!   is refused until it expires.

use crate::protocol::{from_hex, to_hex};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Domain separation for [`auth_tag`]; bump it if the formula changes.
pub const AUTH_CONTEXT: &[u8] = b"bredvid-auth-1";
pub const NONCE_LEN: usize = 16;
pub const SECRET_LEN: usize = 32;
pub const HOST_ID_LEN: usize = 16;
/// How long a pairing code stays valid.
pub const CODE_TTL: Duration = Duration::from_secs(120);
/// Wrong codes allowed per code; after that every code attempt is refused
/// until the code expires.
pub const MAX_WRONG_CODES: u32 = 5;
pub const FILE_NAME: &str = "pairing.json";
/// Longest device ID / name accepted from a client.
pub const MAX_DEVICE_ID: usize = 128;
const MAX_NAME: usize = 100;

/// `HMAC-SHA256(key = secret, "bredvid-auth-1" || nonce || utf8(device_id))`.
pub fn auth_tag(secret: &[u8], nonce: &[u8], device_id: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&auth_mac(secret, nonce, device_id).finalize().into_bytes());
    out
}

/// Checks a tag from [`auth_tag`] in constant time.
pub fn verify_auth(secret: &[u8], nonce: &[u8], device_id: &str, tag: &[u8]) -> bool {
    auth_mac(secret, nonce, device_id).verify_slice(tag).is_ok()
}

fn auth_mac(secret: &[u8], nonce: &[u8], device_id: &str) -> Hmac<Sha256> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret).expect("HMAC takes any key");
    mac.update(AUTH_CONTEXT);
    mac.update(nonce);
    mac.update(device_id.as_bytes());
    mac
}

/// Bytes from the OS's secure random source.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("the OS random source failed");
    b
}

/// Six uniformly random digits.
fn random_code() -> String {
    // 4294 × 10^6 is the largest multiple of 10^6 that fits a u32; rejecting
    // the rest keeps every code equally likely.
    loop {
        let n = u32::from_le_bytes(random_bytes());
        if n < 4_294_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

/// USB through `adb reverse` arrives from loopback, as does any local program.
pub fn is_trusted_peer(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Where pairing.json lives: `%APPDATA%\Bredvid` on Windows, otherwise
/// `$XDG_CONFIG_HOME/bredvid` or `~/.config/bredvid`.
pub fn config_dir() -> Option<PathBuf> {
    let var = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    if cfg!(windows) {
        var("APPDATA").map(|p| p.join("Bredvid"))
    } else {
        var("XDG_CONFIG_HOME")
            .map(|p| p.join("bredvid"))
            .or_else(|| var("HOME").map(|p| p.join(".config").join("bredvid")))
    }
}

pub fn default_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(FILE_NAME))
}

/// Time source, injectable so the code expiry can be tested.
pub trait Clock: Send + Sync {
    /// Monotonic time, for code expiry.
    fn now(&self) -> Instant;
    /// Wall-clock Unix seconds, for `paired_at` / `last_seen`.
    fn unix_secs(&self) -> u64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }
}

/// One paired device as stored in pairing.json.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Device {
    device_id: String,
    name: String,
    /// Hex, [`SECRET_LEN`] bytes.
    secret: String,
    paired_at: u64,
    last_seen: u64,
}

/// A paired device as the UI shows it (no secret).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PairedDevice {
    pub device_id: String,
    pub name: String,
    /// Unix seconds.
    pub paired_at: u64,
    /// Unix seconds of the last accepted connection.
    pub last_seen: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoreFile {
    host_id: String,
    #[serde(default)]
    devices: Vec<Device>,
}

/// The code waiting to be typed on a device.
struct Pending {
    device_id: String,
    name: String,
    code: String,
    expires: Instant,
    wrong: u32,
}

/// A code the host is showing, for the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingCode {
    pub device: String,
    pub code: String,
    pub expires_in: Duration,
}

/// What a client claims in its HELLO.
pub struct Request<'a> {
    pub device_id: &'a str,
    /// The device's display name (Build.MODEL on Android).
    pub name: &'a str,
    /// The nonce this connection's CHALLENGE carried.
    pub nonce: &'a [u8],
    pub auth: Option<&'a str>,
    pub pair_code: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// No code given: one was made (or re-shown) for this device.
    Unpaired,
    WrongCode,
    /// No valid code for this device; a new one was made if possible.
    Expired,
    /// Another device's code is still valid.
    Busy,
    /// Too many wrong codes; every code attempt is refused until it expires.
    Locked,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Unpaired => "unpaired",
            Reason::WrongCode => "wrong_code",
            Reason::Expired => "expired",
            Reason::Busy => "busy",
            Reason::Locked => "locked",
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    /// Let it stream. `new_secret` (hex) must be sent in PAIRED first.
    Accept { new_secret: Option<String> },
    /// Send PAIR_REQUIRED with `reason` and close. `show` is a code to show
    /// on the PC (new, or re-shown with the time it has left).
    Refuse {
        reason: Reason,
        show: Option<PendingCode>,
    },
}

/// The pairing store plus the pending code; shared by every connection.
pub struct Pairing {
    path: PathBuf,
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
}

struct State {
    file: StoreFile,
    pending: Option<Pending>,
}

impl Pairing {
    /// Loads `path`, creating it (with a new host ID) if it doesn't exist.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, String> {
        Self::with_clock(path, Arc::new(SystemClock))
    }

    pub fn with_clock(path: impl Into<PathBuf>, clock: Arc<dyn Clock>) -> Result<Self, String> {
        let path = path.into();
        let file = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<StoreFile>(&bytes)
                .ok()
                .filter(|f| from_hex(&f.host_id).is_some_and(|id| id.len() == HOST_ID_LEN))
                .ok_or_else(|| {
                    format!(
                        "{} is damaged; delete it to unpair every device and start over",
                        path.display()
                    )
                })?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let file = StoreFile {
                    host_id: to_hex(&random_bytes::<HOST_ID_LEN>()),
                    devices: Vec::new(),
                };
                write_atomic(&path, &file)
                    .map_err(|e| format!("can't create {}: {e}", path.display()))?;
                file
            }
            Err(e) => return Err(format!("can't read {}: {e}", path.display())),
        };
        Ok(Self {
            path,
            clock,
            state: Mutex::new(State {
                file,
                pending: None,
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn host_id(&self) -> String {
        self.lock().file.host_id.clone()
    }

    /// Paired devices, most recently seen first.
    pub fn devices(&self) -> Vec<PairedDevice> {
        let mut list: Vec<PairedDevice> = self
            .lock()
            .file
            .devices
            .iter()
            .map(|d| PairedDevice {
                device_id: d.device_id.clone(),
                name: d.name.clone(),
                paired_at: d.paired_at,
                last_seen: d.last_seen,
            })
            .collect();
        list.sort_by_key(|d| std::cmp::Reverse(d.last_seen));
        list
    }

    /// Unpairs a device: it needs USB or a code again. False if it wasn't paired.
    pub fn forget(&self, device_id: &str) -> Result<bool, String> {
        let mut st = self.lock();
        if !st.file.devices.iter().any(|d| d.device_id == device_id) {
            return Ok(false);
        }
        let mut next = st.file.clone();
        next.devices.retain(|d| d.device_id != device_id);
        self.save(&next)?;
        st.file = next;
        Ok(true)
    }

    /// The code currently waiting to be typed, if any.
    pub fn pending_code(&self) -> Option<PendingCode> {
        let now = self.clock.now();
        let st = self.lock();
        st.pending
            .as_ref()
            .filter(|p| now < p.expires)
            .map(|p| show(p, now))
    }

    /// Decides what to do with a HELLO from a peer (`trusted` = loopback).
    /// Errors only when a new secret couldn't be saved.
    pub fn decide(&self, req: &Request, trusted: bool) -> Result<Decision, String> {
        let now = self.clock.now();
        let mut st = self.lock();
        if st.pending.as_ref().is_some_and(|p| now >= p.expires) {
            st.pending = None;
        }

        if let Some(i) = self.authenticated(&st, req) {
            // Best effort: a failed write only loses last_seen.
            let mut next = st.file.clone();
            next.devices[i].last_seen = self.clock.unix_secs();
            next.devices[i].name = clean_name(req.name);
            if self.save(&next).is_ok() {
                st.file = next;
            }
            return Ok(Decision::Accept { new_secret: None });
        }

        if trusted {
            let secret = self.issue(&mut st, req)?;
            return Ok(Decision::Accept {
                new_secret: Some(secret),
            });
        }

        let refuse = |reason, show| Ok(Decision::Refuse { reason, show });
        match (req.pair_code, st.pending.as_mut()) {
            (Some(_), Some(p)) if p.wrong >= MAX_WRONG_CODES => refuse(Reason::Locked, None),
            (Some(_), Some(p)) if p.device_id != req.device_id => refuse(Reason::Busy, None),
            (Some(code), Some(p)) => {
                if same_code(code.trim(), &p.code) {
                    let secret = self.issue(&mut st, req)?;
                    Ok(Decision::Accept {
                        new_secret: Some(secret),
                    })
                } else {
                    p.wrong += 1;
                    refuse(Reason::WrongCode, None)
                }
            }
            // The code it had is gone (expired, or the host restarted): show a new one.
            (Some(_), None) => refuse(Reason::Expired, Some(self.new_code(&mut st, req, now))),
            (None, Some(p)) if p.device_id != req.device_id => refuse(Reason::Busy, None),
            (None, Some(p)) if p.wrong >= MAX_WRONG_CODES => refuse(Reason::Locked, None),
            // Asked again while its code is valid: show the same code again.
            (None, Some(p)) => refuse(Reason::Unpaired, Some(show(p, now))),
            (None, None) => refuse(Reason::Unpaired, Some(self.new_code(&mut st, req, now))),
        }
    }

    /// Index of the device if `req.auth` proves it holds its secret.
    fn authenticated(&self, st: &State, req: &Request) -> Option<usize> {
        let tag = from_hex(req.auth?)?;
        let i = st
            .file
            .devices
            .iter()
            .position(|d| d.device_id == req.device_id)?;
        let secret = from_hex(&st.file.devices[i].secret)?;
        verify_auth(&secret, req.nonce, req.device_id, &tag).then_some(i)
    }

    /// Makes and saves a new secret for the device, replacing any old one.
    fn issue(&self, st: &mut State, req: &Request) -> Result<String, String> {
        let secret = to_hex(&random_bytes::<SECRET_LEN>());
        let now = self.clock.unix_secs();
        let mut next = st.file.clone();
        next.devices.retain(|d| d.device_id != req.device_id);
        next.devices.push(Device {
            device_id: req.device_id.to_string(),
            name: clean_name(req.name),
            secret: secret.clone(),
            paired_at: now,
            last_seen: now,
        });
        self.save(&next)?;
        st.file = next;
        if st
            .pending
            .as_ref()
            .is_some_and(|p| p.device_id == req.device_id)
        {
            st.pending = None;
        }
        Ok(secret)
    }

    fn new_code(&self, st: &mut State, req: &Request, now: Instant) -> PendingCode {
        let p = st.pending.insert(Pending {
            device_id: req.device_id.to_string(),
            name: clean_name(req.name),
            code: random_code(),
            expires: now + CODE_TTL,
            wrong: 0,
        });
        show(p, now)
    }

    fn save(&self, file: &StoreFile) -> Result<(), String> {
        write_atomic(&self.path, file)
            .map_err(|e| format!("can't save {}: {e}", self.path.display()))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn show(p: &Pending, now: Instant) -> PendingCode {
    PendingCode {
        device: p.name.clone(),
        code: p.code.clone(),
        expires_in: p.expires.saturating_duration_since(now),
    }
}

/// A client-supplied name made safe to store and print: no control
/// characters, at most 100 characters, never empty.
pub fn clean_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    if name.trim().is_empty() {
        "A device".into()
    } else {
        name.trim().to_string()
    }
}

/// Compares two codes without bailing out at the first differing digit.
fn same_code(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Writes `file` to a temporary file next to `path`, then renames it over
/// `path`, so a crash never leaves half a file. Readable by the owner only
/// on Unix (it holds the secrets).
fn write_atomic(path: &Path, file: &StoreFile) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(FILE_NAME);
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let json = serde_json::to_vec_pretty(file).map_err(io::Error::other)?;
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut f = options.open(&tmp)?;
        f.write_all(&json)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Fixed vector shared with the Android app's unit test (PairingTest.kt)
    /// and plan/pairing.md: secret = bytes 0x00..=0x1f, nonce = bytes
    /// 0xa0..=0xaf, device_id = "3f2b9c1e-7d4a-4e8b-9a6f-0c1d2e3f4a5b".
    /// Also what Python's `hmac.new(secret, msg, hashlib.sha256)` gives.
    const VECTOR_AUTH: &str = "245cf35e61f6945095a14775053d99b85054d08c854410ca8279bbc735b3ec86";
    const VECTOR_DEVICE: &str = "3f2b9c1e-7d4a-4e8b-9a6f-0c1d2e3f4a5b";

    fn vector_inputs() -> ([u8; 32], [u8; 16]) {
        (
            std::array::from_fn(|i| i as u8),
            std::array::from_fn(|i| 0xa0 + i as u8),
        )
    }

    #[test]
    fn auth_matches_the_documented_vector() {
        let (secret, nonce) = vector_inputs();
        let tag = auth_tag(&secret, &nonce, VECTOR_DEVICE);
        assert_eq!(to_hex(&tag), VECTOR_AUTH);
        assert!(verify_auth(&secret, &nonce, VECTOR_DEVICE, &tag));
        assert!(!verify_auth(&secret, &nonce, "another-device", &tag));
        assert!(!verify_auth(&secret, &nonce, VECTOR_DEVICE, &tag[..31]));
    }

    struct FakeClock {
        start: Instant,
        offset_ms: AtomicU64,
    }

    impl FakeClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                start: Instant::now(),
                offset_ms: AtomicU64::new(0),
            })
        }
        fn advance(&self, d: Duration) {
            self.offset_ms
                .fetch_add(d.as_millis() as u64, Ordering::Relaxed);
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.start + Duration::from_millis(self.offset_ms.load(Ordering::Relaxed))
        }
        fn unix_secs(&self) -> u64 {
            1_800_000_000 + self.offset_ms.load(Ordering::Relaxed) / 1000
        }
    }

    /// Removes a test's directory when dropped.
    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A pairing.json path in a fresh directory (one level down, so creating
    /// the directory is tested too) that goes away with the guard.
    fn temp_path(test: &str) -> (TempDir, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "bredvid-pairing-test-{test}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("sub").join(FILE_NAME);
        (TempDir(dir), path)
    }

    struct Fixture {
        pairing: Pairing,
        clock: Arc<FakeClock>,
        nonce: [u8; 16],
        _dir: TempDir,
    }

    impl Fixture {
        fn new(test: &str) -> Self {
            let clock = FakeClock::new();
            let (dir, path) = temp_path(test);
            let pairing = Pairing::with_clock(path, clock.clone()).unwrap();
            Self {
                pairing,
                clock,
                nonce: random_bytes(),
                _dir: dir,
            }
        }

        fn ask(
            &self,
            device: &str,
            auth: Option<&str>,
            code: Option<&str>,
            trusted: bool,
        ) -> Decision {
            self.pairing
                .decide(
                    &Request {
                        device_id: device,
                        name: &format!("{device} name"),
                        nonce: &self.nonce,
                        auth,
                        pair_code: code,
                    },
                    trusted,
                )
                .unwrap()
        }

        fn auth_for(&self, device: &str, secret: &str) -> String {
            to_hex(&auth_tag(&from_hex(secret).unwrap(), &self.nonce, device))
        }
    }

    fn secret_of(d: Decision) -> String {
        match d {
            Decision::Accept {
                new_secret: Some(s),
            } => s,
            other => panic!("expected a new secret, got {other:?}"),
        }
    }

    fn refused(d: &Decision) -> Reason {
        match d {
            Decision::Refuse { reason, .. } => *reason,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn shown_code(d: Decision) -> PendingCode {
        match d {
            Decision::Refuse {
                show: Some(code), ..
            } => code,
            other => panic!("expected a code to show, got {other:?}"),
        }
    }

    #[test]
    fn loopback_pairs_then_authenticates_anywhere() {
        let f = Fixture::new("loopback");
        let secret = secret_of(f.ask("tab", None, None, true));
        assert_eq!(from_hex(&secret).unwrap().len(), SECRET_LEN);
        let auth = f.auth_for("tab", &secret);
        assert_eq!(
            f.ask("tab", Some(&auth), None, false),
            Decision::Accept { new_secret: None }
        );
        assert_eq!(
            f.ask("tab", Some(&auth), None, true),
            Decision::Accept { new_secret: None }
        );
        // Bad auth over loopback: a fresh secret replaces the old one.
        let again = secret_of(f.ask("tab", Some(&"00".repeat(32)), None, true));
        assert_ne!(again, secret);
        assert_eq!(
            refused(&f.ask("tab", Some(&auth), None, false)),
            Reason::Unpaired
        );
        assert_eq!(f.pairing.devices().len(), 1);
    }

    #[test]
    fn lan_auth_updates_last_seen() {
        let f = Fixture::new("last-seen");
        let secret = secret_of(f.ask("tab", None, None, true));
        f.clock.advance(Duration::from_secs(3600));
        let auth = f.auth_for("tab", &secret);
        f.ask("tab", Some(&auth), None, false);
        let d = &f.pairing.devices()[0];
        assert_eq!(d.last_seen, d.paired_at + 3600);
        // Auth for another device's ID doesn't count.
        let other = f.auth_for("phone", &secret);
        assert_eq!(
            refused(&f.ask("phone", Some(&other), None, false)),
            Reason::Unpaired
        );
    }

    #[test]
    fn code_pairs_a_lan_device() {
        let f = Fixture::new("code");
        let first = shown_code(f.ask("tab", None, None, false));
        assert_eq!(first.code.len(), 6);
        assert!(first.code.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(first.expires_in, CODE_TTL);
        assert_eq!(first.device, "tab name");
        assert_eq!(f.pairing.pending_code(), Some(first.clone()));

        // Asking again re-shows the same code with the time it has left.
        f.clock.advance(Duration::from_secs(30));
        let again = shown_code(f.ask("tab", None, None, false));
        assert_eq!(again.code, first.code);
        assert_eq!(again.expires_in, CODE_TTL - Duration::from_secs(30));

        // Someone else can't get or use a code meanwhile.
        assert_eq!(
            f.ask("phone", None, None, false),
            Decision::Refuse {
                reason: Reason::Busy,
                show: None
            }
        );
        assert_eq!(
            refused(&f.ask("phone", None, Some(&first.code), false)),
            Reason::Busy
        );

        let secret = secret_of(f.ask("tab", None, Some(&first.code), false));
        assert_eq!(f.pairing.pending_code(), None);
        let auth = f.auth_for("tab", &secret);
        assert_eq!(
            f.ask("tab", Some(&auth), None, false),
            Decision::Accept { new_secret: None }
        );
        // The used code is gone.
        assert_eq!(
            refused(&f.ask("phone", None, Some(&first.code), false)),
            Reason::Expired
        );
    }

    #[test]
    fn codes_expire() {
        let f = Fixture::new("expire");
        let code = shown_code(f.ask("tab", None, None, false)).code;
        f.clock.advance(CODE_TTL);
        let d = f.ask("tab", None, Some(&code), false);
        assert_eq!(refused(&d), Reason::Expired);
        // A fresh code is shown for the same device.
        let fresh = shown_code(d);
        assert_eq!(fresh.expires_in, CODE_TTL);
        // Once that expires too, another device may ask.
        f.clock.advance(CODE_TTL + Duration::from_secs(1));
        assert_eq!(
            refused(&f.ask("phone", None, None, false)),
            Reason::Unpaired
        );
        assert_eq!(f.pairing.pending_code().unwrap().device, "phone name");
    }

    #[test]
    fn five_wrong_codes_lock_until_expiry() {
        let f = Fixture::new("lock");
        let code = shown_code(f.ask("tab", None, None, false)).code;
        let wrong = if code == "000000" { "000001" } else { "000000" };
        for _ in 0..MAX_WRONG_CODES {
            assert_eq!(
                refused(&f.ask("tab", None, Some(wrong), false)),
                Reason::WrongCode
            );
        }
        // Locked even with the right code, for everyone.
        assert_eq!(
            refused(&f.ask("tab", None, Some(&code), false)),
            Reason::Locked
        );
        assert_eq!(
            refused(&f.ask("phone", None, Some(&code), false)),
            Reason::Locked
        );
        assert_eq!(refused(&f.ask("tab", None, None, false)), Reason::Locked);
        // USB still works while locked.
        secret_of(f.ask("phone", None, None, true));
        f.clock.advance(CODE_TTL);
        // Expired: the lock is gone with the code, and a new code comes up.
        let d = f.ask("tab", None, Some(&code), false);
        assert_eq!(refused(&d), Reason::Expired);
        let fresh = shown_code(d).code;
        secret_of(f.ask("tab", None, Some(&fresh), false));
    }

    #[test]
    fn usb_pairing_clears_that_devices_code() {
        let f = Fixture::new("usb-clears");
        shown_code(f.ask("tab", None, None, false));
        secret_of(f.ask("tab", None, None, true));
        assert_eq!(f.pairing.pending_code(), None);
    }

    #[test]
    fn store_survives_a_restart_and_forget_works() {
        let (_dir, path) = temp_path("store");
        let p = Pairing::open(&path).unwrap();
        let host_id = p.host_id();
        assert_eq!(from_hex(&host_id).unwrap().len(), HOST_ID_LEN);
        let nonce = [7u8; 16];
        let req = |id| Request {
            device_id: id,
            name: "Galaxy Tab S6",
            nonce: &nonce,
            auth: None,
            pair_code: None,
        };
        let Decision::Accept {
            new_secret: Some(secret),
        } = p.decide(&req("tab"), true).unwrap()
        else {
            panic!("loopback must pair");
        };
        p.decide(&req("phone"), true).unwrap();
        drop(p);

        let p = Pairing::open(&path).unwrap();
        assert_eq!(p.host_id(), host_id);
        assert_eq!(p.devices().len(), 2);
        let auth = to_hex(&auth_tag(&from_hex(&secret).unwrap(), &nonce, "tab"));
        let with_auth = Request {
            auth: Some(&auth),
            ..req("tab")
        };
        assert_eq!(
            p.decide(&with_auth, false).unwrap(),
            Decision::Accept { new_secret: None }
        );
        assert_eq!(p.forget("tab"), Ok(true));
        assert_eq!(p.forget("tab"), Ok(false));
        drop(p);

        let p = Pairing::open(&path).unwrap();
        let names: Vec<_> = p.devices().into_iter().map(|d| d.device_id).collect();
        assert_eq!(names, ["phone"]);
        assert!(matches!(
            p.decide(&with_auth, false).unwrap(),
            Decision::Refuse {
                reason: Reason::Unpaired,
                ..
            }
        ));
        // No temp files left behind.
        let leftovers = fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1);
    }

    #[test]
    fn damaged_file_is_an_error_not_a_reset() {
        let (_dir, path) = temp_path("damaged");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{not json").unwrap();
        let err = Pairing::open(&path).err().unwrap();
        assert!(err.contains("delete it"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), b"{not json");
    }

    #[test]
    fn loopback_peers() {
        for ip in ["127.0.0.1", "127.8.9.10", "::1", "::ffff:127.0.0.1"] {
            assert!(is_trusted_peer(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "10.0.1.25",
            "192.168.1.2",
            "0.0.0.0",
            "::ffff:10.0.0.1",
            "fe80::1",
        ] {
            assert!(!is_trusted_peer(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..1000 {
            let c = random_code();
            assert!(c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit()), "{c}");
        }
        assert!(same_code("123456", "123456"));
        assert!(!same_code("123457", "123456"));
        assert!(!same_code("12345", "123456"));
    }
}
