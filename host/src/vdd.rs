//! Matching the virtual display to the device's screen.
//!
//! When a device asks for a size the Virtual Display Driver's display isn't
//! showing, the host makes them match before it streams:
//!
//! 1. If Windows already offers that mode on the VDD display, switch to it
//!    (ChangeDisplaySettingsExW) and wait until the display reports it.
//! 2. Otherwise add the mode to VDD's `vdd_settings.xml`, tell the driver to
//!    reload through its control pipe, wait for its display to come back with
//!    the mode (possibly under another `\\.\DISPLAYn` name), then switch.
//! 3. If the settings file can't be written (its folder may be admin-only),
//!    start this program elevated with `--vdd-add-mode WxH@HZ` (one UAC
//!    prompt) and refuse the connection with a message for the tablet; the
//!    next connection finds the mode and only has to switch.
//!
//! Anything else that goes wrong is logged and the session streams at the
//! current size, as before. The whole attempt stays within [`BUDGET`], because
//! the app gives up when STREAM_START hasn't come 10 s after it connected.
//!
//! When several devices stream at once, each has its own VDD display, found
//! by its monitor ID (which survives a reload, unlike `\\.\DISPLAYn`). When
//! none is free, [`grow`] raises `<monitors><count>` in the same file and
//! reloads the driver (or starts the helper with `--vdd-set-count N`). A
//! reload re-creates every VDD display, so other sessions find theirs again
//! (`capture.rs`) or end without CLOSE and reconnect.
//!
//! The text handling (finding and adding modes in the XML while keeping the
//! file's formatting), the pipe message, `WxH@HZ`, and the steps above
//! (through [`Backend`], so a fake can drive them) are plain Rust and tested on
//! any OS. Only the backend that talks to Windows is Windows-only.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// VDD's control pipe; its ACL lets any user connect.
pub const PIPE_NAME: &str = r"\\.\pipe\MTTVirtualDisplayPipe";
/// Where VDD keeps its settings when the registry doesn't say (VDDPATH).
pub const DEFAULT_DIR: &str = r"C:\VirtualDisplayDriver";
pub const SETTINGS_FILE: &str = "vdd_settings.xml";
/// First argument of the elevated helper launch: `--vdd-add-mode 2560x1600@60`.
pub const HELPER_FLAG: &str = "--vdd-add-mode";
/// The other helper launch: `--vdd-set-count 2` (one more virtual display).
pub const COUNT_FLAG: &str = "--vdd-set-count";
/// More virtual displays than this are never asked for.
pub const MAX_COUNT: u32 = 16;
/// The whole attempt, so STREAM_START still reaches the app within its 10 s.
pub const BUDGET: Duration = Duration::from_secs(7);
/// A mode switch isn't started with less than this left of [`BUDGET`]:
/// Windows takes a moment to apply it.
const SWITCH_RESERVE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(250);
/// After the user says no to the UAC prompt, or a reload didn't bring the
/// mode, don't try the same thing again for this long.
const HOLD_OFF: Duration = Duration::from_secs(10 * 60);
const DEFAULT_HZ: u32 = 60;
const MIN_SIDE: u32 = 320;
const MAX_SIDE: u32 = 16384;
const MAX_HZ: u32 = 500;

/// A display mode as VDD lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

impl Mode {
    /// `2560x1600@60`; without `@HZ` the rate is 60.
    pub fn parse(s: &str) -> Result<Mode, String> {
        let bad = || format!("expected WIDTHxHEIGHT@HZ, like 2560x1600@60, not {s:?}");
        let s = s.trim();
        let (size, hz) = match s.split_once('@') {
            Some((size, hz)) => (size, hz.trim().parse::<u32>().map_err(|_| bad())?),
            None => (s, DEFAULT_HZ),
        };
        let (w, h) = size.split_once(['x', 'X']).ok_or_else(bad)?;
        let width = w.trim().parse::<u32>().map_err(|_| bad())?;
        let height = h.trim().parse::<u32>().map_err(|_| bad())?;
        let sides = MIN_SIDE..=MAX_SIDE;
        if !sides.contains(&width) || !sides.contains(&height) || !(1..=MAX_HZ).contains(&hz) {
            return Err(format!(
                "{s} is out of range ({MIN_SIDE}-{MAX_SIDE} pixels a side, 1-{MAX_HZ} Hz)"
            ));
        }
        Ok(Mode { width, height, hz })
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}@{}", self.width, self.height, self.hz)
    }
}

/// The refresh rate written for a new mode: the device's own rate when it's
/// a plausible display rate (so Windows can offer exactly that), else 60.
/// VDD adds its `<g_refresh_rate>` list to every mode on top of this.
pub fn refresh_for(client_fps: u32) -> u32 {
    if (24..=240).contains(&client_fps) {
        client_fps
    } else {
        DEFAULT_HZ
    }
}

/// Whether `offered` (Windows' modes for the display: width, height, Hz)
/// has `width`x`height`: `None` if not; otherwise the rate to ask for, which
/// is `fps` when it's offered at that size and `None` (Windows picks) if not.
pub fn frequency_for(
    offered: &[(u32, u32, u32)],
    width: u32,
    height: u32,
    fps: u32,
) -> Option<Option<u32>> {
    let mut at_size = offered
        .iter()
        .filter(|m| (m.0, m.1) == (width, height))
        .peekable();
    at_size.peek()?;
    Some(at_size.any(|m| m.2 == fps).then_some(fps))
}

/// A command for VDD's pipe: UTF-16LE text, no length prefix, no terminator.
pub fn pipe_message(cmd: &str) -> Vec<u8> {
    cmd.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// The text the tablet shows while the UAC prompt is up.
pub fn admin_message(mode: Mode) -> String {
    format!(
        "Windows is asking to let Bredvid add {}x{} to the virtual display. Allow it on the PC, then connect again.",
        mode.width, mode.height
    )
}

/// The text the tablet shows while the UAC prompt for another display is up.
pub fn count_admin_message() -> String {
    "Windows is asking to let Bredvid add another virtual display for this device. Allow it on the PC, then connect again.".into()
}

// ---------------------------------------------------------------- the XML

/// A `<resolution>` entry in the settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub width: u32,
    pub height: u32,
    pub refresh: Option<f64>,
}

/// Where the `<resolutions>` section and its entries are (byte offsets).
struct Section {
    open_start: usize,
    close_start: usize,
    blocks: Vec<Block>,
}

struct Block {
    start: usize,
    /// The first tag inside it (`<width>`), for its indentation.
    first_child: Option<usize>,
    listed: Option<Listed>,
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `xml` with every comment blanked out (same length), so that tags inside
/// `<!-- -->` are never found. Offsets stay valid for the original text.
fn mask_comments(xml: &str) -> Vec<u8> {
    let mut b = xml.as_bytes().to_vec();
    let mut i = 0;
    while let Some(off) = find(&b[i..], b"<!--") {
        let start = i + off;
        let end = find(&b[start + 4..], b"-->").map_or(b.len(), |e| start + 4 + e + 3);
        b[start..end].fill(b' ');
        i = end;
    }
    b
}

/// The next `<name>` or `<name attr="…">` in `m[from..to]` (not `<names>`):
/// (start, end after `>`, self-closing).
fn find_open(m: &[u8], from: usize, to: usize, name: &str) -> Option<(usize, usize, bool)> {
    let pat = format!("<{name}");
    let mut i = from;
    while i < to {
        let start = i + find(&m[i..to], pat.as_bytes())?;
        let after = start + pat.len();
        match m.get(after) {
            Some(b'>') => return Some((start, after + 1, false)),
            Some(b'/') | Some(b' ' | b'\t' | b'\r' | b'\n') => {
                let end = after + find(&m[after..to], b">")? + 1;
                return Some((start, end, m[end - 2] == b'/'));
            }
            _ => i = after,
        }
    }
    None
}

/// The next `</name>` in `m[from..to]`: (start, end after `>`).
fn find_close(m: &[u8], from: usize, to: usize, name: &str) -> Option<(usize, usize)> {
    let pat = format!("</{name}");
    let mut i = from;
    while i < to {
        let start = i + find(&m[i..to], pat.as_bytes())?;
        let mut j = start + pat.len();
        while m.get(j).is_some_and(|c| c.is_ascii_whitespace()) {
            j += 1;
        }
        if m.get(j) == Some(&b'>') {
            return Some((start, j + 1));
        }
        i = start + pat.len();
    }
    None
}

/// The trimmed text of the first `<name>…</name>` in `xml[from..to]`.
fn text_of<'a>(xml: &'a str, m: &[u8], from: usize, to: usize, name: &str) -> Option<&'a str> {
    let (_, open_end, empty) = find_open(m, from, to, name)?;
    if empty {
        return None;
    }
    let (close, _) = find_close(m, open_end, to, name)?;
    Some(xml[open_end..close].trim())
}

/// Leading whitespace of the line `pos` is on, if only whitespace comes
/// before `pos` on that line.
fn line_indent(xml: &str, pos: usize) -> Option<&str> {
    let b = xml.as_bytes();
    let mut i = pos;
    while i > 0 && matches!(b[i - 1], b' ' | b'\t') {
        i -= 1;
    }
    (i == 0 || b[i - 1] == b'\n').then(|| &xml[i..pos])
}

fn section(xml: &str) -> Result<Section, String> {
    let m = mask_comments(xml);
    let none = || "it has no <resolutions> section to add a mode to".to_string();
    let (open_start, open_end, empty) =
        find_open(&m, 0, m.len(), "resolutions").ok_or_else(none)?;
    if empty {
        return Err(none());
    }
    let (close_start, _) =
        find_close(&m, open_end, m.len(), "resolutions").ok_or("its <resolutions> isn't closed")?;
    let mut blocks = Vec::new();
    let mut i = open_end;
    while let Some((start, open, empty)) = find_open(&m, i, close_start, "resolution") {
        if empty {
            i = open;
            continue;
        }
        let Some((close, end)) = find_close(&m, open, close_start, "resolution") else {
            break;
        };
        let listed = (|| {
            Some(Listed {
                width: text_of(xml, &m, open, close, "width")?.parse().ok()?,
                height: text_of(xml, &m, open, close, "height")?.parse().ok()?,
                refresh: text_of(xml, &m, open, close, "refresh_rate").and_then(|r| r.parse().ok()),
            })
        })();
        blocks.push(Block {
            start,
            first_child: find(&m[open..close], b"<").map(|o| open + o),
            listed,
        });
        i = end;
    }
    Ok(Section {
        open_start,
        close_start,
        blocks,
    })
}

