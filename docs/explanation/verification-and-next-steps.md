# Verification & Next Steps

## How each change was verified

| Check | Command | Result |
|---|---|---|
| Backend compiles (Linux) | `cargo check` (app lib) | ✅ green |
| MCP binary compiles (Linux) | `cargo check --bin meetai_mcp` | ✅ green |
| Frontend type-check + build | `bun run build` (`tsc && vite build`) | ✅ green |
| Windows WASAPI API usage | isolated `cargo check --target x86_64-pc-windows-gnu` | ✅ green (after a fix) |

### The Windows type-check, and why it was done in isolation

The Windows `wasapi` code is `#[cfg(target_os = "windows")]`, so a normal Linux build never
compiles it. To gain confidence without a Windows machine, the goal was to type-check it against
the Windows target.

Two obstacles and how they were handled:

1. **Full app cross-compile is blocked locally.** Building the whole app for
   `x86_64-pc-windows-gnu` requires a MinGW C toolchain (`x86_64-w64-mingw32-gcc`) because a deep
   transitive dependency, `ring` (via `reqwest`/`rustls`), has a C build step. That toolchain
   isn't installed, so the full cross-build can't complete here.

2. **Solution: isolate the risky part.** The `wasapi` crate depends only on the pure-Rust
   `windows` crate (no C). So a tiny scratch crate was created containing **the exact WASAPI API
   calls** from `system.rs`, and type-checked with
   `cargo check --target x86_64-pc-windows-gnu`. This compiles `wasapi` + `windows` and validates
   every method name, argument, and type used.

**This caught a real bug.** The first run failed with:

```
error[E0061]: this method takes 1 argument but 2 arguments were supplied
```

`read_from_device_to_deque` in `wasapi` 0.15 takes only `&mut VecDeque<u8>` — the `block_align`
argument was wrong and was removed. After the fix, the isolated check passes clean. This is
exactly the kind of API-shape mistake that's easy to make when writing platform code blind, and
it's now fixed in `system.rs`.

> Note on `wasapi` versions: the crate's API changed between releases (newer 0.17+ uses a
> `StreamMode` enum and different method names). The code is pinned to and written against
> **`wasapi = "0.15"`** specifically. Don't bump this version without updating the loopback code
> to match the new API.

---

## The one thing that still needs a real Windows machine

Type-checking proves the code **compiles and uses the API correctly**. It does **not** prove the
loopback actually works at runtime — format negotiation, event timing, and whether Windows
delivers the rendered audio all need a live test.

### Manual test to run on Windows

1. Build and run the app on Windows:
   ```
   bun run tauri build
   ```
   (or `bun run tauri dev` for a dev build).
2. Start a meeting while audio is playing from another app (e.g. a YouTube video or a real call).
3. **Expected:**
   - No amber "only your microphone is being captured" banner appears.
   - Transcript segments labelled **"Speaker"** appear for the other audio (not just "You" from
     your mic).
4. Also confirm the MCP server finds the database under `%APPDATA%` (if you use the MCP
   integration).

If the banner *does* appear or no "Speaker" segments show up, the most likely culprits are the
WASAPI initialization parameters (`initialize_client` loopback flag / share mode) or the
mix-format byte conversion in `bytes_to_mono` — both are isolated in the
`windows_loopback` module in `src-tauri/src/audio/system.rs`.

---

## Build prerequisites reminder (Windows)

- Rust MSVC toolchain (`x86_64-pc-windows-msvc`) + Visual Studio Build Tools (for `ring`/whisper).
- `clang`/LLVM for `whisper-rs` (whisper.cpp C++ build).
- The first build is slow (whisper.cpp compiles from source).
- Download the Whisper model in-app before the first meeting.

---

## Commit reference

All of the above is in commit **`b82fec3`** ("fix: harden audio capture, downloads, and UI for
Windows + Linux") on branch **`feat/windows-support`**.
