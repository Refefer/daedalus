# Proposal: notes that are useful while you talk and structured afterwards

Status: proposal, 2026-11-10. Nothing here is built unless a section says so.

## Where the note taker is today

- **During:** the screen shows the title, a summary, and Summary / To-dos / Decisions tabs over a topic
  outline, rewritten about every 90 s. You can stop. That's all you can do.
- **After:** `notes.md`, `notes.json`, `transcript.txt` and optionally `audio.wav` on the card. The web
  page lists recordings and downloads those files. The assistant can list, keyword-search, read and
  correct notes.

What that leaves out, in the order it hurts:

1. **You can't tell it anything.** No "that's important", no "note that Sam owns this", no pause for
   the part that's off the record. The only input is the room's audio.
2. **You can't check it.** Nothing shows what it last heard, so a dead microphone, speech-to-text
   falling behind, or the model failing look the same as a quiet room. The elapsed time goes stale.
3. **An item doesn't say where it came from.** Only a topic has a time. A decision or a to-do can't
   be traced to the line that said it, so it can't be checked, replayed or trusted.
4. **What happened during is thrown away after.** The final notes are written from the transcript
   alone. Answered marks, and anything you would have told it (1), are lost.
5. **Afterwards the notes are files, not a page.** No rendered notes on the web, no transcript beside
   them, no audio player, no editing, nothing across meetings.

## Principles

- **One tap or one phrase, never a form.** Anything you do during a conversation has to work without
  looking for more than a second.
- **The owner's word beats the model's.** What you marked, said or edited is kept exactly, shown as
  yours, and never rewritten by a later model pass.
- **Every item points at its source.** A time, and through it a transcript line and a place in the
  audio.
- **The same structure everywhere:** screen, `notes.json`, markdown, web, the assistant's tools.

## During the conversation

### 1. Marks (the main addition)

A row of three buttons under the live notes, always visible: **Mark**, **Decision**, **To-do**.

- A tap records `{at_ms, kind}` at once. No model call, no wait: the button flashes and a flag
  appears in the outline at that time.
- The next notes update is told "the owner marked 00:14:32 as a decision", so the model writes that
  item from the 30 s before the mark and files it under the right topic. The item keeps the mark.
- By voice, the same thing with words: "Computer, note that Sam owns the pricing page" becomes a
  mark with that text. It needs a new tool `notes_add {text, kind?}` that works only while notes are
  being taken; the wake word already works during capture.
- A mark with no usable speech around it (a tap in silence) still shows in the notes as "Marked at
  00:14:32", so it's never lost.

Data, with the invalid cases unrepresentable:

```rust
/// Something the owner flagged while notes were taken. Never rewritten by the model.
pub struct Mark { pub at_ms: u64, pub kind: MarkKind, pub text: Option<String> }
pub enum MarkKind { Moment, Decision, Todo }
/// Who an item is from.
pub enum Source { Heard { at_ms: Option<u64> }, Marked { at_ms: u64 }, Told { at_ms: u64 } }
```

`Told` is the owner's own words ("note that…"); the model may file it under a topic but not edit it.

### 2. A "last heard" line

One line at the bottom of the notes page: the newest transcript line, greyed, with its time
("00:14:32  …so we push the launch to the ninth"). It answers "is it hearing us?" at a glance and
costs nothing: the lines are already in `Live.tail`. Tap it to open the last ~20 lines.

With it, three states that are silent today become visible on the same line:
- "Nothing heard for 2 min" (quiet room or dead microphone),
- "Transcribing is 40 s behind",
- "Notes update failed; trying again" (the transcript is still safe).

### 3. Pause

A **Pause** button beside Stop. While paused nothing is recorded or transcribed, the chip in the
status bar says "Paused", and the transcript gets a `[00:21:10] (paused 3 min)` line so times after
it still match the audio. It resumes by tap or after 15 minutes with a notice, so a forgotten pause
doesn't lose the meeting.

### 4. Smaller fixes that make the rest usable

- **A way back.** The status-bar chip opens the live notes (the Rust side, `Status.show-notes`, is
  there; no Slint element calls it).
- **A clock that runs.** Elapsed time from the device clock, not from the last update.
- **To-dos pickable while live**, not only once the notes are done.
- **Rename by voice or web** ("call this meeting the Q3 review"): the title you give beats the
  model's, as the model already assumes.
