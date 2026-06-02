# Presentation Script

A ready-to-deliver script for presenting MeetAI (≈12–15 minutes + demo + Q&A). Each slide lists
**what to show**, a **diagram to put on the slide** (from
[architecture-diagrams.md](architecture-diagrams.md)), and a **word-for-word talking track** you
can read or paraphrase. Timing is a guide.

> Tip: render the Mermaid diagrams to images (e.g. paste into the [Mermaid Live Editor] and
> export PNG/SVG) and drop them onto the slides.

[Mermaid Live Editor]: https://mermaid.live

---

## Slide 1 — Title (30s)
**Show:** "MeetAI — A Privacy-First, On-Device AI Meeting Assistant", your name, supervisor, date.

> "Good [morning]. I'm presenting **MeetAI**, a desktop application that records, transcribes,
> and summarizes meetings — and assists you live — while keeping all of your data on your own
> machine. I'll cover the problem, the architecture, a live demo, and the engineering challenges I
> solved."

---

## Slide 2 — The problem (1m)
**Show:** 3 bullets.

> "Existing meeting tools have three problems. **One — privacy:** they upload your audio and
> transcripts to the cloud, which is unacceptable for confidential meetings. **Two — they're
> passive:** they summarize *after* the fact but don't help you *during* the conversation.
> **Three — lock-in:** your meeting history lives in someone else's database.
>
> MeetAI answers all three: it runs **fully on-device**, it **assists you in real time** by
> surfacing your own notes as you talk, and it stores everything in a **local database** you own
> and can export."

---

## Slide 3 — What it does (1m)
**Show:** 5 capability icons/bullets: Record (2 channels) · Transcribe live · Nudge from your KB ·
Summarize · Search & Chat.

> "Concretely, MeetAI does five things. It **records two audio channels** — your microphone and
> the system audio, so it captures both sides of the call. It **transcribes live** with a local
> Whisper model. It **nudges** you: as you speak, it searches your personal notes and surfaces the
> relevant snippet — optionally with an AI talking point. After the meeting it **summarizes** —
> overview, decisions, action items. And you can **search and chat** across your entire meeting
> history."

---

