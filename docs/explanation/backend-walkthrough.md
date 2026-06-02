# Backend Walkthrough (Rust)

A module-by-module, function-by-function tour of `src-tauri/src/`. Read top to bottom — it follows
the natural flow from startup → recording → nudges → post-meeting → KB → MCP.

---

## `main.rs` — entry shim

Six lines. Calls `meetai_lib::run()`. The real logic lives in the library crate so it can be
shared with the mobile entry point and tests.

## `lib.rs` — the spine of the app

### `AppState`
The shared state handed to every command via Tauri's `State`:
- `pool: SqlitePool` — the SQLite connection pool.
- `data_dir: PathBuf` — the OS app-data directory (DB, models, logs, recordings live under here).
- `embed_model: EmbedModel` — lazily-initialised fastembed model (`Arc<Mutex<Option<...>>>`).
- `watcher_task` — handle to the KB filesystem watcher (so it can be replaced when the folder
  changes).
- `whisper_model: WhisperModel` — lazily-loaded Whisper context (`Arc<tokio::Mutex<Option<...>>>`).
- `active_session: Mutex<Option<ActiveSession>>` — the currently-recording meeting, if any.
- `job_tx` — the sender end of the post-meeting job queue.
- `auto_detect` — handle to the background "meeting started" detector.

### `install_panic_hook()`
Sets a global panic hook that prints the panic and appends it (with a Unix timestamp) to
`logs/meetai.log`. Installed first thing in `run()` so even early crashes are captured.

### `llm_config(settings) -> LlmConfig`
The single place that resolves the LLM provider. If `llm_provider == "ollama"` it points at the
local Ollama `/v1/chat/completions` with no token and generous timeouts; otherwise it defaults to
**Groq** with `llama-3.1-8b-instant` (live) and `llama-3.3-70b-versatile` (post) and the stored
API key. This keeps provider logic out of every call site.

### The commands (`#[tauri::command]`)
Each is a thin async wrapper that validates input, calls a module function, and maps errors to
strings for the frontend. Grouped:
- **Settings:** `settings_get`, `settings_set`, `groq_test_connection`, `ollama_test_connection`,
  `ollama_list_models`.
- **KB:** `kb_index_start` (ensures the embed model, replaces the watcher, indexes, starts a new
  watcher), `kb_reindex_all`, `kb_search`.
- **Audio/Whisper:** `audio_devices_list`, `whisper_model_status`, `whisper_download_model`.
- **Meeting lifecycle:** `meeting_start` (guards against a double-start, ensures the Whisper model
  is loaded, builds nudge settings, starts the session, optionally enables screen-capture
  protection), `meeting_stop` (takes the active session, stops it, enqueues Embed + Summarize,
  removes protection, hides the overlay).
- **Library/post-meeting:** `meetings_list`, `meeting_search`, `chat_query`, `meeting_get`,
  `action_item_toggle`, `meeting_notes_save`, `meeting_export_markdown`,
  `meeting_regenerate_summary`.
- **Overlay / auto-detect / telemetry:** `overlay_show/hide/toggle`, `auto_start_enable/disable`,
  `log_file_path`, `mcp_snippet`.

> Note: these are *application* commands. In Tauri v2 they are **not** gated by capability files —
> capabilities only restrict built-in plugin/core commands. That's why the overlay window can call
> `meeting_stop` even though its capability lists only `core:default`.

### `run()` — startup sequence
1. Install the panic hook.
2. Register plugins: `opener`, `sql`, `dialog`, `global-shortcut` (with a handler that toggles the
   overlay on the registered shortcut).
3. `setup()` (runs `block_on` so state is ready before any command):
   - `db::init` → pool; resolve `app_data_dir`.
   - Initialise the file logger (`WriteLogger`, WARN+).
   - `recover_interrupted` — flip any meeting stuck in `recording` (from a crash) to `processing`.
   - Create the embed-model handle and the **job queue** (`mpsc`, capacity 64), spawn
     `jobs::run_queue`.
   - If the user had auto-start enabled, start the auto-detector.
   - `manage(AppState { ... })`.
   - Programmatically create the hidden **overlay window** (380×220, no decorations, transparent,
     always-on-top, skip-taskbar). Its URL is the dev server in debug, the bundled `overlay.html`
     in release.
   - Register the `Ctrl+Shift+O` global shortcut (best-effort; may fail on Wayland).
4. `invoke_handler!` lists every command.
5. `run(generate_context!())`.

---

## `db/mod.rs` — database bootstrap

`init(app)`:
- Resolves `app_data_dir`, creates it, builds the `sqlite:` URL.
- Opens the pool with `create_if_missing`, **WAL** journal mode, foreign keys on.
- Runs the embedded migration (`sqlx::migrate!("./migrations")`).
- Best-effort creates the `vec0` virtual tables (`vec_kb_chunks`, `vec_meeting_chunks`) — silently
  skipped if the `sqlite-vec` extension isn't loaded. (Future ANN path; not used by current
  search.)

