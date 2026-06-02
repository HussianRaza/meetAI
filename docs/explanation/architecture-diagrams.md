# Architecture Diagrams

All diagrams use [Mermaid](https://mermaid.js.org/) (renders on GitHub, VS Code, Obsidian, etc.).
Each is followed by a short explanation. These are the diagrams to put on slides — see
[presentation-script.md](presentation-script.md) for which slide each belongs to.

---

## 1. High-level system architecture

```mermaid
flowchart TB
    subgraph UI["Frontend — React + TypeScript (WebView)"]
        ROUTES["Routes: Onboarding · LiveSession · Library · PostMeeting · Chat · Settings"]
        STORES["Zustand stores: session · settings"]
        OVERLAY["Overlay window (always-on-top)"]
        IPCJS["ipc/index.ts (typed invoke wrappers)"]
    end

    subgraph CORE["Backend — Rust core (Tauri)"]
        CMDS["#tauri::command handlers (lib.rs)"]
        STATE["AppState: pool · models · sessions · job_tx"]
        AUDIO["Audio: mic + system capture, VAD"]
        STT["Whisper STT"]
        NUDGE["Nudge engine"]
        JOBS["Post-meeting job queue"]
        KB["KB: chunk · embed · index · search"]
        LLMMOD["LLM client"]
    end

    DB[("SQLite (meetai.db)\nWAL + FTS5")]
    MODELS[("Local models:\nWhisper GGML · BGE embeddings")]
    LLMAPI["LLM API\nGroq / Ollama"]
    MCP["meetai-mcp\n(separate binary)"]

    IPCJS -- "invoke()" --> CMDS
    CMDS -- "emit() events" --> IPCJS
    CMDS --> STATE
    STATE --> AUDIO --> STT --> DB
    STATE --> NUDGE --> KB --> DB
    NUDGE --> LLMAPI
    STATE --> JOBS --> LLMAPI
    JOBS --> DB
    KB --> MODELS
    STT --> MODELS
    OVERLAY -. "listens to same events" .-> CMDS
    MCP -- "read-only" --> DB
```

**Read it as:** the React UI talks to Rust only through `invoke()` (commands) and `listen()`
(events). The Rust core owns all state, does all heavy work, and persists to SQLite. The MCP
server is an independent process that reads the same DB.

---

## 2. Live recording pipeline (the heart of the app)

```mermaid
flowchart LR
    MIC["🎙 Mic thread\n(cpal)"] -->|"(Mic, f32, rate)"| CH(("mpsc channel"))
    SYS["🔊 System thread\n(WASAPI / parec)"] -->|"(System, f32, rate)"| CH
    CH --> PIPE["Engine task (session.rs)"]
    PIPE --> RS["resample_to_16k"]
    RS --> WAV["WAV writer thread\n(recordings/&lt;id&gt;.wav)"]
    RS --> VAD["Per-source EnergyVad"]
    VAD -->|"SpeechSegment"| SPAWN["spawn transcribe task"]
    SPAWN --> WSP["Whisper (spawn_blocking)"]
    WSP -->|"text"| EMIT["emit transcript-segment"]
    WSP --> DBW["INSERT transcript_segments"]
    EMIT --> FE["Frontend live transcript"]
```

**Key points:**
- Two OS **threads** capture audio and push `(source, samples, sample_rate)` into one bounded
  `mpsc` channel (buffer 2048).
- The async **engine task** drains the channel, resamples every chunk to 16 kHz, tees it to a WAV
  file, and feeds a **separate VAD per source** so "you" and "speaker" never mix.
- Each detected **speech segment** is transcribed on a `spawn_blocking` task (Whisper is CPU-bound
  C++), then the result is both emitted to the UI and written to the DB.
- Stopping sets an `AtomicBool`; the engine flushes in-progress speech and the WAV writer
  finalises the file.

---

## 3. Real-time nudge loop

```mermaid
flowchart TB
    START(["nudge::start (per meeting)"]) --> LOOP{"every interval_secs\n(stop-checked)"}
    LOOP --> Q["last 40 words of transcript"]
    Q --> SEARCH["KB cosine search (top 3)"]
    SEARCH --> FILTER{"score ≥ threshold\nand not a near-duplicate?\n(Jaccard &gt; 0.7)"}
    FILTER -- no --> LOOP
    FILTER -- yes --> AICHK{"AI suggestions on\n& provider usable?"}
    AICHK -- yes --> LLM["LLM talking point\n(with timeout)"]
    AICHK -- no --> CARD
    LLM --> CARD["build NudgeCard"]
    CARD --> EMIT["emit nudge-update"]
    EMIT --> UI["LiveSession + Overlay show card"]
    CARD --> RING["push to dedup ring (max 3)"]
    RING --> LOOP
```

**Key points:** runs as its own Tokio task alongside the audio engine, sharing the same `stop`
flag. It samples recent transcript, does a local embedding search, applies a score threshold and a
Jaccard de-duplication window, and only then (optionally) asks the LLM for a one-line suggestion.

---

## 4. Post-meeting job queue

```mermaid
flowchart LR
    STOP["meeting_stop"] -->|"enqueue Embed + Summarize"| Q(("job_tx\nmpsc queue"))
    Q --> RUN["run_queue (single worker, sequential)"]
    RUN --> E["Embed job:\nchunk transcript ~200 words →\nfastembed → meeting_chunks"]
    RUN --> S["Summarize job:\nLLM → JSON →\nsummaries + action_items"]
    S --> DONE["mark meeting 'done'"]
    S --> OBS{"Obsidian vault set?"}
    OBS -- yes --> EXPORT["write Markdown to vault/Meetings"]
    RUN --> PROG["emit job-progress after each step"]
    PROG --> FE["PostMeeting screen refreshes"]
```

**Key points:** one background worker processes jobs **sequentially** from an `mpsc` queue created
at startup. Each job is recorded in the `jobs` table (pending → running → done/error) and emits
`job-progress`. A failed job is marked and reported but does **not** block later jobs.

---

## 5. Knowledge-base indexing & search

```mermaid
flowchart TB
    subgraph INDEX["Indexing"]
        FOLDER["KB folder"] --> WALK["walkdir (.md/.txt)"]
        WALK --> HASH{"sha256 changed?"}
        HASH -- no --> SKIP["skip"]
        HASH -- yes --> CHUNK["chunk_markdown\n(80–500 words, header breadcrumbs)"]
        CHUNK --> EMB["fastembed batch → 384-dim vectors"]
        EMB --> STORE["kb_files + kb_chunks (embedding BLOB)"]
        WATCH["notify watcher\n(debounced 500ms)"] --> CHUNK
    end
    subgraph SEARCH["Search (query time)"]
        QRY["query text"] --> QEMB["embed query"]
        QEMB --> COS["cosine vs all chunk vectors"]
        COS --> THRESH["filter score ≥ 0.25, top-k"]
        THRESH --> RES["SearchResult[]"]
    end
```

**Key points:** files are chunked by markdown structure (keeping a `Header > Subheader`
breadcrumb), embedded locally with fastembed, and stored as raw little-endian `f32` BLOBs. Search
embeds the query and does an in-memory cosine comparison against all chunk vectors. A filesystem
watcher re-indexes changed files automatically. (A `sqlite-vec`/`vec0` ANN path is scaffolded in
the schema for future scale but the current search is exact cosine.)

---

## 6. Database schema (entity relationships)

```mermaid
erDiagram
    meetings ||--o{ transcript_segments : has
    meetings ||--o| summaries : has
    meetings ||--o{ action_items : has
    meetings ||--o{ meeting_chunks : has
    meetings ||--o{ jobs : has
    kb_files ||--o{ kb_chunks : has
    settings {
        text key PK
        text value
    }
    meetings {
        text id PK "UUID v4"
        text title
        text status "recording|processing|done|error"
        int started_at
        int ended_at
        int duration_ms
        text notes
    }
    transcript_segments {
        int id PK
        text meeting_id FK
        text source "you|speaker"
        text text
        int start_ms
        int end_ms
    }
    summaries {
        text meeting_id FK "unique"
        text overview
        text decisions "JSON array"
        text topics "JSON array"
    }
    action_items {
        int id PK
        text meeting_id FK
        text text
        text assignee
        int done
    }
    meeting_chunks {
        int id PK
        text meeting_id FK
        text text
        blob embedding "384-dim f32"
    }
    kb_files {
        int id PK
        text path "unique"
        text sha256
    }
    kb_chunks {
        int id PK
        int file_id FK
        text text
        text breadcrumb
        blob embedding
    }
    jobs {
        int id PK
        text meeting_id FK
        text kind "Embed|Summarize"
        text status
    }
```

Plus FTS5 virtual tables `segments_fts` and `meetings_fts` for full-text search. See
[data-model.md](data-model.md) for column-by-column detail.

---

## 7. Process & thread model

```mermaid
flowchart TB
    subgraph PROC["MeetAI process"]
        MAIN["Main thread\nTauri event loop + WebView"]
        subgraph TOKIO["Tokio runtime (async tasks)"]
            ENG["engine task"]
            NUD["nudge task"]
            JOB["job-queue worker"]
            WCH["watcher debounce task"]
            TR["transcribe tasks (spawn_blocking)"]
        end
        subgraph OS["Dedicated OS threads"]
            MICT["mic capture"]
            SYST["system capture"]
            WAVT["WAV writer"]
            WATT["fs watcher"]
            ADT["auto-detect"]
        end
    end
    MCPPROC["meetai-mcp process\n(stdio JSON-RPC)"]
    MAIN --- TOKIO
    MICT --> ENG
    SYST --> ENG
    ENG --> WAVT
    ENG --> TR
```

**Key points:** audio capture and the WAV writer run on **plain OS threads** (real-time, blocking
I/O), while orchestration, the nudge engine, jobs and the watcher debouncer run as **Tokio async
tasks**. CPU-heavy Whisper and embedding calls are pushed to `spawn_blocking` so they never stall
the async runtime. The MCP server is a wholly separate process.

---

## 8. Application screen flow (frontend)

```mermaid
stateDiagram-v2
    [*] --> CheckKey: App mounts, settingsGet()
    CheckKey --> Onboarding: groq_key empty
    CheckKey --> Library: groq_key set
    Onboarding --> Library: finish
    Library --> PostMeeting: click a meeting
    Library --> LiveSession: + New Meeting
    LiveSession --> SetupPanel: not recording
    LiveSession --> RecordingPanel: recording
    RecordingPanel --> Settings: Stop
    Library --> Chat
    Library --> Settings
    note right of LiveSession
        meeting-detected event can
        surface a banner on any screen
    end note
```

The router is a **MemoryRouter** (no URL bar). The initial route is chosen by whether a Groq key
exists. A background `meeting-detected` event can pop a "start meeting?" banner over any screen.
