# Frontend (React / TypeScript) Robustness Fixes

These fixes make the UI behave correctly when something goes wrong, instead of hanging or getting
into a bad state.

---

## 1. Error states instead of infinite spinners

### Library (`src/routes/Library.tsx`)

**Bug.** `loadMeetings` called the backend and, on failure, only did `.catch(console.error)`. The
loading flag was cleared, but no error was shown and `meetings` stayed empty — the user saw a
blank list with no explanation, and a transient failure looked identical to "no meetings yet".

**Fix.** Added an `error` state. On failure the screen now shows a clear message plus a **Retry**
button:

```tsx
const [error, setError] = useState<string | null>(null);
// ...
req.then(setMeetings)
   .catch((e) => setError(String(e)))
   .finally(() => setLoading(false));
```

### Post-Meeting (`src/routes/PostMeeting.tsx`)

This screen already had an `error` state and an error view. The gap was the **missing `id`**
case: `load()` did `if (!id) return;`, which left `detail` null forever and the screen stuck on
"Loading…". Now a missing route param sets an explicit error ("No meeting selected.") so the
error view renders instead of spinning.

### Chat (`src/routes/Chat.tsx`)

Left unchanged — it already surfaces failures inline by appending an `Error: …` assistant
message. (The audit flagged it, but inspection showed it was already correct.)

---

## 2. Onboarding: don't persist an empty API key

**File:** `src/routes/Onboarding.tsx`

**Bug / risk.** `saveKeyAndNext` could in principle write an empty `groq_key`. `App.tsx` decides
whether to show onboarding by checking `groq_key.trim()`, so persisting an empty key would loop
the user back into onboarding.

**Fix.** A defensive early return so an empty key is never saved:

```tsx
const saveKeyAndNext = async () => {
  if (!groqKey.trim()) return;          // guard
  await ipc.settingsSet("groq_key", groqKey.trim()).catch(console.error);
  setStep(3);
};
```

(The "Next" button is also disabled while the field is empty, so this is belt-and-suspenders.)

---

## 3. Rejection-safe event-listener cleanup

**Files:** `src/App.tsx`, `src/routes/LiveSession.tsx`, `src/routes/PostMeeting.tsx`,
`src/routes/Settings.tsx`, `src/overlay/Overlay.tsx`

**Context.** Tauri's `listen(...)` returns a `Promise<UnlistenFn>`. The components stored that
promise and, in their effect cleanup, did:

```tsx
return () => { unlisten.then((f) => f()); };
```

**Problem.** If that promise ever rejects (or hasn't resolved yet), the rejection is unhandled and
the listener may not be torn down. Over a long session with components mounting/unmounting, this
risks leaked listeners and console noise.

**Fix.** Every such cleanup now swallows rejection so teardown is always safe:

```tsx
return () => { unlisten.then((f) => f()).catch(() => {}); };
```

This was applied uniformly across all listener sites, including the new `system-audio-status`
listener added in `LiveSession.tsx`.

---

## 4. New: system-audio warning banner

**File:** `src/routes/LiveSession.tsx`

Part of the Windows audio work (documented fully in `windows-system-audio.md`): the recording
screen now listens for the backend's `system-audio-status` event and, when `ok` is false, shows a
non-blocking amber banner telling the user only their microphone is being captured. This is the
UI half of "make capture failure visible."

---

## Verification

`bun run build` (which runs `tsc && vite build`) passes with no type errors after all of the
above.
