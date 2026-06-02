# Backend (Rust) Robustness Fixes

These are the non-audio Rust fixes. Each one addresses a concrete bug that could crash the app,
get it stuck, or produce wrong data. They are independent of the Windows audio work but ship in
the same commit.

---

## 1. Atomic Whisper model download

**File:** `src-tauri/src/stt/whisper.rs`

**Bug.** `download_model` streamed the HTTP body directly into the final destination file (e.g.
`ggml-base.en.bin`). If the download was interrupted (app closed, network dropped, power loss), a
**partial file** was left at that path. On the next launch, the readiness check is simply
`path.exists()`, so the app reported the model as **"ready"** — then failed to load it every time,
with no obvious way for the user to recover except manually deleting the file.

**Fix.** Download to a temporary file and only swap it into place once the download fully
succeeds:

```rust
let tmp = dest.with_extension("bin.partial");
let mut file = tokio::fs::File::create(&tmp).await?;
// ... stream chunks into `tmp`, emitting progress ...
file.flush().await?;
// On any error: delete `tmp` and return the error (no partial left behind).
// On success: atomic rename into place.
tokio::fs::rename(&tmp, &dest).await?;
```

Now the final path **only ever exists if the model is complete**. An interrupted download leaves
nothing (the `.partial` is removed), so the readiness check stays truthful.

---

## 2. Poison-safe mutex locks (embedding model)

**File:** `src-tauri/src/kb/embed.rs`

**Bug.** The embedding model is stored behind a `std::sync::Mutex` and accessed with
`.lock().unwrap()` in three places. A `std::sync::Mutex` becomes **poisoned** if a thread panics
while holding it; after that, every `.lock().unwrap()` *also* panics. So a single panic during
embedding could cascade into an app-wide crash.

**Fix.** Recover from poisoning instead of propagating it:

```rust
let lock = model.lock().unwrap_or_else(|e| e.into_inner());
```

`into_inner()` returns the guarded data even if the lock was poisoned. The embedding model is
just a handle to a loaded model — there's no broken invariant to protect — so recovering is the
correct behaviour.

---

## 3. Removed a panic in the Linux `parec` path

**File:** `src-tauri/src/audio/system.rs` (Linux backend)

**Bug.** `child.stdout.take().expect("parec stdout")` would panic the capture thread if the
handle was missing.

**Fix.** Handle the `None` case gracefully: kill the child, emit a `system-audio-status` failure,
and return — no panic.

---

## 4. Leap-year-correct dates

**File:** `src-tauri/src/meeting/library.rs`

**Bug.** `format_ts` computed dates from a Unix timestamp with:

```rust
let year = 1970 + days_since_epoch / 365;   // ignores leap years
let month = (day_of_year / 30) + 1;         // assumes 30-day months
```

This drifts by several days and gets months wrong — visible in exported Markdown meeting dates.

**Fix.** Replaced with the well-known **Howard Hinnant** civil-from-days algorithm (the same
correct one already used in the MCP binary, `bin/meetai_mcp.rs`), so both code paths now agree and
are calendar-correct:

```rust
fn days_to_ymd(days: i64) -> (i64, u8, u8) { /* exact Gregorian conversion */ }
```

No new dependency was added — porting the existing correct function was cleaner than pulling in a
date crate.

---

## 5. Clamp settings to sane ranges

**File:** `src-tauri/src/settings/mod.rs`

**Bug.** `nudge_interval_secs` and `nudge_threshold` were parsed with `unwrap_or(default)` but
otherwise unbounded. A corrupt or hand-edited value (e.g. a huge interval, or a threshold outside
`[0,1]`) could effectively disable the nudge feature with no indication why.

**Fix.** Clamp on read:

```rust
s.nudge_interval_secs = value.parse().unwrap_or(5).clamp(1, 3600);
s.nudge_threshold     = value.parse::<f32>().unwrap_or(0.65).clamp(0.0, 1.0);
```

---

## 6. Cross-platform DB path in the MCP binary

**File:** `src-tauri/src/bin/meetai_mcp.rs`

**Bug.** When the standalone MCP server isn't given an explicit `--db` path, it fell back to a
hardcoded Linux path: `$HOME/.local/share/...`. On Windows that location is wrong, so the MCP
server couldn't find the database.

**Fix.** A `default_data_dir()` helper that resolves the platform data directory the same way
Tauri's `app_data_dir()` does:

| OS | Location |
|---|---|
| Windows | `%APPDATA%` |
| macOS | `~/Library/Application Support` |
| Linux | `$XDG_DATA_HOME` or `~/.local/share` |

So the fallback path now matches where the app actually stores the DB on each OS.

---

## 7. Unified i16 normalization

**Files:** `src-tauri/src/audio/mic.rs`, `src-tauri/src/audio/system.rs`

Minor consistency fix: 16-bit samples are now normalized by `32768.0` everywhere (previously one
path divided by `i16::MAX` = 32767). The difference is inaudible but the code is now uniform.

---

## 8. VAD: force-flush long speech (pre-existing change)

**File:** `src-tauri/src/audio/vad.rs`

This change was already in the working tree before this pass (not authored here) but is part of
the same branch and was committed with it. It improves the energy-based VAD so that a long,
uninterrupted stretch of speech is **force-flushed** to Whisper after ~8 seconds instead of
waiting for a pause. It also shortens the silence "redemption" window (~1.5 s → ~0.6 s) so
segments end sooner after someone stops talking. Net effect: lower transcription latency during
monologues.
