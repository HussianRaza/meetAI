# Data Model (SQLite)

The entire app state lives in one SQLite file, `meetai.db`, in the OS app-data directory:

- **Windows:** `%APPDATA%\com.hussain.meetai\meetai.db`
- **macOS:** `~/Library/Application Support/com.hussain.meetai/meetai.db`
- **Linux:** `~/.local/share/com.hussain.meetai/meetai.db`

Created and migrated in `db/mod.rs` from `migrations/0001_init.sql`. Opened in **WAL** mode with
foreign keys enabled. See the ER diagram in
[architecture-diagrams.md](architecture-diagrams.md#6-database-schema-entity-relationships).

---

## Tables

### `settings`
Key/value configuration. One row per setting; read into the `Settings` struct by
`settings::get`.

| Column | Type | Notes |
|---|---|---|
| `key` | TEXT PK | e.g. `groq_key`, `kb_folder`, `nudge_threshold`, `llm_provider` |
| `value` | TEXT | always stored as text; parsed/clamped on read |

### `meetings`
One row per meeting. The hub of the schema.

| Column | Type | Notes |
|---|---|---|
| `id` | TEXT PK | UUID v4 |
| `title` | TEXT | default "Untitled Meeting" |
| `platform` | TEXT | optional (e.g. "zoom") |
| `status` | TEXT | `recording` → `processing` → `done` (or `error`) |
| `started_at` | INTEGER | Unix **ms** |
| `ended_at` | INTEGER | Unix ms, null while recording |
| `duration_ms` | INTEGER | computed on stop |
| `notes` | TEXT | user notes (auto-saved) |
| `audio_path` | TEXT | reserved (recordings are written to `recordings/<id>.wav`) |
| `tags` | TEXT | JSON array, default `[]` |

### `transcript_segments`
Every transcribed utterance. Written live by the session engine.

| Column | Type | Notes |
|---|---|---|
| `id` | INTEGER PK | autoincrement |
| `meeting_id` | TEXT FK → meetings | `ON DELETE CASCADE` |
| `source` | TEXT | `you` (mic) or `speaker` (system) |
| `speaker_id` / `speaker_name` | TEXT | reserved for future diarization |
| `text` | TEXT | the transcribed text |
| `start_ms` / `end_ms` | INTEGER | offset within the meeting |
| `is_final` | INTEGER | 1 (segments are emitted final) |
| `created_at` | INTEGER | Unix ms |

Indexed by `meeting_id`. Mirrored into the **`segments_fts`** FTS5 table for full-text search.

### `summaries`
One row per meeting (unique FK). Written by the Summarize job.

| Column | Type | Notes |
|---|---|---|
| `meeting_id` | TEXT FK (unique) | |
| `overview` | TEXT | 2–3 sentence summary |
| `decisions` | TEXT | JSON array |
| `topics` | TEXT | JSON array |

### `action_items`
Extracted tasks. Replaced wholesale each time the summary is (re)generated.

| Column | Type | Notes |
|---|---|---|
| `id` | INTEGER PK | |
| `meeting_id` | TEXT FK | cascade |
| `text` | TEXT | the task |
| `assignee` / `due_date` | TEXT | optional |
| `done` | INTEGER | toggled from the UI |

### `meeting_chunks`
~200-word transcript windows with embeddings — powers cross-meeting **Chat** and search.

| Column | Type | Notes |
|---|---|---|
| `id` | INTEGER PK | |
| `meeting_id` | TEXT FK | |
| `chunk_index` | INTEGER | |
| `text` | TEXT | |
| `start_ms` / `end_ms` | INTEGER | source span |
| `embedding` | BLOB | 384-dim `f32`, little-endian |

### `kb_files` / `kb_chunks`
The personal knowledge base index.

`kb_files`: `id`, `path` (unique), `sha256` (change detection), `indexed_at`.

`kb_chunks`: `id`, `file_id` FK, `chunk_index`, `text`, `breadcrumb` (`Header > Sub`),
`embedding` BLOB (384-dim). This is what the nudge engine and `kb_search` query.

### `jobs`
Post-meeting pipeline bookkeeping.

| Column | Type | Notes |
|---|---|---|
| `id` | INTEGER PK | |
| `meeting_id` | TEXT FK | |
| `kind` | TEXT | `Embed` / `Summarize` (schema also reserves `Diarize`, `RetranscribeParakeet`) |
| `status` | TEXT | `pending` → `running` → `done`/`error` |
| `error` | TEXT | message on failure |
| `started_at` / `finished_at` / `created_at` | INTEGER | Unix ms |

### Other
- `pre_context_chunks` — reserved for pre-meeting context (scaffolded).
- `segments_fts`, `meetings_fts` — FTS5 virtual tables for full-text search over segment text and
  meeting titles.
- `vec_kb_chunks`, `vec_meeting_chunks` — `vec0` (sqlite-vec) ANN tables, created best-effort at
  runtime; reserved for future scale. **Current search uses exact in-memory cosine, not these.**

---

## Embedding storage format

Embeddings are 384-dimensional `f32` vectors stored as raw **little-endian** byte BLOBs
(`embedding_to_bytes` / `bytes_to_embedding` in `kb/embed.rs`): 384 × 4 = **1536 bytes** per
vector. Search deserialises them and computes cosine similarity in Rust.