/// Every mode in the `<resolutions>` section (entries it can't read are left out).
pub fn listed_modes(xml: &str) -> Result<Vec<Listed>, String> {
    Ok(section(xml)?
        .blocks
        .into_iter()
        .filter_map(|b| b.listed)
        .collect())
}

/// Adds `mode` as a new `<resolution>` at the end of the `<resolutions>`
/// section, indented like the entries around it, with the file's own line
/// endings; nothing else in the text changes. `Ok(None)` if that width and
/// height are already listed (at any rate).
pub fn add_mode(xml: &str, mode: Mode) -> Result<Option<String>, String> {
    let sec = section(xml)?;
    let listed = sec.blocks.iter().filter_map(|b| b.listed.as_ref());
    if listed
        .clone()
        .any(|l| (l.width, l.height) == (mode.width, mode.height))
    {
        return Ok(None);
    }
    let nl = if xml.contains("\r\n") { "\r\n" } else { "\n" };
    let close_indent = line_indent(xml, sec.close_start);
    let last = sec.blocks.last();
    let block_indent = last.and_then(|b| line_indent(xml, b.start));
    // One level of indentation: what the entries add to </resolutions>, or
    // <resolutions>' own (it sits one level under the root), or 4 spaces.
    let unit = match (block_indent, close_indent) {
        (Some(b), Some(c)) if b.len() > c.len() && b.starts_with(c) => b[c.len()..].to_string(),
        _ => match line_indent(xml, sec.open_start) {
            Some(i) if !i.is_empty() => i.to_string(),
            _ => "    ".into(),
        },
    };
    let bi = block_indent.map_or_else(
        || format!("{}{unit}", close_indent.unwrap_or("")),
        str::to_string,
    );
    let ci = last
        .and_then(|b| b.first_child)
        .and_then(|c| line_indent(xml, c))
        .filter(|c| c.len() > bi.len())
        .map_or_else(|| format!("{bi}{unit}"), str::to_string);
    let Mode { width, height, hz } = mode;
    let (at, entry) = match close_indent {
        // </resolutions> starts its line: a block of lines just above it.
        Some(indent) => (
            sec.close_start - indent.len(),
            format!(
                "{bi}<resolution>{nl}{ci}<width>{width}</width>{nl}{ci}<height>{height}</height>{nl}{ci}<refresh_rate>{hz}</refresh_rate>{nl}{bi}</resolution>{nl}"
            ),
        ),
        // Everything on one line: stay on it.
        None => (
            sec.close_start,
            format!(
                "<resolution><width>{width}</width><height>{height}</height><refresh_rate>{hz}</refresh_rate></resolution>"
            ),
        ),
    };
    let mut out = String::with_capacity(xml.len() + entry.len());
    out.push_str(&xml[..at]);
    out.push_str(&entry);
    out.push_str(&xml[at..]);
    Ok(Some(out))
}

/// Where `<monitors><count>N</count>` is: the byte range of N (trimmed).
fn count_span(xml: &str) -> Result<(usize, usize), String> {
    let m = mask_comments(xml);
    let none = || "it has no <monitors><count> to change".to_string();
    let (_, open_end, empty) = find_open(&m, 0, m.len(), "monitors").ok_or_else(none)?;
    if empty {
        return Err(none());
    }
    let (close, _) = find_close(&m, open_end, m.len(), "monitors").ok_or_else(none)?;
    let (_, count_open, empty) = find_open(&m, open_end, close, "count").ok_or_else(none)?;
    if empty {
        return Err(none());
    }
    let (count_close, _) = find_close(&m, count_open, close, "count").ok_or_else(none)?;
    let raw = &xml[count_open..count_close];
    let start = count_open + (raw.len() - raw.trim_start().len());
    let end = count_close - (raw.len() - raw.trim_end().len());
    Ok((start, end.max(start)))
}

/// The number of virtual displays the settings ask for. VDD treats 0 (or
/// anything it can't read) as 1.
pub fn monitor_count(xml: &str) -> Result<u32, String> {
    let (start, end) = count_span(xml)?;
    Ok(xml[start..end].parse::<u32>().unwrap_or(1).max(1))
}

/// Sets `<monitors><count>` to `count`, changing nothing else in the text.
/// `Ok(None)` if it already asks for that many or more (never lowers it).
pub fn set_count(xml: &str, count: u32) -> Result<Option<String>, String> {
    if monitor_count(xml)? >= count {
        return Ok(None);
    }
    let (start, end) = count_span(xml)?;
    Ok(Some(format!("{}{count}{}", &xml[..start], &xml[end..])))
}

/// Why the settings file couldn't be changed.
#[derive(Debug, Clone, PartialEq)]
pub enum FileError {
    /// Windows said no: it takes an administrator (the elevated helper).
    Denied(String),
    Other(String),
}

impl FileError {
    pub fn message(&self) -> &str {
        match self {
            FileError::Denied(m) | FileError::Other(m) => m,
        }
    }
}

/// Adds `mode` to the settings file unless its size is already listed;
/// Ok(true) if it was added. The write is atomic (a temp file in the same
/// folder, then a rename over the old one).
pub fn add_mode_to_file(path: &Path, mode: Mode) -> Result<bool, FileError> {
    edit_file(path, |text| add_mode(text, mode))
}

/// Raises the settings file's display count to `count` unless it already
/// asks for that many; Ok(true) if it changed. Atomic like [`add_mode_to_file`].
pub fn set_count_in_file(path: &Path, count: u32) -> Result<bool, FileError> {
    edit_file(path, |text| set_count(text, count))
}

/// Reads the settings file, applies `edit` (None: nothing to change) and
/// writes the result atomically.
fn edit_file(
    path: &Path,
    edit: impl FnOnce(&str) -> Result<Option<String>, String>,
) -> Result<bool, FileError> {
    let shown = path.display();
    let bytes = fs::read(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => FileError::Other(format!(
            "{shown} doesn't exist; is the Virtual Display Driver installed?"
        )),
        io::ErrorKind::PermissionDenied => FileError::Denied(format!("can't read {shown}: {e}")),
        _ => FileError::Other(format!("can't read {shown}: {e}")),
    })?;
    let text = String::from_utf8(bytes)
        .map_err(|_| FileError::Other(format!("{shown} isn't UTF-8 text")))?;
    let Some(new) = edit(&text).map_err(|e| FileError::Other(format!("{shown}: {e}")))? else {
        return Ok(false);
    };
    write_atomic(path, new.as_bytes()).map_err(|e| {
        let msg = format!("can't write {shown}: {e}");
        if e.kind() == io::ErrorKind::PermissionDenied {
            FileError::Denied(msg)
        } else {
            FileError::Other(msg)
        }
    })?;
    Ok(true)
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.bredvid-{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

// ------------------------------------------------------------ the steps

/// What the device asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Which VDD display: its [`crate::display::Output::id`] (the monitor
    /// ID), which stays the same after a reload while its `\\.\DISPLAYn`
    /// name may change.
    pub display: String,
}

/// How the attempt ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The display has the device's size (it already had, or now does).
    Matched,
    /// Nothing changed or it didn't work (the reason was logged): stream at
    /// whatever size the display has now.
    Unchanged,
    /// Refuse this connection with this text: Windows is asking the user to
    /// let the elevated helper add the mode.
    Refuse(String),
}

/// The virtual display as the steps see it.
#[derive(Debug, Clone, PartialEq)]
pub struct Vdd {
    pub device_name: String,
    pub width: u32,
    pub height: u32,
}

/// A clock that the steps can wait on (real, or a fake's).
pub trait Clocked {
    fn now(&self) -> Instant;
    fn sleep(&mut self, d: Duration);
}

/// What the steps need from Windows (and a fake in the tests).
pub trait Backend: Clocked {
    /// The VDD display now, or None while it's gone (during a reload).
    fn vdd(&mut self) -> Option<Vdd>;
    /// Modes Windows offers on `device`: width, height, Hz.
    fn offered(&mut self, device: &str) -> Vec<(u32, u32, u32)>;
    /// Switches `device` to `width`x`height` (at `hz` if given); returns
    /// once Windows accepted it, which may be before DXGI reports it.
    fn switch(
        &mut self,
        device: &str,
        width: u32,
        height: u32,
        hz: Option<u32>,
    ) -> Result<(), String>;
    fn settings_path(&mut self) -> PathBuf;
    fn add_to_file(&mut self, path: &Path, mode: Mode) -> Result<bool, FileError>;
    /// Tells the driver to re-read its settings; gives up at `until`.
    fn reload(&mut self, until: Instant) -> Result<(), String>;
    /// Starts the elevated helper for `mode` without waiting for it.
    fn ask_admin(&mut self, mode: Mode) -> Result<(), String>;
}

/// What earlier attempts left behind (the open UAC prompt, a "no", a reload
/// that didn't help), so a reconnecting tablet doesn't repeat them.
#[derive(Debug, Default)]
pub struct Memory {
    prompt_open: bool,
    declined: Option<(Mode, Instant)>,
    reload_failed: Option<(Mode, Instant)>,
    /// The same three for adding a display ([`grow`]).
    count_prompt_open: bool,
    count_declined: Option<Instant>,
    grow_failed: Option<Instant>,
}

/// [`Memory::ask`]'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Start the helper (the prompt is now marked open).
    Launch,
    /// A prompt is already up.
    AlreadyOpen,
    /// The user said no to this mode a moment ago.
    DeclinedRecently,
}

impl Memory {
    pub const fn new() -> Self {
        Self {
            prompt_open: false,
            declined: None,
            reload_failed: None,
            count_prompt_open: false,
            count_declined: None,
            grow_failed: None,
        }
    }

    pub fn ask(&mut self, mode: Mode, now: Instant) -> Ask {
        if self.prompt_open {
            return Ask::AlreadyOpen;
        }
        if recent(self.declined, mode, now) {
            return Ask::DeclinedRecently;
        }
        self.prompt_open = true;
        Ask::Launch
    }

    /// The prompt for `mode` closed: answered, or `declined`.
    pub fn prompt_done(&mut self, mode: Mode, declined: bool, now: Instant) {
        self.prompt_open = false;
        self.declined = declined.then_some((mode, now));
        if !declined {
            self.reload_failed = None;
        }
    }

    /// Like [`Memory::ask`], for the helper that adds a display.
    pub fn ask_count(&mut self, now: Instant) -> Ask {
        if self.count_prompt_open {
            return Ask::AlreadyOpen;
        }
        if self.count_declined.is_some_and(|at| within(at, now)) {
            return Ask::DeclinedRecently;
        }
        self.count_prompt_open = true;
        Ask::Launch
    }

    pub fn count_prompt_done(&mut self, declined: bool, now: Instant) {
        self.count_prompt_open = false;
        self.count_declined = declined.then_some(now);
        if !declined {
            self.grow_failed = None;
        }
    }
}