## `settings/mod.rs` — configuration

- `Settings` struct + `Default` — the full config (Groq key, KB folder, nudge toggles/interval/
  threshold, whisper model, screen-share protection, auto-start, Obsidian vault, webhook, MCP
  toggle, and the Ollama provider fields).
- `get(pool)` — reads the `settings` key/value table and folds each row into a `Settings`. **Bad
  values are clamped** (interval `1..3600`, threshold `0.0..1.0`) so a corrupt value can't disable
  nudges.
- `set(pool, key, value)` — upsert.
- `test_groq`, `test_ollama`, `list_ollama_models` — connection checks used by Settings/Onboarding.

---

## `audio/` — capture & DSP

### `audio/mod.rs`
- `AudioSource { Mic, System }`.
- `resample_to_16k(samples, from_rate)` — linear-interpolation resampler to Whisper's required
  16 kHz (identity when already 16 kHz).
- `to_mono(samples, channels)` — average interleaved channels to mono.

### `audio/mic.rs`
- `list_devices()` — enumerate cpal input devices (tags any "monitor" device).
- `capture_loop(tx, stop)` — pick the default input device, build a cpal input stream for the
  device's native format (handles **F32 / I16 / I32**, the last because PipeWire often reports
  s32le), convert each callback's data to mono `f32`, and `try_send` it tagged as `Mic`. Runs on a
  dedicated thread; sleeps in 50 ms ticks until `stop` is set, then drops the stream.

### `audio/system.rs` (loopback — platform-split)
The "other party" audio. Split with `#[cfg]` into a Linux backend (cpal monitor device or a
`parec` subprocess) and a Windows backend (**WASAPI loopback** on the default render device),
with a no-op for other OSes. Every backend emits a `system-audio-status` event so the UI can warn
when only the mic is captured. **Full detail in
[windows-system-audio.md](windows-system-audio.md).**

### `audio/vad.rs` — `EnergyVad`
Energy/RMS-based voice-activity detection, one instance per source:
- Processes 16 kHz mono in ~30 ms chunks; computes RMS per chunk.
- **Hysteresis:** start speech at RMS ≥ `0.015`, end at `< 0.008` — avoids flicker.
- Keeps a ~200 ms **pre-buffer** so the start of a word isn't clipped (prepended when speech
  starts).
