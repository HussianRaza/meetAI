# Windows System Audio (WASAPI Loopback)

This is the largest and most important change in the pass. It makes MeetAI able to capture the
**other participants' audio** (the audio coming out of your speakers/headphones) on Windows.

---

## 1. Background: how MeetAI captures audio

A meeting assistant needs **two** audio streams:

1. **Microphone** — your own voice ("you").
2. **System / loopback audio** — what the meeting app plays through your speakers, i.e. everyone
   else's voice ("speaker").

In MeetAI both streams run on dedicated OS threads, each pushing raw `f32` samples into a single
Tokio channel. A pipeline task then resamples each chunk to 16 kHz, runs voice-activity detection
(VAD), and feeds detected speech segments to Whisper for transcription.

The wiring lives in `src-tauri/src/meeting/session.rs` (`launch_engine`):

```rust
// Mic capture thread
std::thread::spawn(move || audio::mic::capture_loop(mic_tx, mic_stop));

// System audio capture thread
let sys_app = app.clone();
std::thread::spawn(move || audio::system::capture_loop(sys_tx, sys_stop, sys_app));
```

Each `capture_loop` sends tuples of `(AudioSource, Vec<f32>, sample_rate)` and blocks until its
`stop` flag is set. This contract is the same on every platform — only the *implementation* of
system capture differs per OS.

- **Microphone capture** (`audio/mic.rs`) uses the cross-platform [`cpal`] crate and already
  worked on Windows and Linux. It was left essentially unchanged (only a tiny normalization
  tweak).
- **System capture** (`audio/system.rs`) was the problem.

[`cpal`]: https://crates.io/crates/cpal

---

## 2. Why the old code failed on Windows

The original `audio/system.rs` was written for Linux only. It tried two strategies:

1. **cpal monitor device** — scan input devices for one whose name contains `"monitor"`. On
   Linux, PulseAudio/PipeWire expose a "monitor" source for each output sink, so this finds the
   loopback. **Windows has no such device** — WASAPI does not expose loopback as a named capture
   device — so this always found nothing.
2. **`parec` subprocess** — fall back to spawning PulseAudio's `parec` command to read the
   monitor source. **`parec` does not exist on Windows.** The spawn failed.

The fatal part: when both failed, the function just `return`ed. No audio, **no error, no log the
user would see**. On Windows the app appeared to work but only ever recorded the microphone — and
the user had no idea the other half of the conversation was missing.

---

## 3. The fix: platform-split capture + WASAPI loopback

`audio/system.rs` is now split by compile-time target using `#[cfg]` attributes. A single public
entry point dispatches to the right backend:

```rust
pub fn capture_loop(tx, stop, app: tauri::AppHandle) {
    #[cfg(target_os = "linux")]
    linux::capture_loop(tx, stop, app);

    #[cfg(target_os = "windows")]
    windows_loopback::capture_loop(tx, stop, app);

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    { /* macOS/other: report "unsupported" */ }
}
```

- **`mod linux`** — the original cpal-monitor + `parec` code, preserved unchanged (apart from
  removing a panic and adding status reporting).
- **`mod windows_loopback`** — *new*. Native WASAPI loopback.
- **everything else** (e.g. macOS) — a no-op that reports the feature is unsupported.

Because each backend is behind a `#[cfg]`, the Windows code is only compiled on Windows and the
Linux build never sees the `wasapi` crate.

### 3.1 What WASAPI loopback is

WASAPI (Windows Audio Session API) is the modern Windows audio API. It has a special **loopback**
mode: you open the *render* (output) device — your speakers — but in *capture* mode with a
loopback flag. WASAPI then hands you a copy of everything being played to that device. That copy
is exactly the "other party" audio we want.

We use the [`wasapi`] crate (v0.15), a safe Rust wrapper over the raw COM interfaces, so we don't
have to write `unsafe` FFI by hand. It's added as a **Windows-only dependency** in `Cargo.toml`:

```toml
[target.'cfg(target_os = "windows")'.dependencies]
wasapi = "0.15"
```

[`wasapi`]: https://crates.io/crates/wasapi

### 3.2 The capture sequence

The new `windows_loopback::run` does the following (all on the dedicated capture thread):

1. **`initialize_mta()`** — initialise COM on this thread (WASAPI is COM-based).
2. **`get_default_device(&Direction::Render)`** — grab the current default output device. Using
   the *default render* device means we automatically follow the user's active output (speakers,
   headphones, HDMI, Bluetooth…).
3. **`get_iaudioclient()`** then **`get_mixformat()`** — read the device's mix format. From it we
   read the sample rate, channel count, block alignment, sample type (float/int) and bit depth.
   The mix format is whatever Windows is currently mixing at (commonly 48 kHz, 2-channel, 32-bit
   float).
4. **`initialize_client(&format, period, &Direction::Capture, &ShareMode::Shared, true)`** — the
   final `true` is the **loopback** flag. This is the line that turns "capture from the speakers"
   on.
5. **`set_get_eventhandle()` / `get_audiocaptureclient()` / `start_stream()`** — set up
   event-driven capture and start.
6. **Capture loop** — until `stop` is set:
   - `read_from_device_to_deque(&mut queue)` pulls available bytes into a `VecDeque<u8>`.
   - We slice complete frames out (`queue.len() / block_align`), convert them to **mono `f32`**
     (see below), and `try_send` them into the pipeline with the device's sample rate. The
     existing pipeline resamples to 16 kHz, so we don't resample here.
   - `wait_for_event(200)` blocks up to 200 ms for the next buffer, keeping us responsive to the
     stop flag even during silence.
7. **`stop_stream()`** on exit.

### 3.3 Byte → mono conversion

WASAPI delivers interleaved raw bytes in whatever the mix format is. `bytes_to_mono` handles the
three realistic cases and averages channels down to mono:

| Mix format | Conversion |
|---|---|
| 32-bit float | `f32::from_le_bytes(...)` directly |
| 16-bit int | `i16 / 32768.0` |
| 32-bit int | `i32 / 2147483648.0` |

The result is `f32` samples in `[-1, 1]`, the format Whisper expects — identical to what the mic
path produces, so the rest of the pipeline is unchanged.

---

## 4. Making failure visible (no more silent loss)

Previously, if system audio couldn't be captured (on *any* OS), the user was never told. Now
every backend emits a Tauri event exactly once when it knows its status:

```rust
// system-audio-status payload
{ ok: bool, backend: "wasapi" | "cpal" | "parec" | "none", detail: String }
```

- On success: `ok: true` with the backend name.
- On failure (no monitor on Linux, `parec` missing, WASAPI error, unsupported OS): `ok: false`
  with a human-readable reason.

The frontend (`src/routes/LiveSession.tsx`) listens for this event and shows a non-blocking amber
**warning banner** during recording, e.g. *"Only your microphone is being captured — system /
other-party audio is unavailable on this device."* The user now knows immediately if they're only
recording half the conversation.

> Timing note: the capture thread is spawned *after* `meeting_start` returns, and the banner
> listener is attached when the recording screen mounts (also after `meeting_start` returns), so
> the listener is in place before the event fires.

---

## 5. Files touched

| File | Change |
|---|---|
| `src-tauri/src/audio/system.rs` | Rewritten: platform split + WASAPI loopback + status events |
| `src-tauri/src/meeting/session.rs` | Pass `AppHandle` into the system capture thread |
| `src-tauri/src/audio/mic.rs` | i16 normalization tweak (`/32768`) |
| `src-tauri/Cargo.toml` | Windows-only `wasapi = "0.15"` dependency |
| `src/routes/LiveSession.tsx` | Listen for `system-audio-status`, render warning banner |

## 6. Status

The WASAPI code type-checks cleanly against the Windows target, but **loopback behaviour can only
be confirmed by running on Windows**. See `verification-and-next-steps.md`.
