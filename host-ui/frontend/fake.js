// A stand-in for the Tauri backend, for previews and screenshots in a plain
// browser. app.js loads it only when window.__TAURI__ is missing. It serves
// fixtures/<name>.json, answers the commands like the app would (in memory),
// emits "status" after changes, and fakes the once-a-second "stats" stream.
//
//   ?fixture=<name>   streaming (default), two-devices, wrong-size, waiting, nodriver, pairing, port-in-use
//   &stats=0          no fake stats
//   &reject=1         set_settings rejects (start with Windows failing)
//
// window.__BREDVID_FAKE__.emit(name, payload) sends any event by hand, e.g.
// emit("pair-request", {device: "Pixel 10 Pro", code: "482913", expires_in_s: 120}).
"use strict";

window.__BREDVID_FAKE__ = (() => {
  const P = new URLSearchParams(location.search);
  const listeners = {};
  let state = null;
  let codeDeadline = 0;
  let statsTimer = null;
  const clone = (v) => JSON.parse(JSON.stringify(v));
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));

  function emit(name, payload) {
    for (const cb of listeners[name] || []) cb({ event: name, payload: clone(payload) });
  }

  function snapshot() {
    const s = clone(state);
    if (s.pending_code) {
      const left = Math.ceil((codeDeadline - Date.now()) / 1000);
      if (left > 0) s.pending_code.expires_in_s = left;
      else state.pending_code = s.pending_code = null;
    }
    return s;
  }

  const changed = () => setTimeout(() => emit("status", snapshot()), 60);

  // The mock's seeded bitrate: ~19 Mbit/s while things move, ~0.2 when still.
  function mulberry32(a) {
    return () => {
      a |= 0;
      a = (a + 0x6d2b79f5) | 0;
      let t = Math.imul(a ^ (a >>> 15), 1 | a);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }
  // One seeded stream per device, so each line moves on its own.
  const streams = {};
  function nextSample(id) {
    const st = (streams[id] ||= { rnd: mulberry32(7373 + Object.keys(streams).length), run: { moving: false, left: 0, i: 0 } });
    const rnd = st.rnd;
    if (st.run.left <= 0) {
      const moving = !st.run.moving;
      st.run = { moving, left: moving ? 8 + Math.floor(rnd() * 14) : 3 + Math.floor(rnd() * 7), i: 0 };
    }
    st.run.left -= 1;
    st.run.i += 1;
    if (!st.run.moving) return { device_id: id, fps: 1, mbps: 0.2 + rnd() * 0.15 };
    return { device_id: id, fps: 58 + Math.round(rnd() * 2), mbps: st.run.i === 1 ? 9 + rnd() * 4 : 18.2 + rnd() * 2.2 };
  }

  function startStats() {
    if (statsTimer || P.get("stats") === "0" || !state.sessions.length) return;
    // A minute of history first, so a screenshot shows a full trace.
    state.sessions.forEach((x, n) => {
      for (let i = 0; i < 59; i++) emit("stats", nextSample(x.device_id));
      emit("stats", { device_id: x.device_id, fps: 60, mbps: n ? 7.4 : 19.2 });
    });
    statsTimer = setInterval(() => {
      for (const x of state.sessions) emit("stats", nextSample(x.device_id));
    }, 1000);
  }

  // The app's CSP has no connect-src for http, so fetch() can't read a fixture;
  // a hidden same-origin iframe can (frame-src falls back to default-src 'self').
  function readJSON(url) {
    return new Promise((resolve, reject) => {
      const f = document.createElement("iframe");
      f.hidden = true;
      f.onload = () => {
        try {
          const text = f.contentDocument.body.textContent;
          resolve(JSON.parse(text));
        } catch (e) {
          reject(new Error(`${url} isn't a fixture (${e.message})`));
        } finally {
          f.remove();
        }
      };
      f.src = url;
      document.body.append(f);
    });
  }

  async function load() {
    const name = P.get("fixture") || "streaming";
    state = await readJSON(`fixtures/${encodeURIComponent(name)}.json`);
    if (state.pending_code) codeDeadline = Date.now() + state.pending_code.expires_in_s * 1000;
    // "Now" is two minutes after the newest time stamp in the fixture.
    const times = [...state.sessions.map((x) => x.since), state.last_end?.at, ...state.devices.map((d) => d.last_seen)].filter(Boolean);
    const fixtureNow = (times.length ? Math.max(...times) : Date.now() / 1000) + 120;
    api.clockOffsetMs = fixtureNow * 1000 - Date.now();
  }

  // Bredvid's driver removes a device's display when its session ends.
  function dropDisplays(ended) {
    const names = new Set(ended.map((x) => x.display));
    state.displays = state.displays.filter((d) => !(d.is_virtual && names.has(d.device_name)));
  }

  async function invoke(cmd, args) {
    await sleep(150);
    console.info(`(fixture) ${cmd}`, args ?? "");
    switch (cmd) {
      case "get_state":
        // Stats start once the window has its first snapshot (it ignores them before).
        if (!statsTimer) setTimeout(startStats, 0);
        return snapshot();
      case "disconnect": {
        // With device_id: that device; without: every device.
        const id = args?.device_id;
        const gone = state.sessions.filter((x) => id === undefined || x.device_id === id);
        if (!gone.length) return false;
        const at = Math.round((Date.now() + api.clockOffsetMs) / 1000);
        for (const x of gone) {
          state.last_end = { device: x.device, device_id: x.device_id, reason: "disconnected", error: null, started: true, at };
          for (const d of state.devices) if (d.device_id === x.device_id) d.connected = false;
        }
        state.sessions = state.sessions.filter((x) => !gone.includes(x));
        dropDisplays(gone);
        changed();
        return true;
      }
      case "forget_device": {
        const before = state.devices.length;
        state.devices = state.devices.filter((d) => d.device_id !== args.device_id);
        dropDisplays(state.sessions.filter((x) => x.device_id === args.device_id));
        state.sessions = state.sessions.filter((x) => x.device_id !== args.device_id);
        changed();
        return state.devices.length !== before;
      }
      case "set_settings": {
        const s = args.settings;
        const clean = {
          bitrate_kbps: clamp(Math.round(s.bitrate_kbps), 1000, 100000),
          fps: clamp(Math.round(s.fps), 0, 240),
          connect_on_usb: !!s.connect_on_usb,
          start_with_windows: !!s.start_with_windows,
        };
        if (P.get("reject") === "1" && clean.start_with_windows !== state.settings.start_with_windows) {
          clean.start_with_windows = state.settings.start_with_windows;
          state.settings = clean;
          changed();
          throw "start with Windows: access to the Run key was denied (fixture)";
        }
        state.settings = clean;
        changed();
        return clone(clean);
      }
      case "move_display": {
        // Windows would refuse an overlap; the window never asks for one.
        const d = state.displays.find((x) => x.device_name === args.device_name);
        if (!d) throw `${args.device_name} isn't on the desktop any more`;
        Object.assign(d, { x: args.x, y: args.y });
        changed();
        return null;
      }
      case "open_display_settings":
      case "open_log":
      case "open_driver_help":
      case "quit":
        return null;
      default:
        throw `unknown command ${cmd}`;
    }
  }

  function listen(name, cb) {
    (listeners[name] ||= []).push(cb);
    return Promise.resolve(() => {
      listeners[name] = listeners[name].filter((f) => f !== cb);
    });
  }

  // Every command call, for the interaction checks.
  const calls = [];
  const logged = invoke;
  async function record(cmd, args) {
    calls.push({ cmd, args: args === undefined ? null : clone(args) });
    return logged(cmd, args);
  }

  const api = { load, invoke: record, listen, emit, clockOffsetMs: 0, state: () => state, calls };
  return api;
})();