fn within(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) < HOLD_OFF
}

fn recent(what: Option<(Mode, Instant)>, mode: Mode, now: Instant) -> bool {
    what.is_some_and(|(m, at)| m == mode && within(at, now))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Makes the VDD display `req`'s size, as the module docs describe. Lines for
/// the log go to `log`; `cancel` (the session is being stopped) is checked
/// between steps. Never takes much longer than [`BUDGET`].
pub fn run(
    b: &mut impl Backend,
    req: &Request,
    memory: &Mutex<Memory>,
    cancel: &dyn Fn() -> bool,
    log: &dyn Fn(String),
) -> Outcome {
    let until = b.now() + BUDGET;
    run_until(b, req, until, memory, cancel, log)
}

/// [`run`], finished by `deadline` (what is left of a session's budget
/// after adding a display took part of it).
pub fn run_until(
    b: &mut impl Backend,
    req: &Request,
    deadline: Instant,
    memory: &Mutex<Memory>,
    cancel: &dyn Fn() -> bool,
    log: &dyn Fn(String),
) -> Outcome {
    let start = b.now();
    let (w, h) = (req.width, req.height);
    let give_up = |why: String| {
        log(format!(
            "  can't switch the virtual display to {w}x{h}: {why}; streaming at its current size"
        ));
        Outcome::Unchanged
    };
    let Some(vdd) = b.vdd() else {
        return give_up("it's gone".into());
    };
    if (vdd.width, vdd.height) == (w, h) {
        return Outcome::Matched;
    }
    if let Some(hz) = frequency_for(&b.offered(&vdd.device_name), w, h, req.fps) {
        log(format!(
            "  {} is {}x{}; switching it to {w}x{h}{}",
            vdd.device_name,
            vdd.width,
            vdd.height,
            at_hz(hz)
        ));
        return switch(b, &vdd.device_name, req, hz, start, deadline, log).unwrap_or_else(give_up);
    }

    let mode = Mode {
        width: w,
        height: h,
        hz: refresh_for(req.fps),
    };
    let path = b.settings_path();
    log(format!(
        "  {} is {}x{} and doesn't offer {w}x{h} yet; adding it to {}",
        vdd.device_name,
        vdd.width,
        vdd.height,
        path.display()
    ));
    match b.add_to_file(&path, mode) {
        Ok(true) => {}
        Ok(false) => {
            log("  it's listed there already; reloading the driver so Windows offers it".into())
        }
        Err(FileError::Denied(e)) => {
            let asked = lock(memory).ask(mode, b.now());
            return match asked {
                Ask::Launch => match b.ask_admin(mode) {
                    Ok(()) => {
                        log(format!(
                            "  {e}; asking Windows to let Bredvid add it as administrator"
                        ));
                        Outcome::Refuse(admin_message(mode))
                    }
                    Err(why) => {
                        lock(memory).prompt_done(mode, false, b.now());
                        give_up(format!("{e}, and {why}"))
                    }
                },
                Ask::AlreadyOpen => Outcome::Refuse(admin_message(mode)),
                Ask::DeclinedRecently => give_up(format!(
                    "{e}, and adding it as administrator was declined a moment ago"
                )),
            };
        }
        Err(FileError::Other(e)) => return give_up(e),
    }
    if recent(lock(memory).reload_failed, mode, b.now()) {
        return give_up(
            "reloading the driver didn't bring that mode a moment ago (reload it in Virtual Driver Control, or restart the PC)".into(),
        );
    }
    if cancel() {
        return Outcome::Unchanged;
    }
    log("  reloading the Virtual Display Driver".into());
    if let Err(e) = b.reload(deadline - SWITCH_RESERVE) {
        return give_up(format!("couldn't reload the Virtual Display Driver: {e}"));
    }
    // The driver drops its display and brings it back, maybe under another
    // name; leave time for the switch.
    let wait_until = deadline - SWITCH_RESERVE;
    loop {
        if cancel() {
            return Outcome::Unchanged;
        }
        if let Some(v) = b.vdd() {
            if (v.width, v.height) == (w, h) {
                log(format!(
                    "  {} is back at {w}x{h} ({:.1} s)",
                    v.device_name,
                    secs(b.now() - start)
                ));
                return Outcome::Matched;
            }
            if let Some(hz) = frequency_for(&b.offered(&v.device_name), w, h, req.fps) {
                log(format!(
                    "  {} is back at {}x{}; switching it to {w}x{h}{}",
                    v.device_name,
                    v.width,
                    v.height,
                    at_hz(hz)
                ));
                return switch(b, &v.device_name, req, hz, start, deadline, log)
                    .unwrap_or_else(give_up);
            }
        }
        if !nap(b, wait_until) {
            break;
        }
    }
    lock(memory).reload_failed = Some((mode, b.now()));
    give_up(format!(
        "the driver didn't offer it within {:.0} s of the reload",
        secs(wait_until.saturating_duration_since(start))
    ))
}

// ------------------------------------------------------ another display

/// What [`grow_steps`] needs from Windows (and a fake in the tests).
pub trait CountBackend: Clocked {
    /// The VDD displays now (their [`crate::display::Output::id`]s), or
    /// None if Windows can't say.
    fn screens(&mut self) -> Option<Vec<String>>;
    fn settings_path(&mut self) -> PathBuf;
    /// Raises the settings' count to `count` ([`set_count_in_file`]).
    fn set_count(&mut self, path: &Path, count: u32) -> Result<bool, FileError>;
    /// Tells the driver to re-read its settings; gives up at `until`.
    fn reload(&mut self, until: Instant) -> Result<(), String>;
    /// Starts the elevated helper with `--vdd-set-count count`, not waiting.
    fn ask_admin_count(&mut self, count: u32) -> Result<(), String>;
}

/// How [`grow_steps`] went.
#[derive(Debug, Clone, PartialEq)]
pub enum Grown {
    /// There are `want` displays now; these IDs are new.
    Added(Vec<String>),
    /// Refuse this connection with this text (the UAC prompt is up).
    Refuse(String),
    /// It didn't work (why, for the log); nothing to wait for.
    Failed(String),
}

/// Makes the driver offer `want` displays: raise `<monitors><count>` in its
/// settings (never lowering it), reload, and wait until Windows lists them,
/// all by `until`. A reload re-creates every VDD display, so every screen
/// on one blanks for a moment.
pub fn grow_steps(
    b: &mut impl CountBackend,
    want: usize,
    until: Instant,
    memory: &Mutex<Memory>,
    cancel: &dyn Fn() -> bool,
    log: &dyn Fn(String),
) -> Grown {
    let start = b.now();
    let before = b.screens().unwrap_or_default();
    if before.len() >= want {
        return Grown::Added(Vec::new());
    }
    // Waiting for another device's change used up the time: a reload now
    // couldn't finish, and failing it would hold off the next try for no reason.
    if until.saturating_duration_since(start) < SWITCH_RESERVE {
        return Grown::Failed("no time was left to add a display".into());
    }
    if lock(memory).grow_failed.is_some_and(|at| within(at, start)) {
        return Grown::Failed(
            "adding a virtual display didn't work a moment ago (restart the PC, or add one in Virtual Driver Control)".into(),
        );
    }
    let count = (want as u32).min(MAX_COUNT);
    let path = b.settings_path();
    log(format!(
        "  every virtual display is in use; asking the driver for {count} in {}",
        path.display()
    ));
    match b.set_count(&path, count) {
        Ok(_) => {}
        Err(FileError::Denied(e)) => {
            let asked = lock(memory).ask_count(b.now());
            return match asked {
                Ask::Launch => match b.ask_admin_count(count) {
                    Ok(()) => {
                        log(format!(
                            "  {e}; asking Windows to let Bredvid add it as administrator"
                        ));
                        Grown::Refuse(count_admin_message())
                    }
                    Err(why) => {
                        lock(memory).count_prompt_done(false, b.now());
                        Grown::Failed(format!("{e}, and {why}"))
                    }
                },
                Ask::AlreadyOpen => Grown::Refuse(count_admin_message()),
                Ask::DeclinedRecently => Grown::Failed(format!(
                    "{e}, and adding a display as administrator was declined a moment ago"
                )),
            };
        }
        Err(FileError::Other(e)) => return Grown::Failed(e),
    }
    if cancel() {
        return Grown::Failed("the connection was stopped".into());
    }
    log("  reloading the Virtual Display Driver; every virtual display blanks for a moment".into());
    if let Err(e) = b.reload(until) {
        lock(memory).grow_failed = Some(b.now());
        return Grown::Failed(format!("couldn't reload the Virtual Display Driver: {e}"));
    }
    loop {
        if cancel() {
            return Grown::Failed("the connection was stopped".into());
        }
        if let Some(now) = b.screens()
            && now.len() >= want
        {
            let new: Vec<String> = now.into_iter().filter(|s| !before.contains(s)).collect();
            log(format!(
                "  the driver has {want} displays now ({:.1} s)",
                secs(b.now() - start)
            ));
            return Grown::Added(new);
        }
        if !nap(b, until) {
            break;
        }
    }
    lock(memory).grow_failed = Some(b.now());
    Grown::Failed(format!(
        "the driver didn't add a display within {:.0} s of the reload",
        secs(until.saturating_duration_since(start))
    ))
}

fn at_hz(hz: Option<u32>) -> String {
    hz.map(|hz| format!(" at {hz} Hz")).unwrap_or_default()
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

/// Switches and waits until the display reports the new size.
fn switch(
    b: &mut impl Backend,
    device: &str,
    req: &Request,
    hz: Option<u32>,
    start: Instant,
    deadline: Instant,
    log: &dyn Fn(String),
) -> Result<Outcome, String> {
    let (w, h) = (req.width, req.height);
    if b.now() + SWITCH_RESERVE > deadline {
        return Err("no time left to switch".into());
    }
    b.switch(device, w, h, hz)?;
    loop {
        if let Some(v) = b.vdd()
            && (v.width, v.height) == (w, h)
        {
            log(format!(
                "  {} is now {w}x{h} ({:.1} s)",
                v.device_name,
                secs(b.now() - start)
            ));
            return Ok(Outcome::Matched);
        }
        if !nap(b, deadline) {
            return Err(
                "Windows accepted the mode, but the display didn't report it in time".into(),
            );
        }
    }
}

/// Sleeps one poll, but not past `until`; false once `until` has come.
fn nap(b: &mut impl Clocked, until: Instant) -> bool {
    let left = until.saturating_duration_since(b.now());
    if left.is_zero() {
        return false;
    }
    b.sleep(POLL.min(left));
    true
}

// ------------------------------------------------------- entry points

/// One mode change (or driver reload) at a time.
#[cfg(windows)]
static CHANGING: Mutex<()> = Mutex::new(());
#[cfg(windows)]
static MEMORY: Mutex<Memory> = Mutex::new(Memory::new());

/// Waits for [`CHANGING`] until `until`; None if another change still runs then.
#[cfg(windows)]
fn one_at_a_time(until: Instant) -> Option<std::sync::MutexGuard<'static, ()>> {
    loop {
        match CHANGING.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(std::sync::TryLockError::WouldBlock) => return None,
        }
    }
}