- Ends a segment after `redemption_samples` (~0.6 s) of silence, **or** force-flushes after
  `max_speech_samples` (~8 s) of continuous speech (so long monologues don't delay transcription).
- Emits `SpeechSegment { samples, start_ms, end_ms }` only if it's ≥ ~250 ms.
- `flush()` emits any in-progress speech when the meeting ends.

### `audio/autodetect.rs` — background meeting detection
A standalone thread that opens the default input device, accumulates up to 12 s of mono audio in a
mutex-guarded buffer, and every 2 s computes the RMS of the last window. If audio stays above
`0.018` for ~10 s sustained, it emits a one-shot `meeting-detected` event (which the UI turns into
a "start meeting?" banner). `AutoDetectHandle::stop()` flips an `AtomicBool` to end it.

---

## `stt/whisper.rs` — speech-to-text

- `WhisperModel = Arc<tokio::Mutex<Option<Arc<WhisperContext>>>>` — lazily-loaded, shared.
- `model_path_for(name, dir)` — maps a settings name to a GGML filename (`ggml-base.en.bin`,
  default `ggml-tiny.en.bin`).
- `ensure_loaded(model, path)` — if not loaded and the file exists, load the Whisper context on a
  `spawn_blocking` thread (it's C++ and slow), then cache it.
- `transcribe(model, samples)` — skip < 100 ms; otherwise run `whisper.cpp` on `spawn_blocking`
  with greedy sampling, English, threads = `clamp(cpus/2, 2..8)`. Joins segment texts and passes
  through `filter_hallucinations` (drops bracketed noise and common Whisper-on-silence phrases like
  "Thanks for watching!").
- `download_model(name, dir, app)` — downloads the GGML file from Hugging Face with progress
  events, writing to a **`.partial` temp file** and atomically renaming on success (so an
  interrupted download can't masquerade as a ready model).

---

## `meeting/` — recording, jobs, library

### `meeting/session.rs` — the live engine
- `start_session(...)` — inserts the `meetings` row (`status='recording'`), creates the shared
  `stop` flag, starts the **nudge** task and the **engine** task, returns an `ActiveSession`.
- `launch_engine(...)` — the core (diagrammed in
  [architecture-diagrams.md](architecture-diagrams.md#2-live-recording-pipeline-the-heart-of-the-app)):
  spawns the mic + system capture threads into one `mpsc` channel; opens a WAV writer on its own
  thread; keeps a separate `EnergyVad` per source; loops draining the channel, resampling to
  16 kHz, teeing to WAV, running VAD, and dispatching each `SpeechSegment` to a transcription task.
- `dispatch_one(...)` — spawns a task that transcribes a segment, and (if non-empty) emits
  `transcript-segment` and inserts into `transcript_segments` (source label "you"/"speaker").
- `stop_session(session, pool)` — sets `stop`, waits (bounded) for the nudge task and the engine to
  flush, computes `duration_ms`, and updates the row to `status='processing'`.
- `recover_interrupted(pool)` — startup crash recovery (recording → processing).

### `meeting/jobs.rs` — post-meeting pipeline
- `run_queue(rx, ...)` — the single sequential worker. For each `JobRequest`: insert a `jobs` row,
  mark running, emit `job-progress: running`, run the job, mark done/error + emit. After a
  **Summarize** job it flips the meeting to `status='done'`.
- `embed_job(...)` — reads the transcript, groups it into ~200-word chunks (carrying start/end
  ms), ensures the embed model, replaces `meeting_chunks`, and stores each chunk's 384-dim
  embedding. (Powers cross-meeting Chat.)
- `summarize_job(...)` — validates the provider has a key (Groq) or is Ollama; builds a timestamped
  transcript; prompts the LLM for **strict JSON** (overview / decisions / action_items / topics);
  strips any markdown fences; parses; upserts `summaries` and replaces `action_items`. If an
  **Obsidian vault** is configured, it renders the markdown export and writes it to
  `vault/Meetings/<safe-title>.md` and emits `obsidian-export-done`.

### `meeting/library.rs` — queries & export
- `list_meetings`, `search_meetings` (FTS5), `get_meeting` (assembles a `MeetingDetail`: summary,
  action items, segments, job statuses).
- `build_chat_context(pool, question)` — embeds the question, finds the most relevant
  `meeting_chunks` across all meetings, returns concatenated context + source meetings (used by
  `chat_query` in `lib.rs`).
- `toggle_action_item`, `save_notes`.
- `export_markdown(pool, id)` — renders Obsidian-style markdown (frontmatter, summary, decisions,
  action-item checkboxes, topics, full transcript with `M:SS` timestamps).
- `format_ts` / `days_to_ymd` — calendar-correct (Howard Hinnant) date formatting.

---

## `kb/` — knowledge base

### `kb/chunker.rs`
`chunk_markdown(text)` — splits markdown into **80–500-word** chunks, preserving a
`Header > Subheader` breadcrumb. Small sections are merged up to the minimum; oversized sections
are split with ~20% overlap (`split_large`). Falls back to whole-document chunking when there are
no headers.

### `kb/embed.rs`
fastembed wrapper. `ensure_init` loads **BGE-small-en-v1.5** on `spawn_blocking` (downloads ~30 MB
once). `embed(texts)` returns 384-dim vectors. `embedding_to_bytes` / `bytes_to_embedding`
serialise vectors as little-endian `f32` BLOBs. Locks are **poison-safe**.

### `kb/index.rs`
- `index_folder` — `walkdir` over `.md/.txt/.markdown`, **sha256 change detection** (skip
  unchanged), emit `kb-index-progress`.
- `index_single_file` — same for one file (used by the watcher).
- `index_file_content` — upsert `kb_files`, delete old `kb_chunks`, chunk → batch-embed → insert.

### `kb/search.rs`
`search(pool, model, query, top_k)` — embed the query, load all chunk vectors, compute **cosine
similarity** in memory, filter `score ≥ 0.25`, sort, truncate to `top_k`. `SearchResult` carries a
40-word snippet and breadcrumb.

### `kb/watcher.rs`
`start(folder, ...)` — a `notify` `RecommendedWatcher` on a dedicated thread feeds changed paths
into an `mpsc`; a Tokio task **debounces 500 ms** per path then calls `index_single_file` and emits
progress.

---

## `nudge/mod.rs` — real-time nudges
`start(...)` spawns a task (none if disabled). `run_loop` (diagrammed
[here](architecture-diagrams.md#3-real-time-nudge-loop)): interruptible sleep for `interval_secs`;
take the **last 40 words**; KB-search top 3; pick the first result above `threshold` that isn't a
near-duplicate (**Jaccard > 0.7** against a 3-item ring); optionally generate a one-line LLM
talking point (with a 2-min rolling transcript context and a timeout); emit `nudge-update`.

## `llm/mod.rs` — LLM client
`chat(client, endpoint, token, model, messages, max_tokens)` — one non-streaming POST to any
**OpenAI-compatible** `/chat/completions`. Adds a bearer token if present, checks the HTTP status
(returning the body on error), and extracts `choices[0].message.content`. Works for both Groq and
Ollama.

## `bin/meetai_mcp.rs` — MCP server (separate binary)
A standalone **stdio JSON-RPC** server with no Tauri dependency. Opens the DB **read-only**
(`--db <path>` or a cross-platform default — `%APPDATA%` on Windows, XDG on Linux). Exposes four
tools: `search_meetings`, `get_meeting_transcript`, `get_action_items`, `get_recent_meetings`. The
app's `mcp_snippet` command produces a copy-paste client config pointing at this binary and the DB.
