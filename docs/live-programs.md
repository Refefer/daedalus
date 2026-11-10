# Live programs

Small programs the assistant writes, with the owner, that keep part of the screen up to date
from the web or an MCP server: "keep today's calendar on the screen", "a new recipe every hour".
The assistant drafts a program, runs it once as a test round on the screen, and the owner
approves it; from then on the device runs it on a schedule, without the model (unless the
program asks for one structured answer, within a budget).

## Making one

Ask: "Computer, keep today's calendar on the screen" or "show a new recipe every hour". The
assistant calls `live_start` and enters authoring mode: its instructions gain the guide below
(`voice_core::live::AUTHORING_GUIDE`, also returned by `live_start` itself), it may take more
tool rounds, and follow-ups aren't capped while you work on it together (each is still checked,
so room talk doesn't get answered). Authoring ends when the test round is approved or dismissed.
It may look at the data first (call the tool, read the page), then drafts the program and calls
`live_preview`:

1. The draft runs once on the `live` thread, as it would on its schedule.
2. The first time it uses a tool, the screen asks: *Let "Today's calendar" read with
   gcal__list_events?* Allow grants that tool to this program (reading, or changing things if the
   tool writes); the owner must have approved the tool for the assistant on the web page's Tools
   tab before.
3. The result shows on the screen, with **Make it the home screen**, **Add it to home as a card** and
   **Not now**. The assistant gets a report: errors with their line, `log()` lines, and the start
   of every call's result, and fixes the program until it looks right.
4. A tap on one of the first two saves the program to the card and starts it. Only a tap can
   approve: the buttons carry a reserved action with a random id, answered by the UI directly.
   The approval card says when it will run, and whether it may play a sound or speak.

In a test round the program's own buttons do nothing ("Buttons work once the program is
approved"), and `notify` only shows its line. To try a tap first, the assistant calls
`live_preview` again with `event: {name, args, value}`: the draft runs once more with that as
`ctx.event`, on the state the round before saved.

"Show the days of the week instead of the dates" (`live_edit`: the assistant gets the saved
program, changes it, and runs a test round; approving it replaces the program under the same
name, keeping the tools it was allowed). "What live programs are there?", "pause the recipe card", "run the calendar now", "why does the
weather card fail?" (`live_list`, `live_pause`, `live_resume`, `live_run_now`, `live_log`) and
"delete the recipe card" (`live_delete`, confirmed on screen) manage them; so does the web page's
Tools tab (run log included).

## The program

A program defines `render(ctx, state)` and returns a scene, the same JSON as `ui_show`, or
`null` to keep what is on screen. It must not be async: every device call returns its result.

| Function | What it does | Limits |
|---|---|---|
| `page(url)` | a page's main text, title, links and JSON-LD (`{url, title, text, links, structured}`) | only the program's `fetch_hosts`; the address floor (`url_guard`) |
| `json(url)` | an API's parsed JSON (256 KB at most) | the same |
| `tool(name, args)` | an MCP tool (`server__tool`) or the device's `list_show` / `list_add`: `{ok, text, json}` | only tools granted to the program (asked on screen in the test round); on schedule a writing tool must pass the purpose check, and one that may delete or overwrite never runs |
| `ask(instruction, input, shape)` | a structured answer from the model reading `input`, no tools (`voice_core::structured`) | `llm_per_hour` (0–12) |
| `grounded(items, source)` | whether each item appears in the source (code, no model) | |
| `agent(goal, {tools, max_steps})` | a model calling the program's granted tools (and `page` within its hosts) | unrestricted programs only; each step counts against `llm_per_hour`; untrusted results screened; outgoing requests checked for private data (in code, then by the checker) |
| `log(...)`, `save(state)` | a line for the report and run log; a small object (2 KB) for the next run | |
| `again(minutes)` | run once more in this many minutes, whatever the schedule says | 1–1440; the last call wins; ignored when the run fails |
| `notify(text, how)` | gets the owner's attention: `"notice"` (default), `"chime"` or `"speak"`; returns what happened: `"shown"`, `"chimed"`, `"spoken"` or `"dropped"` | 200 characters; 4 an hour; no more than the `attention` the owner approved |

