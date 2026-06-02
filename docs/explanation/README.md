# MeetAI — Robustness & Cross-Platform Hardening: Explanation

This folder documents, in detail, the changes made in the **robustness & Windows/Linux
hardening pass** committed as `b82fec3` on branch `feat/windows-support`.

## Why this pass happened

MeetAI was feature-complete (milestones M0–M10) but had been built and tested primarily on
Linux (Arch + PipeWire). A code audit found that the app was **not actually "complete and
working" on Windows**, plus a set of robustness bugs that could crash the app, get it stuck, or
produce wrong data on either platform. This pass fixes those issues so the app runs correctly on
both **Windows and Linux**.

The single biggest problem: **the app could not capture the other participants' audio on
Windows at all** — the core feature of a meeting assistant. Everything else is supporting
robustness work.

## What changed, at a glance

| Area | Problem | Fix |
|---|---|---|
| **Windows system audio** | `system.rs` was Linux-only (PulseAudio `parec`/monitor). Windows captured *nothing*, silently. | Native WASAPI loopback for Windows; status event + UI banner so failure is never silent. |
| Whisper download | Interrupted download left a partial file that looked "ready" but failed to load forever. | Download to `.partial`, atomically rename on success. |
| Embedding model | `std::Mutex::lock().unwrap()` panics if poisoned, cascading to a full crash. | Poison-safe locking. |
| Dates | Manual date math ignored leap years → wrong dates in exports/MCP. | Correct calendar algorithm. |
| Settings | Bad stored values could disable nudges forever. | Clamp to sane ranges. |
| MCP binary | Hardcoded Linux `$HOME/.local/share` path. | Cross-platform path (`%APPDATA%` on Windows). |
| Frontend | Screens span forever on a failed call; could persist an empty API key. | Error states + retry; empty-key guard; safe listener cleanup. |
| VAD (pre-existing) | Long uninterrupted speech delayed transcription unboundedly. | Force-flush long segments; shorter pause window. |

## Documents in this folder

1. **[windows-system-audio.md](windows-system-audio.md)** — the WASAPI loopback implementation,
   how audio capture works end-to-end, and why the Linux code didn't work on Windows. *(The
   most important and most complex change.)*
2. **[backend-robustness.md](backend-robustness.md)** — every Rust-side bug fix, with the
   before/after and the reasoning.
3. **[frontend-robustness.md](frontend-robustness.md)** — the React/TypeScript fixes.
4. **[verification-and-next-steps.md](verification-and-next-steps.md)** — how each change was
   verified, what could *not* be verified locally, and the one remaining manual test.

## TL;DR for a reviewer

- All changes compile: Linux `cargo check` (app + MCP binary) and `bun run build` (frontend)
  are green.
- The Windows-only WASAPI code is `#[cfg(target_os = "windows")]`-guarded and was type-checked
  against the Windows target in isolation (which caught and fixed one real API bug).
- **One thing still needs a real Windows machine:** confirming WASAPI loopback actually records
  the other party's voice at runtime. See `verification-and-next-steps.md`.
