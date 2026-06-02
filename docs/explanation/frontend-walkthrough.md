# Frontend Walkthrough (React + TypeScript)

A tour of `src/`. The frontend is deliberately thin: it **renders state, calls commands, and
listens for events**. All heavy work is in Rust.

---

## The IPC contract — `ipc/index.ts`

The single source of truth for how the UI talks to Rust. It wraps Tauri's `invoke()` in typed
functions and declares the TypeScript shapes of everything that crosses the boundary
(`Settings`, `MeetingRow`, `MeetingDetail`, `TranscriptSegment`, etc.).

- Every method name maps 1:1 to a Rust `#[tauri::command]` (e.g. `ipc.meetingStart` →
  `meeting_start`).
- Argument keys are **camelCase** in JS and Tauri converts them to the Rust **snake_case**
  parameter names (e.g. `{ baseUrl }` → `base_url`).
- Because all command/argument names live here, this file is the place to check for IPC
  mismatches.

Events (the *other* direction, Rust → JS) are **not** in this file — components subscribe with
`listen("<event-name>", cb)` directly. The event names used across the app:

| Event | Emitted by | Consumed by |
|---|---|---|
| `transcript-segment` | session engine | LiveSession, Overlay |
| `nudge-update` | nudge engine | LiveSession, Overlay |
| `system-audio-status` | system capture | LiveSession (warning banner) |
| `job-progress` | job queue | PostMeeting (refresh) |
| `kb-index-progress` | KB index/watcher | Settings |
| `whisper-download-progress` | model download | LiveSession setup |
| `meeting-detected` | auto-detect | App (banner) |
| `obsidian-export-done` | summarize job | (optional) |

---

## Entry & shell

### `main.tsx`
React entry point — mounts `<App/>` into `#root`. There is a **second** entry (`overlay/main.tsx`)
for the overlay window; Vite is configured as a multi-page app with both `index.html` and
`overlay.html`.

### `App.tsx`
- On mount, calls `settingsGet()` and chooses the **initial route**: `/library` if a Groq key
  exists, else `/onboarding`. Shows a "Loading…" splash until that resolves.
- Renders a **`MemoryRouter`** (no URL bar — appropriate for a desktop app) with routes for every
  screen; unknown paths redirect to `/library`.
- `AppRoutes` also listens for `meeting-detected` and, when not already recording, shows the
  **`DetectedBanner`** ("Meeting audio detected — [title] Start") over any screen.

### `components/Sidebar.tsx`
Persistent left nav: Library / Chat / Settings, a "Now" section that shows the active recording (or
"+ New Meeting"), and a status footer (Groq dot). Pure presentational; takes a `groqOk` prop.

---

## State — `stores/`

### `stores/session.ts` (Zustand)
Live-recording state: `isRecording`, `meetingId`, `title`, `startedAt`, `transcript[]`,
`nudgeCards[]` (newest-first, capped at 3). Actions: `startRecording`, `stopRecording`,
`addSegment` (append with a client-side id), `addNudgeCard` (prepend, keep 3), `reset`. The event
listeners in LiveSession/Overlay call these to fold incoming events into UI state.

### `stores/settings.ts` (Zustand)
A thin cache of `Settings` with `load()` (calls `settingsGet`) and `set(key, value)` (calls
`settingsSet` then updates the local copy optimistically).

---

## Screens — `routes/`

### `Onboarding.tsx`
Three-step first-run wizard: **Welcome → Groq key → KB folder**. Step 2 can test the key live
(`groqTestConnection`); the Next button is disabled while the field is empty, and
`saveKeyAndNext` additionally **guards against persisting an empty key** (which would otherwise
loop the user back into onboarding). Step 3 picks a folder (native dialog) and, on finish, saves it
and kicks off `kbIndexStart` (fire-and-forget), then navigates to `/library`.

### `LiveSession.tsx`
Two modes selected by `isRecording`:
- **`SetupPanel`** — meeting title input + `ModelBanner` showing Whisper model status; can download
  the model with a live progress bar (listens to `whisper-download-progress`). "Start Meeting"
  calls `meetingStart` and flips the session store.
- **`RecordingPanel`** — the live screen. Subscribes to `transcript-segment`, `nudge-update`, and
  `system-audio-status`. Renders a running timer, the live transcript (colour-coded You/Speaker),
  an AI-nudges column, an **Overlay** toggle, and a **Stop** button. If system audio is
  unavailable it shows an amber **warning banner**. All listeners are cleaned up safely on unmount.

### `Library.tsx`
Lists past meetings grouped by day, with debounced search (`meetingSearch` vs `meetingsList`).
Has explicit **loading / error / empty** states — on failure it shows a message and a **Retry**
button rather than spinning forever. Clicking a meeting navigates to `/meeting/:id` (or `/live` if
it's the active recording).

### `PostMeeting.tsx`
The detail screen for one meeting (`meetingGet(id)`), with tabs:
- **Summary** — overview, decisions, action-item checkboxes (`actionItemToggle`), topics, plus job
  status badges; can **regenerate** the summary.
- **Transcript** — speaker + timestamp list.
- **Notes** — auto-saving textarea (`meetingNotesSave`).
- **Export** — download `.md` (`meetingExportMarkdown`) / copy to clipboard.

It refreshes on `job-progress` events for this meeting, and renders an **error view** (with a back
button) if the id is missing or the fetch fails — no infinite spinner.

### `Chat.tsx`
Cross-meeting Q&A. Each question calls `chatQuery`, which on the backend embeds the question,
retrieves relevant `meeting_chunks`, and asks the LLM to answer **using only** those excerpts.
Renders chat bubbles with **source citations**; errors are surfaced inline as an assistant message.

### `Settings.tsx`
All configuration: Groq key (+ test), LLM provider (Groq/Ollama, with model pickers and a
connection test), KB folder (+ re-index with a `kb-index-progress` bar), Whisper model, nudge
toggles/interval/threshold, screen-share protection, auto-start, Obsidian vault, the MCP config
snippet, and a Version & logs section.

---

## The overlay window — `overlay/`

A **separate WebView window** (its own `overlay.html` + `overlay/main.tsx` → `overlay/Overlay.tsx`)
that floats always-on-top during a meeting. It listens to the **same** `transcript-segment` and
`nudge-update` events (Tauri events are app-global), shows the last few transcript lines and the
current nudge card, and has Expand / Stop controls (Stop calls the `meeting_stop` command directly
— allowed because app commands aren't capability-gated). Shown/hidden via the `overlay_*` commands
or the `Ctrl+Shift+O` global shortcut.

---

## Build configuration

- **`vite.config.ts`** — React plugin, Tailwind v4 plugin, and a multi-page `rollupOptions.input`
  with both `index.html` and `overlay.html`.
- **`tsconfig.json`** — strict TypeScript.
- Frontend is built with `bun run build` (`tsc && vite build`) into `dist/`, which Tauri bundles.