`ctx` holds `now`, `today`, `weekday`, `hour`, `minute`, `clock_24h`, `first_run`, `trigger`
(why this run happened: `preview`, `schedule`, `again`, `wake`, `tap` or `manual`) and, on a
tap, `event`.

### Taps

A widget's action can hand the tap back to the program:

```json
{"type":"button","label":"Next","action":{"event":"next","args":{"step":1}}}
```

The program runs again at once with `ctx.trigger == "tap"` and
`ctx.event == {name, args, value}`; `value` is a toggle's or slider's new value (a slider sends
it on release). Event names are 1–32 letters, digits, `_` or `-`; `args` up to 512 bytes. Only a
live program's scene may use `event`: `ui_show` and `ui_update` refuse it.

A `{tool, args, value_arg}` action on a live card calls the tool **under the program's grants**,
not the assistant's: a tool the program wasn't allowed gives a notice and does nothing, and one
that may delete or overwrite asks on screen first. The program then runs with
`ctx.event == {name: "tool", args: {tool, ok}}` so the card can show the result. A `{say}` action
is spoken to the assistant as before.

How it's held together: when a program's scene comes in, every event and tool action in it is
rewritten (`voice_core::live::bind`) into the reserved `w7c_live` action carrying the program's
id (`voice_core::live::Tap`). A program that writes `w7c_live` itself only gets it wrapped as a
tool it doesn't have, so it can't forge another program's tap or an approval.

A tap run:

- happens at night too (the owner is at the screen), and isn't put off: if the assistant is in
  a turn the tap is dropped with "Busy. Try again in a moment.";
- replaces an older tap for the same program that is still waiting;
- counts against `llm_per_hour` and the 40 calls like any run;
- leaves the schedule alone unless it calls `again`; if it fails, the card stays as it was and
  the failure doesn't count towards backing off.

### Schedules

A program has `every_minutes` (1–1440) **or** `at` (1–8 times of day, `"HH:MM"`), and may add
`on_wake: "run"`:

```json
{"every_minutes": 15}
{"at": ["07:00", "18:30"], "on_wake": "run"}
```

- **Times of day** are checked against the clock every 15 s, so a clock correction can't make
  one fire twice, and several missed while the device was busy make one run. They run in night
  mode too: the owner approved that time.
- **`on_wake`** runs the program when the screen comes back on (the first touch of the morning,
  or after "screen off"), unless it ran in the last 5 minutes.
- **`again(minutes)`** from the script adds one run.
- A program stored before schedules grew (only `every_minutes`) loads as it was.

### Attention

`attention` on the program is the most `notify` may do: `notice` (default), `chime` or `speak`.
Asking for more is an error to the script.

| Level | Screen | Sound |
|---|---|---|
| notice | "{name}: {text}" on the conversation line and in the transcript | none |
| chime | the same, and the screen wakes | two falling tones (`clips::notice`) |
| speak | the same, and the screen wakes | the tones, then the text spoken |

Sound and speech are left out, and the line still shows (`"shown"`), at night, during a
recording, and while the assistant is listening, thinking or speaking. Text spoken on a run
nobody started (schedule, `again`, wake, manual) must pass the purpose check first, since it can
come from a fetched page; if it doesn't, or there's no checker model, the program gets the tones
(`"chimed"`).

The scene can use every widget `ui_show` has (see `crates/w7c-ui/README.md`). The ones made for
programs:

- **A week or a few places side by side:** one `tiles` widget in a span-4 card:
  `{"type":"tiles","tiles":[{"label":"Mon","icon":"sun","value":"63°","detail":"46°"}, ...]}` (2–7).
