# MeetAI — Documentation & Explanation

This folder is the detailed documentation for the MeetAI project: **what the whole system is and
how every part works**, a **presentation script** for defending the project, and a record of the
**robustness & Windows/Linux hardening pass**.

## Where to start

| If you want to… | Read |
|---|---|
| Understand the project quickly | [project-overview.md](project-overview.md) |
| See the architecture visually | [architecture-diagrams.md](architecture-diagrams.md) |
| Read the code in detail (Rust) | [backend-walkthrough.md](backend-walkthrough.md) |
| Read the code in detail (UI) | [frontend-walkthrough.md](frontend-walkthrough.md) |
| Understand the database | [data-model.md](data-model.md) |
| Present / defend the project | [presentation-script.md](presentation-script.md) |
| Understand the hardening pass | the four robustness docs (below) |

## All documents

### Understand the whole project
- **[project-overview.md](project-overview.md)** — what MeetAI is, the full technology stack, and
  the repository layout.
- **[architecture-diagrams.md](architecture-diagrams.md)** — 8 Mermaid diagrams (system
  architecture, live pipeline, nudge loop, post-meeting jobs, KB indexing/search, DB schema,
  thread model, screen flow). **These are the slide diagrams.**
- **[backend-walkthrough.md](backend-walkthrough.md)** — module-by-module, function-by-function
  tour of the Rust core.
- **[frontend-walkthrough.md](frontend-walkthrough.md)** — the React/TypeScript side, the IPC
  contract, stores, screens, and the overlay window.
- **[data-model.md](data-model.md)** — every SQLite table, column, and the embedding format.

### Present the project
- **[presentation-script.md](presentation-script.md)** — a slide-by-slide talking script (which
  diagram to show on each slide), a demo flow, and prepared Q&A answers.

### The Windows/Linux robustness pass (commit `b82fec3`, branch `feat/windows-support`)
- **[windows-system-audio.md](windows-system-audio.md)** — the WASAPI loopback implementation in
  depth (the largest change).
- **[backend-robustness.md](backend-robustness.md)** — every Rust-side bug fix, before/after.
- **[frontend-robustness.md](frontend-robustness.md)** — the React/TypeScript fixes.
- **[verification-and-next-steps.md](verification-and-next-steps.md)** — how each change was
  verified and the one remaining manual Windows test.

---

# The robustness pass, in brief

MeetAI was feature-complete (milestones M0–M10) but had been built and tested primarily on Linux
(Arch + PipeWire). A code audit found the app was **not actually "complete and working" on
Windows**, plus a set of robustness bugs that could crash the app, get it stuck, or produce wrong
data on either platform. This pass fixes those so the app runs correctly on both **Windows and
Linux**.

The single biggest problem: **the app could not capture the other participants' audio on Windows
at all** — the core feature of a meeting assistant. Everything else is supporting robustness work.

## What changed, at a glance

| Area | Problem | Fix |
|---|---|---|
| **Windows system audio** | `system.rs` was Linux-only (PulseAudio `parec`/monitor). Windows captured *nothing*, silently. | Native WASAPI loopback for Windows; status event + UI banner so failure is never silent. |
| Whisper download | Interrupted download left a partial file that looked "ready" but failed to load forever. | Download to `.partial`, atomically rename on success. |
| Embedding model | `std::Mutex::lock().unwrap()` panics if poisoned, cascading to a full crash. | Poison-safe locking. |
| Dates | Manual date math ignored leap years → wrong dates in exports/MCP. | Correct calendar algorithm. |
| Settings | Bad stored values could disable nudges forever. | Clamp to sane ranges. |
| MCP binary | Hardcoded Linux `$HOME/.local/share` path. | Cross-platform path (`%APPDATA%` on Windows). |
| Frontend | Screens spun forever on a failed call; could persist an empty API key. | Error states + retry; empty-key guard; safe listener cleanup. |
| VAD (pre-existing) | Long uninterrupted speech delayed transcription unboundedly. | Force-flush long segments; shorter pause window. |

## TL;DR for a reviewer

- All changes compile: Linux `cargo check` (app + MCP binary) and `bun run build` (frontend) are
  green.
- The Windows-only WASAPI code is `#[cfg(target_os = "windows")]`-guarded and was type-checked
  against the Windows target in isolation (which caught and fixed one real API bug).
- **One thing still needs a real Windows machine:** confirming WASAPI loopback actually records the
  other party's voice at runtime. See [verification-and-next-steps.md](verification-and-next-steps.md).