/// Makes the VDD display the device's size before a session streams (see
/// the module docs), done by `until`. Windows only; elsewhere nothing happens.
pub fn match_display(
    req: &Request,
    until: Instant,
    cancel: &dyn Fn() -> bool,
    log: &dyn Fn(String),
) -> Outcome {
    #[cfg(windows)]
    {
        // Another device's change may be running: wait a little, leaving
        // time for a switch.
        let Some(_one) = one_at_a_time(until.checked_sub(SWITCH_RESERVE).unwrap_or(until)) else {
            log(
                "  another resolution change is still running; streaming at the current size"
                    .into(),
            );
            return Outcome::Unchanged;
        };
        run_until(
            &mut win::Windows {
                display: req.display.clone(),
            },
            req,
            until,
            &MEMORY,
            cancel,
            log,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (req, until, cancel, log);
        Outcome::Unchanged
    }
}

/// Makes the driver offer `want` virtual displays (see [`grow_steps`]), done
/// by `until`. Windows only; elsewhere it fails.
pub fn grow(want: usize, until: Instant, cancel: &dyn Fn() -> bool, log: &dyn Fn(String)) -> Grown {
    #[cfg(windows)]
    {
        let Some(_one) = one_at_a_time(until) else {
            return Grown::Failed("another display change took too long".into());
        };
        grow_steps(
            &mut win::Windows {
                display: String::new(),
            },
            want,
            until,
            &MEMORY,
            cancel,
            log,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (want, until, cancel, log);
        Grown::Failed("adding a virtual display is Windows-only".into())
    }
}

/// Which elevated helper a launch is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Helper {
    /// `--vdd-add-mode WxH@HZ`
    AddMode(String),
    /// `--vdd-set-count N`
    SetCount(String),
}

/// The helper and its argument if this launch is the elevated helper:
/// `args` (program name first) has [`HELPER_FLAG`] or [`COUNT_FLAG`] as its
/// first argument. The argument is empty if missing.
pub fn helper_arg(args: impl IntoIterator<Item = OsString>) -> Option<Helper> {
    let mut args = args.into_iter().skip(1);
    let flag = args.next()?;
    let value = args
        .next()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    if flag == HELPER_FLAG {
        Some(Helper::AddMode(value))
    } else if flag == COUNT_FLAG {
        Some(Helper::SetCount(value))
    } else {
        None
    }
}

/// For the very start of `main` (before argument parsing, the tray app's
/// single-instance check, anything): if this is an elevated helper launch
/// (`--vdd-add-mode WxH@HZ` or `--vdd-set-count N`), changes VDD's settings,
/// reloads the driver, and returns the exit code. None for a normal launch.
pub fn helper_exit_code() -> Option<i32> {
    let arg = helper_arg(std::env::args_os())?;
    let result = match &arg {
        Helper::AddMode(mode) => helper(mode),
        Helper::SetCount(count) => count_helper(count),
    };
    Some(match result {
        Ok(done) => {
            println!("{done}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            show_error(&e);
            1
        }
    })
}

/// `--vdd-set-count N`: a whole number from 1 to [`MAX_COUNT`].
pub fn parse_count(s: &str) -> Result<u32, String> {
    match s.trim().parse::<u32>() {
        Ok(n) if (1..=MAX_COUNT).contains(&n) => Ok(n),
        _ => Err(format!(
            "expected a number of displays from 1 to {MAX_COUNT}, not {s:?}"
        )),
    }
}

fn count_helper(arg: &str) -> Result<String, String> {
    let count = parse_count(arg)?;
    let path = helper_settings_path()?;
    let changed = set_count_in_file(&path, count).map_err(|e| e.message().to_string())?;
    let what = if changed {
        format!("{} now asks for {count} virtual displays", path.display())
    } else {
        format!("{} already asks for {count} or more", path.display())
    };
    helper_reload().map_err(|e| {
        format!("{what}, but the driver didn't reload: {e}. Reload it in Virtual Driver Control, or restart the PC.")
    })?;
    Ok(format!("{what}; the driver reloaded"))
}

fn helper(arg: &str) -> Result<String, String> {
    let mode = Mode::parse(arg)?;
    let path = helper_settings_path()?;
    let added = add_mode_to_file(&path, mode).map_err(|e| e.message().to_string())?;
    let what = format!(
        "{}x{} {} {}",
        mode.width,
        mode.height,
        if added { "added to" } else { "was already in" },
        path.display()
    );
    helper_reload().map_err(|e| {
        format!("{what}, but the driver didn't reload: {e}. Reload it in Virtual Driver Control, or restart the PC.")
    })?;
    Ok(format!("{what}; the driver reloaded"))
}

#[cfg(windows)]
fn helper_settings_path() -> Result<PathBuf, String> {
    Ok(win::settings_path())
}

#[cfg(not(windows))]
fn helper_settings_path() -> Result<PathBuf, String> {
    Err(format!(
        "{HELPER_FLAG} is for the Virtual Display Driver on Windows"
    ))
}

#[cfg(windows)]
fn helper_reload() -> Result<(), String> {
    win::pipe_command("RELOAD_DRIVER", Instant::now() + Duration::from_secs(15)).map(|_| ())
}

#[cfg(not(windows))]
fn helper_reload() -> Result<(), String> {
    Err("Windows only".into())
}

/// The helper usually runs without a console to print to.
#[cfg(windows)]
fn show_error(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MessageBoxW,
    };
    use windows::core::{HSTRING, w};
    let text = HSTRING::from(format!(
        "Bredvid couldn't change the virtual display: {text}"
    ));
    unsafe {
        MessageBoxW(
            None,
            &text,
            w!("Bredvid"),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
        );
    }
}

#[cfg(not(windows))]
fn show_error(_: &str) {}

// --------------------------------------------------------------- Windows

#[cfg(windows)]
mod win {
    use super::*;
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use std::thread;
    use windows::Win32::Foundation::{ERROR_CANCELLED, ERROR_PIPE_BUSY, ERROR_SUCCESS, HANDLE};
    use windows::Win32::Graphics::Gdi::{
        CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_BADDUALVIEW,
        DISP_CHANGE_BADFLAGS, DISP_CHANGE_BADMODE, DISP_CHANGE_BADPARAM, DISP_CHANGE_FAILED,
        DISP_CHANGE_NOTUPDATED, DISP_CHANGE_RESTART, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY,
        DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
        EnumDisplaySettingsW,
    };
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::System::Pipes::{PeekNamedPipe, WaitNamedPipeW};
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, PCWSTR, w};

    pub struct Windows {
        /// The VDD display the mode steps work on (`Output::id`).
        pub display: String,
    }

    impl Clocked for Windows {
        fn now(&self) -> Instant {
            Instant::now()
        }

        fn sleep(&mut self, d: Duration) {
            thread::sleep(d)
        }
    }

    impl CountBackend for Windows {
        fn screens(&mut self) -> Option<Vec<String>> {
            Some(
                crate::display::outputs()
                    .ok()?
                    .iter()
                    .filter(|o| o.is_virtual())
                    .map(|o| o.id().to_string())
                    .collect(),
            )
        }

        fn settings_path(&mut self) -> PathBuf {
            settings_path()
        }

        fn set_count(&mut self, path: &Path, count: u32) -> Result<bool, FileError> {
            set_count_in_file(path, count)
        }

        fn reload(&mut self, until: Instant) -> Result<(), String> {
            pipe_command("RELOAD_DRIVER", until).map(|_| ())
        }

        fn ask_admin_count(&mut self, count: u32) -> Result<(), String> {
            launch_count_helper(count)
        }
    }

    impl Backend for Windows {
        fn vdd(&mut self) -> Option<Vdd> {
            crate::display::outputs()
                .ok()?
                .into_iter()
                .find(|o| o.is_virtual() && o.id() == self.display)
                .map(|o| Vdd {
                    device_name: o.device_name,
                    width: o.width,
                    height: o.height,
                })
        }

        fn offered(&mut self, device: &str) -> Vec<(u32, u32, u32)> {
            modes(device)
        }

        fn switch(
            &mut self,
            device: &str,
            width: u32,
            height: u32,
            hz: Option<u32>,
        ) -> Result<(), String> {
            change_mode(device, width, height, hz)
        }

        fn settings_path(&mut self) -> PathBuf {
            settings_path()
        }

        fn add_to_file(&mut self, path: &Path, mode: Mode) -> Result<bool, FileError> {
            add_mode_to_file(path, mode)
        }

        fn reload(&mut self, until: Instant) -> Result<(), String> {
            pipe_command("RELOAD_DRIVER", until).map(|_| ())
        }

        fn ask_admin(&mut self, mode: Mode) -> Result<(), String> {
            launch_helper(mode)
        }
    }

    fn devmode() -> DEVMODEW {
        DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        }
    }

    /// Every mode Windows offers on `device` (width, height, Hz), no repeats.
    fn modes(device: &str) -> Vec<(u32, u32, u32)> {
        let name = HSTRING::from(device);
        let mut list = Vec::new();
        for i in 0..10_000 {
            let mut dm = devmode();
            if !unsafe { EnumDisplaySettingsW(&name, ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }
                .as_bool()
            {
                break;
            }
            let m = (dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency);
            if !list.contains(&m) {
                list.push(m);
            }
        }
        list
    }

    fn change_mode(device: &str, width: u32, height: u32, hz: Option<u32>) -> Result<(), String> {
        let name = HSTRING::from(device);
        let mut dm = devmode();
        // Start from the current mode (colour depth and the rest), then
        // change only the size and rate; leaving DM_POSITION out keeps the
        // display where it is.
        let _ = unsafe { EnumDisplaySettingsW(&name, ENUM_CURRENT_SETTINGS, &mut dm) };
        dm.dmSize = size_of::<DEVMODEW>() as u16;
        dm.dmPelsWidth = width;
        dm.dmPelsHeight = height;
        dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
        if let Some(hz) = hz {
            dm.dmDisplayFrequency = hz;
            dm.dmFields |= DM_DISPLAYFREQUENCY;
        }
        let r =
            unsafe { ChangeDisplaySettingsExW(&name, Some(&dm), None, CDS_UPDATEREGISTRY, None) };
        let why = match r {
            DISP_CHANGE_SUCCESSFUL => return Ok(()),
            DISP_CHANGE_RESTART => "Windows wants a restart before it uses that mode",
            DISP_CHANGE_BADMODE => "Windows says the display doesn't support that mode",
            DISP_CHANGE_FAILED => "the display driver refused the mode",
            DISP_CHANGE_NOTUPDATED => "Windows couldn't save the mode",
            DISP_CHANGE_BADFLAGS | DISP_CHANGE_BADPARAM | DISP_CHANGE_BADDUALVIEW => {
                "Windows rejected the request"
            }
            _ => "Windows refused the mode",
        };
        Err(format!("{why} (ChangeDisplaySettingsEx returned {})", r.0))
    }

    /// `<VDDPATH>\vdd_settings.xml`, VDDPATH from
    /// `HKLM\SOFTWARE\MikeTheTech\VirtualDisplayDriver` (C:\VirtualDisplayDriver if unset).
    pub fn settings_path() -> PathBuf {
        let mut buf = vec![0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\MikeTheTech\\VirtualDisplayDriver"),
                w!("VDDPATH"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        let dir = (r == ERROR_SUCCESS)
            .then(|| {
                let len = (size as usize / 2).min(buf.len());
                String::from_utf16_lossy(&buf[..len])
                    .trim_end_matches('\0')
                    .trim()
                    .to_string()
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_DIR.to_string());
        PathBuf::from(dir).join(SETTINGS_FILE)
    }

    /// Sends one command to VDD's control pipe and collects what comes back
    /// until the driver hangs up (it takes one command per connection, and
    /// only hangs up once it's done: for RELOAD_DRIVER, once the adapter is
    /// set up again) or `until` passes.
    pub fn pipe_command(cmd: &str, until: Instant) -> Result<String, String> {
        let name = HSTRING::from(PIPE_NAME);
        let mut file = loop {
            match fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(PIPE_NAME)
            {
                Ok(f) => break f,
                // The driver serves one client at a time; between clients the
                // pipe is briefly busy or even missing.
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                        || e.kind() == io::ErrorKind::NotFound =>
                {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(if e.kind() == io::ErrorKind::NotFound {
                            "its control pipe isn't there (is the driver installed and running?)"
                                .into()
                        } else {
                            "its control pipe stayed busy".into()
                        });
                    }
                    if e.kind() == io::ErrorKind::NotFound {
                        thread::sleep(left.min(Duration::from_millis(100)));
                    } else {
                        let ms = left.as_millis().min(1000) as u32;
                        let _ = unsafe { WaitNamedPipeW(&name, ms) };
                    }
                }
                Err(e) => return Err(format!("can't open its control pipe: {e}")),
            }
        };
        file.write_all(&pipe_message(cmd))
            .map_err(|e| format!("can't send {cmd} to it: {e}"))?;
        // Read whatever it says (it may send log lines while it works) so it
        // never blocks on a full pipe, until it hangs up.
        let handle = HANDLE(file.as_raw_handle());
        let mut said = Vec::new();
        loop {
            let mut avail = 0u32;
            if unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut avail), None) }.is_err() {
                break;
            }
            if avail > 0 {
                let mut buf = vec![0; avail as usize];
                match file.read(&mut buf) {
                    Ok(n) => said.extend_from_slice(&buf[..n]),
                    Err(_) => break,
                }
                continue;
            }
            if Instant::now() >= until {
                return Err(format!("it didn't finish {cmd} in time"));
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(String::from_utf8_lossy(&said).into_owned())
    }

    /// Starts this program elevated as the helper, on its own thread:
    /// ShellExecuteEx only returns once the UAC prompt is answered.
    fn launch_helper(mode: Mode) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("can't find this program: {e}"))?;
        let params = format!("{HELPER_FLAG} {mode}");
        thread::Builder::new()
            .name("vdd-elevate".into())
            .spawn(move || {
                let result = elevate(&exe, &params);
                let declined =
                    matches!(&result, Err(e) if e.code() == ERROR_CANCELLED.to_hresult());
                lock(&MEMORY).prompt_done(mode, declined, Instant::now());
                crate::log::say(match result {
                    Ok(()) => format!(
                        "virtual display: started the administrator helper to add {}x{}",
                        mode.width, mode.height
                    ),
                    Err(_) if declined => format!(
                        "virtual display: adding {}x{} as administrator was declined",
                        mode.width, mode.height
                    ),
                    Err(e) => {
                        format!("virtual display: couldn't start the administrator helper: {e}")
                    }
                });
            })
            .map_err(|e| format!("couldn't start the administrator helper: {e}"))?;
        Ok(())
    }

    /// Like [`launch_helper`], with `--vdd-set-count count`.
    fn launch_count_helper(count: u32) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("can't find this program: {e}"))?;
        let params = format!("{COUNT_FLAG} {count}");
        thread::Builder::new()
            .name("vdd-elevate".into())
            .spawn(move || {
                let result = elevate(&exe, &params);
                let declined =
                    matches!(&result, Err(e) if e.code() == ERROR_CANCELLED.to_hresult());
                lock(&MEMORY).count_prompt_done(declined, Instant::now());
                crate::log::say(match result {
                    Ok(()) => format!(
                        "virtual display: started the administrator helper to make {count} displays"
                    ),
                    Err(_) if declined => {
                        "virtual display: adding a display as administrator was declined".into()
                    }
                    Err(e) => {
                        format!("virtual display: couldn't start the administrator helper: {e}")
                    }
                });
            })
            .map_err(|e| format!("couldn't start the administrator helper: {e}"))?;
        Ok(())
    }

    fn elevate(exe: &Path, params: &str) -> windows::core::Result<()> {
        let file = HSTRING::from(exe.as_os_str());
        let params = HSTRING::from(params);
        unsafe {
            // ShellExecuteEx may use COM; this thread is its own apartment.
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
                lpVerb: w!("runas"),
                lpFile: PCWSTR(file.as_ptr()),
                lpParameters: PCWSTR(params.as_ptr()),
                nShow: SW_HIDE.0,
                ..Default::default()
            };
            let result = ShellExecuteExW(&mut info);
            if com.is_ok() {
                CoUninitialize();
            }
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const MODE: Mode = Mode {
        width: 2560,
        height: 1600,
        hz: 60,
    };

    /// The parts of VDD's default vdd_settings.xml around the modes.
    const DEFAULT: &str = "<?xml version='1.0' encoding='utf-8'?>
<!-- ===============================================================================
     Virtual Display Driver (HDR) - Minimal Configuration File
     =============================================================================== -->
<vdd_settings>

    <!-- === BASIC DRIVER CONFIGURATION === -->
    <monitors>
        <count>1</count>
    </monitors>

    <!-- === RESOLUTION CONFIGURATION === -->
    <global>
        <!-- Global refresh rates - applied to all resolutions -->
        <g_refresh_rate>60</g_refresh_rate>
        <g_refresh_rate>90</g_refresh_rate>
    </global>

    <resolutions>
        <resolution>
            <width>1920</width>
            <height>1080</height>
            <refresh_rate>60</refresh_rate>
        </resolution>
        <resolution>
            <width>2560</width>
            <height>1440</height>
            <refresh_rate>60</refresh_rate>
        </resolution>
        <resolution>
            <width>3840</width>
            <height>2160</height>
            <refresh_rate>60</refresh_rate>
        </resolution>
    </resolutions>

    <auto_resolutions>
        <preferred_mode>
            <fallback_width>1920</fallback_width>
            <fallback_height>1080</fallback_height>
        </preferred_mode>
    </auto_resolutions>
</vdd_settings>
";

    /// Like Jocke's file: 6-space steps, five modes, 2560x1600 among them.
    const SIX: &str = "<vdd_settings>
      <resolutions>
            <resolution>
                  <width>1920</width>
                  <height>1080</height>
                  <refresh_rate>60</refresh_rate>
            </resolution>
            <resolution>
                  <width>2560</width>
                  <height>1440</height>
                  <refresh_rate>60</refresh_rate>
            </resolution>
            <resolution>
                  <width>3840</width>
                  <height>2160</height>
                  <refresh_rate>60</refresh_rate>
            </resolution>
            <resolution>
                  <width>2560</width>
                  <height>1600</height>
                  <refresh_rate>60</refresh_rate>
            </resolution>
            <resolution>
                  <width>2410</width>
                  <height>1080</height>
                  <refresh_rate>60</refresh_rate>
            </resolution>
      </resolutions>
</vdd_settings>
";

    fn sizes(xml: &str) -> Vec<(u32, u32)> {
        listed_modes(xml)
            .unwrap()
            .iter()
            .map(|l| (l.width, l.height))
            .collect()
    }

    #[test]
    fn adds_a_mode_to_the_default_file_keeping_everything_else() {
        let new = add_mode(DEFAULT, MODE).unwrap().unwrap();
        let block = "        <resolution>
            <width>2560</width>
            <height>1600</height>
            <refresh_rate>60</refresh_rate>
        </resolution>
";
        let at = DEFAULT.find("    </resolutions>").unwrap();
        assert_eq!(new, format!("{}{block}{}", &DEFAULT[..at], &DEFAULT[at..]));
        assert_eq!(
            sizes(&new),
            [(1920, 1080), (2560, 1440), (3840, 2160), (2560, 1600)]
        );
        // Idempotent: the size is listed now.
        assert_eq!(add_mode(&new, MODE).unwrap(), None);
        assert_eq!(add_mode(&new, Mode { hz: 120, ..MODE }).unwrap(), None);
    }

    #[test]
    fn follows_six_space_indentation_and_skips_listed_sizes() {
        assert_eq!(add_mode(SIX, MODE).unwrap(), None);
        let new = add_mode(
            SIX,
            Mode {
                width: 2800,
                height: 1752,
                hz: 120,
            },
        )
        .unwrap()
        .unwrap();
        assert!(new.contains(
            "            </resolution>
            <resolution>
                  <width>2800</width>
                  <height>1752</height>
                  <refresh_rate>120</refresh_rate>
            </resolution>
      </resolutions>
</vdd_settings>"
        ));
        assert_eq!(
            listed_modes(&new).unwrap().last().unwrap().refresh,
            Some(120.0)
        );
    }

    #[test]
    fn keeps_crlf_line_endings_and_tabs() {
        let xml = "<vdd_settings>\r\n\t<resolutions>\r\n\t\t<resolution>\r\n\t\t\t<width>1920</width>\r\n\t\t\t<height>1080</height>\r\n\t\t\t<refresh_rate>60</refresh_rate>\r\n\t\t</resolution>\r\n\t</resolutions>\r\n</vdd_settings>\r\n";
        let new = add_mode(xml, MODE).unwrap().unwrap();
        assert!(new.contains("\t\t</resolution>\r\n\t\t<resolution>\r\n\t\t\t<width>2560</width>\r\n\t\t\t<height>1600</height>\r\n\t\t\t<refresh_rate>60</refresh_rate>\r\n\t\t</resolution>\r\n\t</resolutions>\r\n"));
        assert!(!new.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn ignores_commented_out_sections_and_modes() {
        let xml = "<vdd_settings>
  <!-- <resolutions><resolution><width>2560</width><height>1600</height></resolution></resolutions> -->
  <resolutions>
    <!-- <resolution><width>2560</width><height>1600</height></resolution> -->
  </resolutions>
</vdd_settings>
";
        assert!(sizes(xml).is_empty());
        let new = add_mode(xml, MODE).unwrap().unwrap();
        assert_eq!(sizes(&new), [(2560, 1600)]);
        // No entries to copy: one step deeper than </resolutions>, the step
        // being <resolutions>' own indentation.
        assert!(new.contains(
            "-->
    <resolution>
      <width>2560</width>
      <height>1600</height>
      <refresh_rate>60</refresh_rate>
    </resolution>
  </resolutions>"
        ));
    }

    #[test]
    fn one_line_files_stay_on_one_line() {
        let xml = "<vdd_settings><resolutions><resolution><width>1920</width><height>1080</height><refresh_rate>60</refresh_rate></resolution></resolutions></vdd_settings>";
        let new = add_mode(xml, MODE).unwrap().unwrap();
        assert_eq!(
            new,
            "<vdd_settings><resolutions><resolution><width>1920</width><height>1080</height><refresh_rate>60</refresh_rate></resolution><resolution><width>2560</width><height>1600</height><refresh_rate>60</refresh_rate></resolution></resolutions></vdd_settings>"
        );
    }

    #[test]
    fn gives_up_without_a_resolutions_section() {
        for xml in [
            "<vdd_settings><monitors><count>1</count></monitors></vdd_settings>",
            "<vdd_settings><resolutions/></vdd_settings>",
            "<vdd_settings><resolutions >",
            "<vdd_settings><!-- <resolutions></resolutions> --></vdd_settings>",
        ] {
            let err = add_mode(xml, MODE).unwrap_err();
            assert!(err.contains("<resolutions>"), "{xml}: {err}");
        }
    }

    #[test]
    fn reads_odd_but_valid_entries() {
        let xml = "<resolutions>
  <resolution> <width> 1920 </width><height>1080</height><refresh_rate>59.94</refresh_rate></resolution>
  <resolution><width>oops</width><height>1</height></resolution>
  <resolution><width>800</width><height>600</height></resolution>
</resolutions>";
        assert_eq!(
            listed_modes(xml).unwrap(),
            [
                Listed {
                    width: 1920,
                    height: 1080,
                    refresh: Some(59.94)
                },
                Listed {
                    width: 800,
                    height: 600,
                    refresh: None
                }
            ]
        );
    }

    #[test]
    fn parses_mode_arguments() {
        assert_eq!(Mode::parse("2560x1600@60"), Ok(MODE));
        assert_eq!(Mode::parse(" 2560X1600 @ 60 "), Ok(MODE));
        assert_eq!(Mode::parse("2560x1600"), Ok(MODE));
        assert_eq!(
            Mode::parse("2410x1080@120"),
            Ok(Mode {
                width: 2410,
                height: 1080,
                hz: 120
            })
        );
        for bad in [
            "",
            "2560",
            "2560x",
            "x1600",
            "2560x1600@",
            "axb@60",
            "2560x1600@0",
            "100x100@60",
            "2560x99999@60",
            "-1x5@60",
        ] {
            assert!(Mode::parse(bad).is_err(), "{bad:?} parsed");
        }
        assert_eq!(MODE.to_string(), "2560x1600@60");
        assert_eq!(Mode::parse(&MODE.to_string()), Ok(MODE));
    }

    #[test]
    fn picks_the_refresh_rate_and_frequency() {
        assert_eq!(refresh_for(60), 60);
        assert_eq!(refresh_for(120), 120);
        assert_eq!(refresh_for(0), 60);
        assert_eq!(refresh_for(1000), 60);
        let offered = [(1920, 1080, 60), (2560, 1600, 60), (2560, 1600, 120)];
        assert_eq!(frequency_for(&offered, 2560, 1600, 120), Some(Some(120)));
        assert_eq!(frequency_for(&offered, 2560, 1600, 90), Some(None));
        assert_eq!(frequency_for(&offered, 2410, 1080, 60), None);
        assert_eq!(frequency_for(&[], 2410, 1080, 60), None);
    }

    #[test]
    fn pipe_messages_are_utf16le_without_terminator() {
        assert_eq!(pipe_message("PING"), b"P\0I\0N\0G\0");
        assert_eq!(pipe_message("RELOAD_DRIVER").len(), 26);
    }

    #[test]
    fn spots_the_helper_launch() {
        let args = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            helper_arg(args(&["bredvid.exe", "--vdd-add-mode", "2560x1600@60"])),
            Some(Helper::AddMode("2560x1600@60".into()))
        );
        assert_eq!(
            helper_arg(args(&["bredvid.exe", "--vdd-add-mode"])),
            Some(Helper::AddMode(String::new()))
        );
        assert_eq!(
            helper_arg(args(&["bredvid.exe", "--vdd-set-count", "2"])),
            Some(Helper::SetCount("2".into()))
        );
        assert_eq!(parse_count("2"), Ok(2));
        assert_eq!(parse_count(" 16 "), Ok(16));
        for bad in ["", "0", "17", "-1", "two"] {
            assert!(parse_count(bad).is_err(), "{bad:?} parsed");
        }
        assert_eq!(helper_arg(args(&["bredvid.exe", "--minimized"])), None);
        assert_eq!(
            helper_arg(args(&["bredvid.exe", "--port", "1", "--vdd-add-mode"])),
            None
        );
        assert_eq!(helper_arg(args(&["bredvid.exe"])), None);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bredvid-vdd-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn edits_the_file_atomically_and_once() {
        let dir = scratch("file");
        let path = dir.join(SETTINGS_FILE);
        fs::write(&path, DEFAULT).unwrap();
        assert_eq!(add_mode_to_file(&path, MODE), Ok(true));
        assert_eq!(add_mode_to_file(&path, MODE), Ok(false));
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, add_mode(DEFAULT, MODE).unwrap().unwrap());
        // Only the settings file is left: the temp file was renamed over it.
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let missing = add_mode_to_file(&dir.join("nope.xml"), MODE).unwrap_err();
        assert!(matches!(missing, FileError::Other(m) if m.contains("doesn't exist")));
        fs::write(&path, "<vdd_settings/>").unwrap();
        assert!(
            matches!(add_mode_to_file(&path, MODE), Err(FileError::Other(m)) if m.contains("<resolutions>"))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_means_denied() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("denied");
        let path = dir.join(SETTINGS_FILE);
        fs::write(&path, DEFAULT).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        // root ignores permissions; then there's nothing to check.
        let writable = fs::File::create(dir.join("probe")).is_ok();
        let result = add_mode_to_file(&path, MODE);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        if !writable {
            assert!(matches!(result, Err(FileError::Denied(m)) if m.contains("can't write")));
            assert_eq!(fs::read_to_string(&path).unwrap(), DEFAULT);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remembers_prompts_and_noes() {
        let mut m = Memory::new();
        let t = Instant::now();
        assert_eq!(m.ask(MODE, t), Ask::Launch);
        assert_eq!(m.ask(MODE, t), Ask::AlreadyOpen);
        m.prompt_done(MODE, true, t);
        assert_eq!(
            m.ask(MODE, t + Duration::from_secs(60)),
            Ask::DeclinedRecently
        );
        let other = Mode {
            width: 2410,
            height: 1080,
            hz: 60,
        };
        assert_eq!(m.ask(other, t), Ask::Launch);
        m.prompt_done(other, false, t);
        assert_eq!(m.ask(MODE, t + HOLD_OFF), Ask::Launch);
    }

    // ---- the steps, against a fake Windows

    const TAB: Request = Request {
        width: 2560,
        height: 1600,
        fps: 60,
        display: String::new(),
    };

    /// After a reload the display is gone for a while, then back under
    /// another name with new modes (and maybe another size).
    struct Back {
        gone: Duration,
        name: &'static str,
        modes: Vec<(u32, u32, u32)>,
        size: Option<(u32, u32)>,
    }

    struct Fake {
        start: Instant,
        now: Duration,
        vdd: Option<Vdd>,
        offered: Vec<(u32, u32, u32)>,
        switch_result: Result<(), String>,
        /// How long a switch takes to show; None: it never does.
        switch_shows_after: Option<Duration>,
        switching: Option<(Duration, u32, u32)>,
        file: Result<bool, FileError>,
        reload_result: Result<(), String>,
        /// What a reload does to the display.
        back: Option<Back>,
        /// When the display comes back, and how.
        returning: Option<(Duration, Back)>,
        admin_result: Result<(), String>,
        calls: Vec<String>,
    }

    impl Fake {
        fn new(width: u32, height: u32, offered: &[(u32, u32, u32)]) -> Self {
            Self {
                start: Instant::now(),
                now: Duration::ZERO,
                vdd: Some(Vdd {
                    device_name: r"\\.\DISPLAY11".into(),
                    width,
                    height,
                }),
                offered: offered.to_vec(),
                switch_result: Ok(()),
                switch_shows_after: Some(Duration::from_millis(600)),
                switching: None,
                file: Ok(true),
                reload_result: Ok(()),
                back: None,
                returning: None,
                admin_result: Ok(()),
                calls: Vec::new(),
            }
        }

        fn elapsed(&self) -> Duration {
            self.now
        }
    }

    impl Backend for Fake {
        fn vdd(&mut self) -> Option<Vdd> {
            if let Some((at, back)) = self.returning.take() {
                if self.now < at {
                    self.returning = Some((at, back));
                    return None;
                }
                let old = self.vdd.take().unwrap();
                let (width, height) = back.size.unwrap_or((old.width, old.height));
                self.vdd = Some(Vdd {
                    device_name: back.name.into(),
                    width,
                    height,
                });
                self.offered = back.modes;
            }
            if let Some((at, w, h)) = self.switching
                && self.now >= at
            {
                let v = self.vdd.as_mut().unwrap();
                (v.width, v.height) = (w, h);
                self.switching = None;
            }
            self.vdd.clone()
        }

        fn offered(&mut self, _: &str) -> Vec<(u32, u32, u32)> {
            self.offered.clone()
        }

        fn switch(&mut self, device: &str, w: u32, h: u32, hz: Option<u32>) -> Result<(), String> {
            self.calls.push(format!("switch {device} {w}x{h} {hz:?}"));
            self.now += Duration::from_millis(800); // ChangeDisplaySettingsEx blocks a while
            if self.switch_result.is_ok()
                && let Some(after) = self.switch_shows_after
            {
                self.switching = Some((self.now + after, w, h));
            }
            self.switch_result.clone()
        }

        fn settings_path(&mut self) -> PathBuf {
            PathBuf::from(r"C:\VirtualDisplayDriver\vdd_settings.xml")
        }

        fn add_to_file(&mut self, _: &Path, mode: Mode) -> Result<bool, FileError> {
            self.calls.push(format!("add {mode}"));
            self.file.clone()
        }

        fn reload(&mut self, until: Instant) -> Result<(), String> {
            self.calls.push("reload".into());
            assert!(until <= self.start + BUDGET);
            self.now += Duration::from_millis(300);
            if let Some(back) = self.back.take() {
                self.returning = Some((self.now + back.gone, back));
            }
            self.reload_result.clone()
        }

        fn ask_admin(&mut self, mode: Mode) -> Result<(), String> {
            self.calls.push(format!("ask_admin {mode}"));
            self.admin_result.clone()
        }
    }

    impl Clocked for Fake {
        fn now(&self) -> Instant {
            self.start + self.now
        }

        fn sleep(&mut self, d: Duration) {
            self.now += d;
        }
    }

    fn go(fake: &mut Fake, memory: &Mutex<Memory>) -> (Outcome, Vec<String>) {
        go_req(fake, memory, &TAB, &|| false)
    }

    fn go_req(
        fake: &mut Fake,
        memory: &Mutex<Memory>,
        req: &Request,
        cancel: &dyn Fn() -> bool,
    ) -> (Outcome, Vec<String>) {
        let lines = RefCell::new(Vec::new());
        let outcome = run(fake, req, memory, cancel, &|l| lines.borrow_mut().push(l));
        assert!(
            fake.elapsed() <= BUDGET,
            "took {:?}: {:?}",
            fake.elapsed(),
            lines.borrow()
        );
        (outcome, lines.into_inner())
    }

    #[test]
    fn nothing_to_do_when_the_size_already_matches() {
        let mut fake = Fake::new(2560, 1600, &[]);
        let (outcome, lines) = go(&mut fake, &Mutex::new(Memory::new()));
        assert_eq!(outcome, Outcome::Matched);
        assert!(fake.calls.is_empty() && lines.is_empty());
    }

    #[test]
    fn switches_to_an_offered_mode_at_the_devices_rate() {
        let mut fake = Fake::new(
            1920,
            1080,
            &[(1920, 1080, 60), (2560, 1600, 60), (2560, 1600, 120)],
        );
        let (outcome, lines) = go(&mut fake, &Mutex::new(Memory::new()));
        assert_eq!(outcome, Outcome::Matched);
        assert_eq!(fake.calls, [r"switch \\.\DISPLAY11 2560x1600 Some(60)"]);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains("is now 2560x1600"), "{lines:?}");

        // A rate it doesn't offer at that size: Windows picks.
        let mut fake = Fake::new(1920, 1080, &[(2560, 1600, 60)]);
        let req = Request { fps: 90, ..TAB };
        let (outcome, _) = go_req(&mut fake, &Mutex::new(Memory::new()), &req, &|| false);
        assert_eq!(outcome, Outcome::Matched);
        assert_eq!(fake.calls, [r"switch \\.\DISPLAY11 2560x1600 None"]);
    }

    #[test]
    fn adds_the_mode_reloads_and_switches_the_display_that_comes_back() {
        let mut fake = Fake::new(1920, 1080, &[(1920, 1080, 60)]);
        fake.back = Some(Back {
            gone: Duration::from_millis(1500),
            name: r"\\.\DISPLAY12",
            modes: vec![(1920, 1080, 60), (2560, 1600, 60)],
            size: None,
        });
        let (outcome, lines) = go(&mut fake, &Mutex::new(Memory::new()));
        assert_eq!(outcome, Outcome::Matched, "{lines:?}");
        assert_eq!(
            fake.calls,
            [
                "add 2560x1600@60",
                "reload",
                r"switch \\.\DISPLAY12 2560x1600 Some(60)"
            ]
        );
        assert!(
            lines
                .last()
                .unwrap()
                .contains(r"\\.\DISPLAY12 is now 2560x1600")
        );
    }

    #[test]
    fn a_reload_that_brings_the_size_by_itself_needs_no_switch() {
        let mut fake = Fake::new(1920, 1080, &[]);
        fake.file = Ok(false); // listed, but the driver hadn't been reloaded
        fake.back = Some(Back {
            gone: Duration::from_millis(500),
            name: r"\\.\DISPLAY12",
            modes: vec![(2560, 1600, 60)],
            // Windows brings it back at the size it last had for it.
            size: Some((2560, 1600)),
        });
        let (outcome, lines) = go(&mut fake, &Mutex::new(Memory::new()));
        assert_eq!(outcome, Outcome::Matched);
        assert_eq!(fake.calls, ["add 2560x1600@60", "reload"]);
        assert!(
            lines.iter().any(|l| l.contains("listed there already")),
            "{lines:?}"
        );
        assert!(
            lines.last().unwrap().contains("is back at 2560x1600"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_protected_file_asks_for_admin_once_and_refuses_the_connection() {
        let memory = Mutex::new(Memory::new());
        let mut fake = Fake::new(1920, 1080, &[(1920, 1080, 60)]);
        fake.file = Err(FileError::Denied("can't write C:\\VirtualDisplayDriver\\vdd_settings.xml: Access is denied. (os error 5)".into()));
        let (outcome, _) = go(&mut fake, &memory);
        let msg = "Windows is asking to let Bredvid add 2560x1600 to the virtual display. Allow it on the PC, then connect again.";
        assert_eq!(outcome, Outcome::Refuse(msg.into()));
        assert_eq!(fake.calls, ["add 2560x1600@60", "ask_admin 2560x1600@60"]);

        // Reconnecting while the prompt is up: the same answer, no second prompt.
        fake.calls.clear();
        assert_eq!(go(&mut fake, &memory).0, Outcome::Refuse(msg.into()));
        assert_eq!(fake.calls, ["add 2560x1600@60"]);

        // Declined: stream at the current size for a while, without asking.
        lock(&memory).prompt_done(MODE, true, fake.now());
        fake.calls.clear();
        let (outcome, lines) = go(&mut fake, &memory);
        assert_eq!(outcome, Outcome::Unchanged);
        assert_eq!(fake.calls, ["add 2560x1600@60"]);
        assert!(lines.last().unwrap().contains("declined"), "{lines:?}");
    }

    #[test]
    fn a_helper_that_wont_start_streams_at_the_current_size() {
        let memory = Mutex::new(Memory::new());
        let mut fake = Fake::new(1920, 1080, &[]);
        fake.file = Err(FileError::Denied("access denied".into()));
        fake.admin_result = Err("couldn't start the administrator helper: no exe".into());
        assert_eq!(go(&mut fake, &memory).0, Outcome::Unchanged);
        // Not stuck as "prompt open": the next try launches again.
        assert_eq!(lock(&memory).ask(MODE, fake.now()), Ask::Launch);
    }

    #[test]
    fn failures_are_logged_and_change_nothing() {
        // No pipe.
        let mut fake = Fake::new(1920, 1080, &[]);
        fake.reload_result = Err("its control pipe isn't there".into());
        let (outcome, lines) = go(&mut fake, &Mutex::new(Memory::new()));
        assert_eq!(outcome, Outcome::Unchanged);
        assert_eq!(fake.calls, ["add 2560x1600@60", "reload"]);
        assert!(lines.last().unwrap().contains("control pipe"), "{lines:?}");
        assert!(
            lines
                .last()
                .unwrap()
                .contains("streaming at its current size")
        );

        // No <resolutions> section.
        let mut fake = Fake::new(1920, 1080, &[]);
        fake.file = Err(FileError::Other(
            "vdd_settings.xml: it has no <resolutions> section to add a mode to".into(),
        ));
        assert_eq!(
            go(&mut fake, &Mutex::new(Memory::new())).0,
            Outcome::Unchanged
        );
        assert_eq!(fake.calls, ["add 2560x1600@60"]);

        // Windows refuses the mode.
        let mut fake = Fake::new(1920, 1080, &[(2560, 1600, 60)]);
        fake.switch_result = Err("Windows says the display doesn't support that mode".into());
        let (outcome, lines) = go(&mut fake, &Mutex::new(Memory::new()));
        assert_eq!(outcome, Outcome::Unchanged);
        assert!(
            lines.last().unwrap().contains("doesn't support"),
            "{lines:?}"
        );

        // Accepted, but the size never shows: gives up inside the budget.
        let mut fake = Fake::new(1920, 1080, &[(2560, 1600, 60)]);
        fake.switch_shows_after = None;
        let (outcome, lines) = go(&mut fake, &Mutex::new(Memory::new()));
        assert_eq!(outcome, Outcome::Unchanged);
        assert!(lines.last().unwrap().contains("in time"), "{lines:?}");

        // The display is gone.
        let mut fake = Fake::new(1920, 1080, &[]);
        fake.vdd = None;
        assert_eq!(
            go(&mut fake, &Mutex::new(Memory::new())).0,
            Outcome::Unchanged
        );
        assert!(fake.calls.is_empty());
    }

    #[test]
    fn a_reload_that_never_offers_the_mode_isnt_repeated_right_away() {
        let memory = Mutex::new(Memory::new());
        let mut fake = Fake::new(1920, 1080, &[(1920, 1080, 60)]);
        fake.back = Some(Back {
            gone: Duration::from_millis(800),
            name: r"\\.\DISPLAY12",
            modes: vec![(1920, 1080, 60)],
            size: None,
        });
        let (outcome, lines) = go(&mut fake, &memory);
        assert_eq!(outcome, Outcome::Unchanged);
        assert!(
            lines.last().unwrap().contains("didn't offer it"),
            "{lines:?}"
        );
        // Time for the switch was kept free.
        assert!(fake.elapsed() <= BUDGET - SWITCH_RESERVE);

        let mut again = Fake::new(1920, 1080, &[(1920, 1080, 60)]);
        again.start = fake.start;
        again.now = fake.now + Duration::from_secs(5);
        let lines = RefCell::new(Vec::new());
        let outcome = run(&mut again, &TAB, &memory, &|| false, &|l| {
            lines.borrow_mut().push(l)
        });
        assert_eq!(outcome, Outcome::Unchanged);
        assert_eq!(again.calls, ["add 2560x1600@60"]);
        assert!(lines.borrow().last().unwrap().contains("a moment ago"));
    }

    #[test]
    fn a_stopped_session_stops_waiting() {
        let mut fake = Fake::new(1920, 1080, &[]);
        fake.back = Some(Back {
            gone: Duration::from_secs(60),
            name: r"\\.\DISPLAY12",
            modes: vec![(2560, 1600, 60)],
            size: None,
        });
        let polls = std::cell::Cell::new(0);
        let cancel = || {
            polls.set(polls.get() + 1);
            polls.get() > 3
        };
        let (outcome, _) = go_req(&mut fake, &Mutex::new(Memory::new()), &TAB, &cancel);
        assert_eq!(outcome, Outcome::Unchanged);
        assert!(
            fake.elapsed() < Duration::from_secs(2),
            "{:?}",
            fake.elapsed()
        );
        assert!(!fake.calls.iter().any(|c| c.starts_with("switch")));
    }
    // ---- the display count

    #[test]
    fn reads_and_raises_the_display_count_keeping_everything_else() {
        assert_eq!(monitor_count(DEFAULT), Ok(1));
        let two = set_count(DEFAULT, 2).unwrap().unwrap();
        assert_eq!(two, DEFAULT.replace("<count>1</count>", "<count>2</count>"));
        assert_eq!(monitor_count(&two), Ok(2));
        // Never lowered, and nothing to do when it asks for enough already.
        assert_eq!(set_count(&two, 2).unwrap(), None);
        assert_eq!(set_count(&two, 1).unwrap(), None);
        // Spaces inside the tag, CRLF, a commented-out decoy, a one-liner.
        let odd = "<vdd_settings>\r\n<!-- <monitors><count>9</count></monitors> -->\r\n\t<monitors>\r\n\t\t<count> 1 </count>\r\n\t</monitors>\r\n</vdd_settings>\r\n";
        assert_eq!(monitor_count(odd), Ok(1));
        assert_eq!(
            set_count(odd, 3).unwrap().unwrap(),
            odd.replace("<count> 1 </count>", "<count> 3 </count>")
        );
        let line = "<vdd_settings><monitors><count>0</count></monitors></vdd_settings>";
        assert_eq!(monitor_count(line), Ok(1), "VDD treats 0 as 1");
        assert_eq!(
            set_count(line, 2).unwrap().unwrap(),
            "<vdd_settings><monitors><count>2</count></monitors></vdd_settings>"
        );
        for bad in [
            "<vdd_settings><resolutions/></vdd_settings>",
            "<vdd_settings><monitors/></vdd_settings>",
            "<vdd_settings><monitors></monitors></vdd_settings>",
            "<vdd_settings><!-- <monitors><count>1</count></monitors> --></vdd_settings>",
        ] {
            let err = set_count(bad, 2).unwrap_err();
            assert!(err.contains("<count>"), "{bad}: {err}");
        }
    }

    #[test]
    fn raises_the_count_in_the_file_atomically() {
        let dir = scratch("count");
        let path = dir.join(SETTINGS_FILE);
        fs::write(
            &path,
            SIX.replace(
                "<vdd_settings>",
                "<vdd_settings>\n      <monitors><count>1</count></monitors>",
            ),
        )
        .unwrap();
        assert_eq!(set_count_in_file(&path, 2), Ok(true));
        assert_eq!(set_count_in_file(&path, 2), Ok(false));
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(monitor_count(&text), Ok(2));
        assert_eq!(sizes(&text).len(), 5, "the modes are untouched");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A fake driver for [`grow_steps`]: a reload takes the displays away for
    /// a while, then brings back as many as the file asks for (or not).
    struct Counting {
        start: Instant,
        now: Duration,
        screens: Vec<String>,
        count: u32,
        file: Result<(), FileError>,
        reload_result: Result<(), String>,
        /// How long the displays are gone after a reload.
        gone: Duration,
        /// Whether a reload brings the new count (RELOAD_DRIVER is unproven).
        reload_works: bool,
        back_at: Option<Duration>,
        admin_result: Result<(), String>,
        calls: Vec<String>,
    }

    fn screen(n: usize) -> String {
        format!(r"MONITOR\MTT1337\{{4d36e96e-e325-11ce-bfc1-08002be10318}}\{n:04}")
    }

    impl Counting {
        fn new(n: usize) -> Self {
            Self {
                start: Instant::now(),
                now: Duration::ZERO,
                screens: (1..=n).map(screen).collect(),
                count: n as u32,
                file: Ok(()),
                reload_result: Ok(()),
                gone: Duration::from_millis(1500),
                reload_works: true,
                back_at: None,
                admin_result: Ok(()),
                calls: Vec::new(),
            }
        }
    }

    impl Clocked for Counting {
        fn now(&self) -> Instant {
            self.start + self.now
        }

        fn sleep(&mut self, d: Duration) {
            self.now += d;
        }
    }

    impl CountBackend for Counting {
        fn screens(&mut self) -> Option<Vec<String>> {
            if let Some(at) = self.back_at {
                if self.now < at {
                    return Some(Vec::new());
                }
                self.back_at = None;
                let n = if self.reload_works {
                    self.count as usize
                } else {
                    self.screens.len()
                };
                self.screens = (1..=n).map(screen).collect();
            }
            Some(self.screens.clone())
        }

        fn settings_path(&mut self) -> PathBuf {
            PathBuf::from(r"C:\ProgramData\Bredvid\Display\vdd_settings.xml")
        }

        fn set_count(&mut self, _: &Path, count: u32) -> Result<bool, FileError> {
            self.calls.push(format!("count {count}"));
            self.file.clone()?;
            let changed = count > self.count;
            self.count = self.count.max(count);
            Ok(changed)
        }

        fn reload(&mut self, until: Instant) -> Result<(), String> {
            self.calls.push("reload".into());
            assert!(until <= self.start + BUDGET);
            self.now += Duration::from_millis(300);
            if self.reload_result.is_ok() {
                self.back_at = Some(self.now + self.gone);
            }
            self.reload_result.clone()
        }

        fn ask_admin_count(&mut self, count: u32) -> Result<(), String> {
            self.calls.push(format!("ask_admin_count {count}"));
            self.admin_result.clone()
        }
    }

    fn grow_fake(fake: &mut Counting, want: usize, memory: &Mutex<Memory>) -> (Grown, Vec<String>) {
        let lines = RefCell::new(Vec::new());
        let until = fake.now() + BUDGET - Duration::from_secs(1);
        let grown = grow_steps(fake, want, until, memory, &|| false, &|l| {
            lines.borrow_mut().push(l)
        });
        assert!(fake.now <= BUDGET, "took {:?}", fake.now);
        (grown, lines.into_inner())
    }

    #[test]
    fn grows_by_one_display_and_names_the_new_one() {
        let mut fake = Counting::new(1);
        let (grown, lines) = grow_fake(&mut fake, 2, &Mutex::new(Memory::new()));
        assert_eq!(grown, Grown::Added(vec![screen(2)]), "{lines:?}");
        assert_eq!(fake.calls, ["count 2", "reload"]);
        assert!(lines.iter().any(|l| l.contains("blanks")), "{lines:?}");
        assert!(
            lines.last().unwrap().contains("has 2 displays"),
            "{lines:?}"
        );

        // Enough already: nothing happens.
        let (grown, _) = grow_fake(&mut fake, 2, &Mutex::new(Memory::new()));
        assert_eq!(grown, Grown::Added(vec![]));
        assert_eq!(fake.calls.len(), 2);
    }

    #[test]
    fn a_reload_that_adds_nothing_fails_inside_the_budget_and_isnt_repeated() {
        let memory = Mutex::new(Memory::new());
        let mut fake = Counting::new(1);
        fake.reload_works = false;
        let (grown, lines) = grow_fake(&mut fake, 2, &memory);
        assert!(
            matches!(&grown, Grown::Failed(why) if why.contains("didn't add a display")),
            "{grown:?} {lines:?}"
        );
        assert!(fake.now <= BUDGET - Duration::from_secs(1));
        // The next device doesn't wait again: it fails at once.
        let calls = fake.calls.len();
        let (grown, _) = grow_fake(&mut fake, 2, &memory);
        assert!(matches!(&grown, Grown::Failed(why) if why.contains("a moment ago")));
        assert_eq!(fake.calls.len(), calls);

        // No pipe at all.
        let mut fake = Counting::new(1);
        fake.reload_result = Err("its control pipe isn't there".into());
        let (grown, _) = grow_fake(&mut fake, 2, &Mutex::new(Memory::new()));
        assert!(matches!(&grown, Grown::Failed(why) if why.contains("control pipe")));
    }

    #[test]
    fn no_time_left_fails_without_touching_anything() {
        let memory = Mutex::new(Memory::new());
        let mut fake = Counting::new(1);
        let until = fake.now() + Duration::from_millis(500);
        let grown = grow_steps(&mut fake, 2, until, &memory, &|| false, &|_| {});
        assert!(matches!(&grown, Grown::Failed(why) if why.contains("no time")));
        assert!(fake.calls.is_empty());
        // Not remembered as a failed reload: the next device tries.
        assert_eq!(
            grow_fake(&mut fake, 2, &memory).0,
            Grown::Added(vec![screen(2)])
        );
    }

    #[test]
    fn a_protected_file_asks_for_admin_once_then_fails_after_a_no() {
        let memory = Mutex::new(Memory::new());
        let mut fake = Counting::new(1);
        fake.file = Err(FileError::Denied(
            "can't write vdd_settings.xml: Access is denied. (os error 5)".into(),
        ));
        let (grown, _) = grow_fake(&mut fake, 2, &memory);
        assert_eq!(grown, Grown::Refuse(count_admin_message()));
        assert_eq!(fake.calls, ["count 2", "ask_admin_count 2"]);
        // While the prompt is up: the same answer, no second prompt.
        assert_eq!(
            grow_fake(&mut fake, 2, &memory).0,
            Grown::Refuse(count_admin_message())
        );
        assert_eq!(fake.calls.len(), 3);
        // Declined: fail (the caller falls back), without asking again.
        lock(&memory).count_prompt_done(true, fake.now());
        let (grown, _) = grow_fake(&mut fake, 2, &memory);
        assert!(matches!(&grown, Grown::Failed(why) if why.contains("declined")));
        assert!(!fake.calls.last().unwrap().starts_with("ask_admin"));
        // A helper that can't start isn't left as an open prompt.
        let memory = Mutex::new(Memory::new());
        fake.admin_result = Err("no exe".into());
        assert!(matches!(
            grow_fake(&mut fake, 2, &memory).0,
            Grown::Failed(_)
        ));
        assert_eq!(lock(&memory).ask_count(fake.now()), Ask::Launch);
    }
}
