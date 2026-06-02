# MeetAI — Project Overview

## What it is

**MeetAI** is a privacy-first, cross-platform **desktop meeting assistant**. It runs entirely on
your own machine and:

1. **Records** a meeting from two audio sources — your microphone ("you") and the system/loopback
   audio ("speaker", i.e. the other participants).
2. **Transcribes live** using a local Whisper model (no audio leaves the device).
3. **Nudges** you in real time by searching your personal knowledge base (KB) of markdown/text
   notes and surfacing relevant excerpts — optionally with an AI-generated talking point.
4. **Summarizes** the meeting after it ends: overview, decisions, action items, topics — via an
   LLM (Groq or a local Ollama).
5. **Stores** everything in a local SQLite database and lets you **search, chat with, and export**
   your meetings (including auto-export to an Obsidian vault).
6. Optionally exposes meetings to AI tools through a standalone **MCP server**.

The only data that ever leaves the machine is the text sent to the LLM provider for nudges and
summaries (and even that can be a fully-local Ollama).

## Technology stack

| Layer | Technology |
|---|---|
| Shell / desktop runtime | **Tauri v2** (Rust core + system WebView for the UI) |
| Backend language | **Rust** (async via **Tokio**) |
| Frontend | **React 19** + **TypeScript**, **Vite**, **Tailwind CSS v4**, **Zustand** (state), **React Router** (MemoryRouter) |
| Database | **SQLite** via **sqlx** (WAL mode), plus FTS5 full-text search |
| Audio capture | **cpal** (mic, cross-platform); **WASAPI** (Windows loopback) / **PulseAudio `parec`** (Linux loopback) |
| Speech-to-text | **whisper-rs** (whisper.cpp bindings), GGML models |
| Embeddings | **fastembed** (BGE-small-en-v1.5, 384-dim), fully local |
| LLM | **Groq** (`llama-3.1-8b-instant` live, `llama-3.3-70b-versatile` post) or **Ollama**, via an OpenAI-compatible API |
| Packaging | Tauri bundler; a second Rust binary `meetai-mcp` for the MCP server |

## Repository layout

```
meetaiapp/
├── src/                      # React + TypeScript frontend
│   ├── App.tsx               # Root: onboarding gate + router + meeting-detected banner
│   ├── main.tsx              # React entry (mounts <App/>)
│   ├── ipc/index.ts          # Typed wrappers over Tauri invoke() — the IPC contract
│   ├── routes/               # One file per screen
│   │   ├── Onboarding.tsx     #   3-step first-run wizard
│   │   ├── LiveSession.tsx    #   Setup + live recording screen
│   │   ├── Library.tsx        #   List/search past meetings
│   │   ├── PostMeeting.tsx    #   Summary / transcript / notes / export tabs
│   │   ├── Chat.tsx           #   Q&A across all meetings
│   │   └── Settings.tsx       #   All configuration
│   ├── stores/               # Zustand state
│   │   ├── session.ts         #   Live recording state (transcript, nudges)
│   │   └── settings.ts        #   Settings cache
│   ├── components/Sidebar.tsx
│   └── overlay/              # Separate always-on-top overlay window
│
├── src-tauri/                # Rust backend
│   ├── src/
│   │   ├── lib.rs            # App setup, AppState, all #[tauri::command]s, entry point
│   │   ├── main.rs           # Thin shim that calls lib::run()
│   │   ├── db/mod.rs         # SQLite init + migrations + vec0 tables
│   │   ├── settings/mod.rs   # Settings load/save, provider connection tests
│   │   ├── audio/            # Capture + DSP
│   │   │   ├── mod.rs         #   resample_to_16k, to_mono, AudioSource
│   │   │   ├── mic.rs         #   cpal microphone capture
│   │   │   ├── system.rs      #   loopback capture (WASAPI / parec) — platform split
│   │   │   ├── vad.rs         #   energy-based voice-activity detection
│   │   │   └── autodetect.rs  #   background "meeting started" detector
│   │   ├── stt/whisper.rs    # Whisper load / transcribe / model download
│   │   ├── kb/               # Knowledge base
│   │   │   ├── chunker.rs     #   markdown-aware chunking
│   │   │   ├── embed.rs       #   fastembed wrapper
│   │   │   ├── index.rs       #   folder/file indexing
│   │   │   ├── search.rs      #   cosine similarity search
│   │   │   └── watcher.rs     #   filesystem watcher → re-index
│   │   ├── meeting/
│   │   │   ├── session.rs     #   live audio→VAD→Whisper→DB engine
│   │   │   ├── jobs.rs        #   post-meeting queue: Embed + Summarize
│   │   │   └── library.rs     #   queries, chat context, markdown export
│   │   ├── nudge/mod.rs      # Real-time KB-nudge engine
│   │   ├── llm/mod.rs        # OpenAI-compatible chat() helper
│   │   └── bin/meetai_mcp.rs # Standalone MCP server (separate binary)
│   ├── migrations/0001_init.sql
│   └── Cargo.toml
└── docs/explanation/         # ← this documentation
```

## Mental model in one sentence

> A Tauri app where **Rust threads/tasks capture and process audio**, write transcripts and
> summaries to **SQLite**, and **emit events** to a **React UI** that mostly *listens and
> renders* — with all heavy lifting (Whisper, embeddings, LLM calls) happening in the Rust core.

See [architecture-diagrams.md](architecture-diagrams.md) for the visual version, and the
[backend-walkthrough.md](backend-walkthrough.md) / [frontend-walkthrough.md](frontend-walkthrough.md)
for the line-by-line tour.