## Slide 4 — Technology stack (1m)
**Show:** the stack table from [project-overview.md](project-overview.md#technology-stack).

> "It's built on **Tauri v2** — a Rust core with a web-based UI — so it's a small, native,
> cross-platform binary for Windows and Linux. The backend is **Rust with Tokio**; the UI is
> **React and TypeScript**. Everything local: **SQLite** for storage, **whisper.cpp** for
> speech-to-text, **fastembed** for embeddings, and the **only** thing that leaves the device is
> text sent to the LLM — and even that can be a local Ollama instead of Groq."

---

## Slide 5 — System architecture (2m)  ⭐
**Show:** [Diagram 1 — High-level system architecture](architecture-diagrams.md#1-high-level-system-architecture).

> "Here's the architecture. The **UI on the left** is deliberately thin — it only renders state,
> calls commands, and listens for events. The **Rust core in the middle** owns everything: it
> captures audio, runs Whisper, runs the embedding search, talks to the LLM, and persists to
> **SQLite**.
>
> The two halves communicate through exactly two channels: the UI calls Rust through **`invoke`**,
> and Rust pushes updates back through **events**. This clean boundary means the heavy computation
> never blocks the interface. On the far right, a **separate MCP-server process** can read the same
> database to expose meetings to other AI tools."

---

## Slide 6 — The live pipeline (2m)  ⭐ the technical centrepiece
**Show:** [Diagram 2 — Live recording pipeline](architecture-diagrams.md#2-live-recording-pipeline-the-heart-of-the-app).

> "This is the heart of the system — what happens while you're recording. Two **dedicated OS
> threads** capture audio: one for the mic, one for system audio. They push raw samples into a
> single channel.
>
> An async **engine task** drains that channel and, for each chunk: **resamples to 16 kHz** —
> what Whisper needs — **tees a copy to a WAV file**, and feeds a **voice-activity detector**.
> I keep a *separate* detector per source so your voice and the other party never blur together.
>
> When the detector sees a complete utterance, it hands that segment to **Whisper on a blocking
> thread** — because Whisper is CPU-bound C++ and I must not stall the async runtime. The result
> is both **shown live** in the UI and **written to the database**. Stopping flushes everything
> cleanly."

**(Optional 30s aside on the VAD):** "The detector uses energy thresholds with hysteresis and a
short pre-buffer so it doesn't clip the start of words, and it force-flushes long monologues so
transcription doesn't lag."

---

## Slide 7 — Real-time nudges (1.5m)
**Show:** [Diagram 3 — Nudge loop](architecture-diagrams.md#3-real-time-nudge-loop).

> "The nudge engine is what makes MeetAI *active*. On its own timer it takes the **last 40 words**
> of the conversation, embeds them, and does a **semantic search over your personal notes** —
> all locally, using a 384-dimension embedding model. If the best match clears a relevance
> threshold and isn't a near-duplicate of a recent card, it surfaces it. Optionally it asks the
> LLM for a one-sentence talking point based on the last two minutes of conversation plus that
> note. The card appears both in the main window and the floating overlay."

---

## Slide 8 — After the meeting (1.5m)
**Show:** [Diagram 4 — Post-meeting jobs](architecture-diagrams.md#4-post-meeting-job-queue).

> "When you stop, two background jobs are queued. The **Embed job** chunks the transcript and
> stores embeddings — that's what later powers cross-meeting chat. The **Summarize job** sends the
> transcript to the LLM and asks for **structured JSON** — overview, decisions, action items,
> topics — which I parse and store. If you've connected an **Obsidian vault**, it also writes a
> formatted markdown note automatically. A single worker runs these sequentially, records each in
> a jobs table, and streams progress to the UI."

---

## Slide 9 — Knowledge base & data model (1.5m)
**Show:** [Diagram 5 — KB indexing/search](architecture-diagrams.md#5-knowledge-base-indexing--search)
and/or [Diagram 6 — ER schema](architecture-diagrams.md#6-database-schema-entity-relationships).

> "The knowledge base is a folder of your markdown notes. I chunk them **respecting markdown
> structure** — keeping a header breadcrumb — embed each chunk locally, and store the vectors as
> blobs in SQLite. A **file watcher** re-indexes anything you change, and **sha-256 hashing**
> means unchanged files are skipped. Everything — meetings, transcripts, summaries, embeddings —
> lives in **one SQLite database** the user fully owns."

---

## Slide 10 — Engineering challenge: cross-platform audio (2m)  ⭐ shows depth
**Show:** [Diagram 7 — Thread model](architecture-diagrams.md#7-process--thread-model) or a
before/after of `system.rs`.

> "The hardest engineering problem was **capturing system audio across platforms**, because every
> OS exposes it differently. On **Linux** I use the PulseAudio monitor source. On **Windows**
> there's no such device — you have to use the native **WASAPI loopback** API: you open the
> *output* device in a special capture-with-loopback mode and Windows hands you a copy of what's
> playing.
>
> I implemented this with compile-time platform splitting, so each OS compiles only its own
> backend. And critically, when capture *can't* start, the app now **tells the user** with a
> warning banner instead of silently recording only half the conversation. I validated the Windows
> API usage by type-checking it against the Windows target in isolation — which actually caught a
> real API-signature bug before it ever shipped."

*(This ties to [windows-system-audio.md](windows-system-audio.md) and
[verification-and-next-steps.md](verification-and-next-steps.md) if asked for detail.)*

---

## Slide 11 — Robustness & quality (1m)
**Show:** a short bullet list.

> "Beyond features, I hardened the app: **atomic model downloads** so an interrupted download can't
> corrupt state; **poison-safe locking** so one thread's failure can't crash the app;
> **calendar-correct dates**; **input clamping**; and on the UI side, proper **error and retry
> states** instead of infinite spinners. Both the Rust backend and the TypeScript frontend compile
> clean and are documented end-to-end."

---

## Slide 12 — Live demo (3–4m)
**Show:** the running app. Suggested flow:
1. **Library** — show existing meetings.
2. **Start a meeting** — play a short clip / talk; show the **live transcript** filling in with
   You vs Speaker, and a **nudge card** appearing.
3. Open the **overlay** (Ctrl+Shift+O).
4. **Stop** — show the job badges go running → done.
5. **Post-meeting** — the generated summary, decisions, action-item checkboxes; export to markdown.
6. **Chat** — ask a question across meetings; show the cited answer.

> *(Narrate as you go. Have a fallback screen-recording in case the live demo misbehaves.)*

---

## Slide 13 — Conclusion & future work (1m)
**Show:** recap + roadmap bullets.

> "To summarize: MeetAI is a private, on-device meeting assistant that's **active**, not just
> passive, and keeps your data yours. **Future work**: speaker diarization (the schema already
> reserves it), a higher-accuracy Parakeet transcription model, and approximate-nearest-neighbour
> vector search for very large note collections — the database is already scaffolded for it.
> Thank you — I'm happy to take questions."

---

## Q&A preparation — likely questions & crisp answers

- **"Why Tauri instead of Electron?"** — Smaller binary, native performance, and a Rust core ideal
  for the real-time audio/ML work; the UI still uses standard web tech.
- **"Is anything sent to the cloud?"** — Only text to the LLM for nudges/summaries, and that can be
  a fully-local Ollama. Audio, transcripts, and notes never leave the device.
- **"How does it capture the other person's voice?"** — System-audio loopback: WASAPI on Windows,
  the PulseAudio monitor on Linux. (See slide 10.)
- **"Won't running Whisper freeze the UI?"** — No — transcription and embeddings run on blocking
  worker threads, isolated from the async runtime and the UI thread.
- **"How accurate is the nudge relevance?"** — Cosine similarity over 384-dim embeddings with a
  tunable threshold, plus Jaccard de-duplication so you don't see the same note twice.
- **"What if the LLM returns bad JSON?"** — The summarizer strips markdown fences and parses
  defensively; a failure is recorded as a job error and surfaced in the UI, and the summary can be
  regenerated.
- **"What's tested vs untested?"** — Linux backend, the MCP binary, and the frontend all compile
  and run; the Windows WASAPI path is type-checked against the Windows target but its runtime
  behaviour needs a Windows build to confirm (documented honestly in
  [verification-and-next-steps.md](verification-and-next-steps.md)).
