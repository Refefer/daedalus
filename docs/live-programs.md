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

From the first test round until it is answered, the saved programs are set aside: they are off the
screen and don't run on their schedules, so the work has the device's memory and network to itself.
They come back as they were when the round is approved or dismissed (or after five minutes with
nothing happening), and those that came due meanwhile run then. A test round that fails, or whose
script is the same as the saved program's, says so in its report, and nothing can be kept from a
failed one.
It may look at the data first (call the tool, read the page), then drafts the program and calls
`live_preview`:

1. The draft runs once on the `live` thread, as it would on its schedule.
2. The first time it uses a tool, the screen asks: *Let "Today's calendar" read with
   gcal__list_events?* Allow grants that tool to this program (reading, or changing things if the
   tool writes); the owner must have approved the tool for the assistant on the web page's Tools
   tab before.
3. The result shows on the screen, under a card with **Make it the home screen** (for a change to a saved program: **Save Changes**, which keeps it where it is) and
   **Not now** (✕ in the top bar is Not now too; a test round can't be saved as a view). The assistant gets a report: errors with their line, `log()` lines, and the start
   of every call's result, and fixes the program until it looks right.
4. A tap on the first saves the program to the card, starts it and turns the screen to
   it. Only a tap can
   approve: the buttons carry a reserved action with a random id, answered by the UI directly.
   The approval card says when it will run, and whether it may play a sound or speak.

In a test round the program's own buttons do nothing ("Buttons work once the program is
approved"), and `notify` only shows its line. To try a tap first, the assistant calls
`live_preview` again with `event: {name, args, value}`: the draft runs once more with that as
`ctx.event`, on the state the round before saved.

The report also says what a script can get wrong without an error: `undefined`, `NaN` or
`[object Object]` put on the screen, list items with no text or all the same, an `attention`
of chime or speak with no `notify()` in the script, a countdown with no `again()` on a schedule
sparser than every minute, a saved state past half its 16 KB, and a tap that left the screen
exactly as it was.

### Tests

One round shows one run. What a program does over several (notify once and not again, what a
tap changes, the next day, a reading crossing a threshold) the assistant checks with
`live_test`: up to 8 steps run the previewed draft in a row on one state, starting empty.

```json
{"stubs": {"json": {"open-meteo.com": {"current": {"temperature_2m": 5}}}},
 "steps": [
  {"time": "20:00", "expect": {"shows": ["5"], "notify": "none"}},
  {"time": "21:00", "stubs": {"json": {"open-meteo.com": {"current": {"temperature_2m": -1}}}},
   "expect": {"notify": "chime"}},
  {"time": "21:10", "stubs": {"json": {"open-meteo.com": {"current": {"temperature_2m": -1}}}},
   "expect": {"notify": "none"}},
  {"time": "07:00", "event": {"name": "reset"}, "expect": {"hides": ["Frost"]}}]}
```

- **A step** has a `time` ("HH:MM"; earlier than the step before is the next day; left out,
  the same time), `days_later` (up to 60, for "three days on" or "a missed day"), a `trigger`
  (`schedule`, `start`, `wake` or `again`) or an `event`, which makes it a tap. `ctx` and the
  script's own `Date` tell the step's time.
- **A tap must be one the screen offers.** A step with an `event` is checked against the scene
  of the step before it: a widget there must send that event, with those `args` and a value of
  that kind. Otherwise the step is reported wrong ("nothing on the screen before this step
  sends "next""), so a test can't pass on a button the program never drew.
- **`stubs`** answer for the outside: `json` and `page` by a part of the address (the longest
  matching key wins), `tool` by name, `ask` and `agent` with one answer each. A step's stubs
  come before the test's. Without a stub `json`, `page` and `ask` are real (the draft's
  `fetch_hosts` still apply); `tool` and `agent` fail, so a test never does for real what it
  only tries.
- **`expect`** checks only what it names: `shows` and `hides` (parts of the screen's text, any
  case), `notify` (the most the run did: `none`, `notice`, `chime`, `speak`) and `again` (the
  minutes asked for; 0 for none).
- Nothing is shown and nothing sounds: `notify` answers as it would once approved. The report
  has a line per step (ok or what was wrong, the screen's text, notify, again, the state's
  size, calls and logs) and the same notes a test round gives.

The test's model, its check and its report are `voice_core::live::testing`; the device runs
the steps (`live::test`), and the eval harness runs the same ones under node.

"Show the days of the week instead of the dates" (`live_edit`: the assistant gets the saved
program, changes it, and runs a test round; approving it replaces the program under the same
name, keeping the tools it was allowed). "What live programs are there?", "pause the recipe card", "run the calendar now", "why does the
weather card fail?" (`live_list`, `live_pause`, `live_resume`, `live_run_now`, `live_log`) and
"delete the recipe card" (`live_delete`, confirmed on screen) manage them; so does the web page's
Tools tab (run log included).

## Where a program shows

The home screen has pages, swiped left and right (dots in the top bar show which one is up).
They can also turn by themselves while nobody is using the device: the button under the live
programs on the browse screen sets how often (off, every 15 s, 30 s, minute or 5 minutes; the web
page's `display.turn_pages` takes any 5 to 3600 seconds). They wait a minute after a touch or a
turn with the assistant, and stop while notes are taken or another screen (or a view) is in front. The top bar
shows when the program on the page last ran well ("Updated 14:32").
Each program is in one of three places (`voice_core::live::Place`):

- **the first page**: its scene is the page the home screen opens on. **Make it the home screen**
  puts a new program here;
- **a page**: its scene is a page of its own, after the first;
- **a card**: its cards sit together on the last page, beside the home screen's own (the clock,
  or whatever was pinned there).

**Live programs** on the browse screen (the top bar's list button) lists the programs, each
with **Show** (turn the home screen to it), **Make it a page** / **Make it a card**, **Make it
first**, **Run now**, **Pause** / **Resume** and **Delete**, and beside its name an up and a down
arrow that move it one place in the list. The list's order is the order of the home screen's
pages, and of the programs' cards on the last page, so the arrows rearrange the home screen. By voice: "show the headlines"
(`live_show`, which turns the home screen to it; a view the assistant showed stays open behind,
a tap on the top bar's Home button away), "make the weather my home screen", "make the calendar a card" (`live_place` with
`first_page`, `page` or `card`). The pages' order is kept on the card (`live-order.txt`).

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
| `log(...)`, `save(state)` | a line for the report and run log; an object (16 KB) for the next run, read from the card for each run and written whole on each save | |
| `store.set(key, value)`, `store.get(key)`, `store.remove(key)`, `store.keys()` | what doesn't fit the state, kept on the card by name: fetched lists, long texts, a history. A value up to 32 KB of JSON, 64 keys, 512 KB a program; a key is 1–40 of a-z, 0-9, `_`, `-`. The state goes into every run, a stored value is read only when asked for. A draft's rounds write nothing until it is approved; a tap tried in `live_preview` sees what the round before stored. | at most 200 uses a run |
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

Several buttons side by side (two to six, equal widths) are one `buttons` widget, each button
with its own action and, if it likes, a `color` (a tone; `neutral` draws it quiet). Several
`buttons` widgets under each other make a grid: a keypad, a board.

```json
{"type":"buttons","buttons":[{"label":"Previous","action":{"event":"prev"}},{"label":"Next","action":{"event":"next"}}]}
```

The program runs again at once with `ctx.trigger == "tap"` and
`ctx.event == {name, args, value}`; `value` is a toggle's, slider's or stepper's new value (a
slider sends it on release), the tapped item of a list, or the position of a tapped tile.

A number set exactly (servings, a limit, a score) is a `stepper`, drawn as − 4 +:

```json
{"type":"stepper","label":"Servings","value":4,"min":1,"max":12,"step":1,"action":{"event":"servings"}}
```

`tiles` with an action are pads to tap (rooms, days, players); the event's `value` is the
tile's position from 0. Event names are 1–32 letters, digits, `_` or `-`; `args` up to 512 bytes. Only a
live program's scene may use `event`: `ui_show` and `ui_update` refuse it.

A list with an action makes each of its items tappable (a chevron marks them), for picking one
of several things:

```json
{"type":"list","items":[{"text":"Kitchen","detail":"2 on","value":"kitchen"},{"text":"Hall"}],
 "action":{"event":"open"}}
```

The tap's `value` is the item's `value` (a text of up to 64 characters or a number), or its
position from 0 when it has none (`1` for "Hall" here). With a `{tool}` action the value goes in
`value_arg`. On a `checkable` list with an action the tap also ticks the box, and the action
replaces the note the assistant otherwise gets about it.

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
- **The first run** after approval, a restart or re-enabling has `ctx.trigger == "start"`. For
  a program with times of day that run is silent: a `notify` shows its line and returns
  `"shown"`, whatever level was asked, so restarting the device at 3 pm doesn't replay the
  7 am chime. An interval program's start run may sound as any other.
- An empty `at` list counts as none given.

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

Programs live on the memory card (`/sdcard/w7c/live-<id>.json`, `.state.json`, `.log`, and the folder `.store` with a file per stored value) and run
on the `live` thread (core 1, priority 2) on their schedule, when the screen wakes, when a run
asked for another and when a widget is tapped (see above):

- never during a conversation turn; not during night mode, except at one of the program's times
  of day, on a tap, on screen wake and on "run now";
- each run gets a fresh runtime (about 20 ms), 500 ms of script time, 1 MB of memory;
- a run that fails keeps the last good scene on screen and tries again sooner (2, 4, 8 … minutes,
  never later than its schedule); a run that needs a tool it wasn't granted says so on the web
  page;
- scenes go to the canvas's live slot (`UiEvent::LiveScene`): as a page of the home screen while
  it runs, or as cards after the home screen's own (`voice_core::live::pages`). They are never written to the stored home scene.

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