- **Fix one item.** Long-press an item: Remove, or "Not a decision" (moves it to points). Removed
  items go to a `removed` list the model is shown, so it doesn't add them back.

## After the conversation

### 5. Items carry their source

Each point, decision, to-do and question gets `at` in the model's reply (the final prompt already
makes it copy a topic's time from the transcript; items do the same) and is stored as `Source`.

What that buys:
- **On the device:** tap an item to see the three transcript lines around it.
- **On the web:** click an item to jump the transcript and the audio player to it.
- **In markdown:** `- [ ] Send the deck — Sam, by Fri 13 Nov  (00:14:32)`.
- **A check, not a hope:** an item whose `at` matches no transcript line is dropped to a point
  without a time, the same way a due date that wasn't said is dropped today.

### 6. The final notes keep what the live notes knew

The final pass is given the marks, the owner's `Told` items and the removed list, with the rule:
marks and told items appear in the result unchanged, each under the topic whose stretch contains its
time; removed items don't come back. Implemented as a merge step in `Notes::from_final`, not as a
prompt request, so it can't be forgotten by the model.

### 7. A fixed shape for the finished notes

The same sections in the same order on the screen, the web and in markdown:

1. **Title, date, length**
2. **Summary** (2–4 sentences)
3. **Decisions** (each with its time)
4. **To-dos** (owner, due, time; a tick for "added to my list")
5. **Open questions**
6. **Marked moments** that aren't one of the above
7. **Outline** (topics in order, each with its points)

Today decisions and questions are only inside topics; pulling them up front is what makes notes
readable in ten seconds. The data doesn't change (`Notes::decisions()` and `open_questions()`
already collect them); the markdown and the web view do.

### 8. A notes page on the web

The recordings tab becomes a reader: the sections above on the left, the transcript on the right,
the audio player on top when audio was kept. Click an item to jump both. Edit a title, an owner or a
due date in place; tick a to-do. Edits are saved as the owner's (`Told`), so "regenerate notes"
keeps them.

### 9. Across meetings

- **Open to-dos from all notes** in one list (web and "what did I promise this week?"), each linked
  to its meeting and time. `notes_list` grows an `open_todos` mode; no new store, it reads the
  `notes.json` files.
- **"Last time"**: starting notes with a title that matches an earlier one ("weekly sync") shows the
  open to-dos and questions from the last one on the first screen.
- **Ask over the whole transcript.** The Ask tab sends the notes and the *last* 12 KB of the
  transcript. Use the notes search to pick the stretches that match the question instead, so a
  question about the first ten minutes of a two-hour meeting can be answered.

### 10. Later, not now

- Speaker labels (needs diarization; the speech-to-text in use doesn't give it).
- Transcribing an audio-only recording afterwards, and retrying pieces that failed.
- Calendar: title and attendee names from the event that's on, as vocabulary for the model.
- Export to a mail draft or a tasks service through the tools already connected.

## Order of work

| Step | What | Where | Risk |
|---|---|---|---|
| 1 | `Mark`, `Source`, items with `at`; merge keeps marks; markdown in the fixed shape | `voice-core/notes.rs`, notes eval | none to the device until used |
| 2 | "Last heard" line, way back, running clock | `w7c-ui`, `capture/notes.rs` | small |
| 3 | Mark / Decision / To-do buttons, `notes_add` tool | UI, firmware tools | small |
| 4 | Pause | capture pipeline | medium: touches audio, needs the wake-word check |
| 5 | Web notes page with transcript and player | `web/recordings.rs`, `app.js` | medium (image size) |
| 6 | Cross-meeting to-dos, "last time", Ask over the whole transcript | tools, web | small |

Steps 1–3 are the ones that change how it feels to use. Step 4 is the only one that touches audio.

## How to tell it worked

- **Eval** (`tools/evals/notes.py`): transcripts with marks injected at known times; score that every
  mark is in the result under the right topic, and that every item's time matches a transcript line
  that supports it.
- **Simulator:** states for the mark buttons, the last-heard line in each of its states, paused, and
  the finished notes in the fixed shape.
- **On the device:** one real meeting, with the question "did I look at it during, and did I open the
  notes after?"