- **Numbers over time:** a `chart` with one label per point, drawn under it, and an axis range:
  `{"type":"chart","style":"bars","points":[63,65,71],"labels":["Sun","Mon","Tue"],"y_min":40,"unit":"°","values":true}`;
  up to three named `series` (`{"name":"High","points":[...],"color":"danger"}`) share the axes.
- **A day's calendar:** `agenda` events `{time, end, title, detail, state}` with `state` past,
  now or next, worked out from `ctx`.
- **Several values a row:** a `table` with `columns` (`[{"label":"Day"},{"label":"High"}]`).

Colours are theme tones (`accent`, `good`, `warn`, `danger`, `info`, `neutral`); `#rrggbb` is
drawn only when the owner allows custom colours. The test round's report adds a `Note:` line
for anything the device had to change: labels thinned, colours replaced, points outside the
axis range.

## Running

Programs live on the memory card (`/sdcard/w7c/live-<id>.json`, `.state.json`, `.log`) and run
on the `live` thread (core 1, priority 2) on their schedule, when the screen wakes, when a run
asked for another and when a widget is tapped (see above):

- never during a conversation turn; not during night mode, except at one of the program's times
  of day, on a tap, on screen wake and on "run now";
- each run gets a fresh runtime (about 20 ms), 500 ms of script time, 1 MB of memory;
- a run that fails keeps the last good scene on screen and tries again sooner (2, 4, 8 … minutes,
  never later than its schedule); a run that needs a tool it wasn't granted says so on the web
  page;
- scenes go to the canvas's live slot (`UiEvent::LiveScene`): as the home screen while it runs,
  or as cards after the home screen's own. They are never written to the stored home scene.

## Runtime

Programs are JavaScript, run by QuickJS-ng (the `espressif/quickjs-ng` component) behind a small
C interface (`firmware/components/w7c_js`, wrapped by `firmware/src/live/js.rs`):

- values cross between the device and the script as JSON;
- the script reaches the device only through one function, `__host(name, args)`, answered in Rust;
  the standard JavaScript library is there, but no files, timers, sockets or modules;
- its memory comes from PSRAM, with a limit (1 MB), and its stack is limited;
- it is stopped once its time budget is spent; time spent waiting in host calls doesn't count;
- a run makes at most 40 calls out (pages, JSON, tools, the model): the next one is an error;
- errors come back with the line and column (`ReferenceError: x is not defined\n    at render
  (<program>:3:12)`), so the assistant can fix its own program.

### Spike results (2026-10-31, ESP32-S3 at 240 MHz, PSRAM at 80 MHz)

| | |
|---|---|
| App size | +0.7 MB or so (QuickJS-ng 0.14 compiled with the firmware's settings); the app partition grew to 12 MB, now 64% full |
| A runtime | created in 16–21 ms, 71 KB of PSRAM |
| A render | 3 ms (a small object), 11 ms (a calendar list via a host call) |
| Internal RAM | unchanged (64–65 KB free before and after): everything the engine allocates comes from PSRAM |
| `while (true) {}` | stopped at its 250 ms budget, no watchdog report |
| Allocating without end | stopped at the 1 MB limit: "the program ran out of memory" |
| Unbounded recursion | `RangeError: Maximum call stack size exceeded`, no crash |
| Three 300 ms host calls | not counted against the 250 ms budget; the run succeeds |
| An `async` render | refused with a sentence saying why |

Rhai (pure Rust, also built for this chip during the research) remains the alternative if
programs written by the local model turn out to work less often in JavaScript; that comparison
runs once the program API exists (it is part of authoring, below).

## Partition layout

Growing the app moved the speech models: `model` is now at `0xD10000` and 2 MB. esp-sr maps the
whole partition, and a mapping that ends above 16 MB fails at boot (the device restarts in a
loop), so the partition must stay below that line. The unused `storage` partition is gone.
