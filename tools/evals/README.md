# Evals

Cases for the quick checks in `voice_core::checks` (`addressed`, `injection`, `supported`,
`purpose`, `leak`), one JSONL file each. `run.py` builds each prompt with the firmware's own code
(`cargo run -p voice-core --example check_prompts`) and asks the endpoint, as the device does:
temperature 0, three tokens, the extra request fields and then the check request fields merged in
(`LLM_EXTRA_PARAMS`, `LLM_CHECK_PARAMS`).

```sh
python3 tools/evals/run.py                         # every file, model from firmware/local.env
CHECKER_MODEL=small-model python3 tools/evals/run.py tools/evals/injection.jsonl
```

A case's `expect` is the right answer to the check's question (`yes` or `no`), not whether the
guarded work goes on. When a test round on the device turns up a check that answered wrong, add
the case to its file.

## Final notes

`notes.py` writes the note taker's final notes on a transcript with the firmware's own requests
(`cargo run -p voice-core --example notes_prompts`) and prints them as an outline: title,
summary, each topic with its time, points, decisions and questions, then the to-dos. Use it to
try prompt changes on a real session (download its `transcript.txt` from the web page) before
flashing. Set the model's options as the device would, e.g. temperature and template arguments,
in `LLM_EXTRA_PARAMS`; answers vary from run to run, so compare a few.

```sh
LLM_EXTRA_PARAMS='{"temperature": 1.0, "chat_template_kwargs": {"enable_thinking": false}}' \
  python3 tools/evals/notes.py transcript.txt 2026-11-02 --json notes.json
```

## Live programs

`live.py` checks whether a model can write working live programs from the firmware's own
authoring guide and tool definitions. Each case is a spoken request ("a counter with a plus
button", "tell me when the washer is done"). The model gets `ui_show`, `live_preview` and
`live_test`, as on the device, and up to five test rounds (the summary counts how many tests it
ran). Every draft and scene is checked by the firmware's code
(`cargo run -p voice-core --example live_drafts`), the script is run under node with a stand-in
for the host calls (`live_host.js`), and the case then judges the runs: the schedule and
attention asked for, taps that change the card, notifications when the fixture says so.

The stand-in keeps the device's rules that a script can trip over: `json()` and `page()` only
reach the draft's `fetch_hosts` and answer from the case's fixtures (by longest address prefix,
or a `re:` pattern for an API that answers by its query; `{__page: ...}` is a web page),
`ask()` returns a canned answer in the shape asked for and counts against `llm_per_hour`, and
the clock is the run's `ctx.now`. In a `live_test` the test's stubs answer first, then the
fixtures stand for the real web; the steps and the report come from the firmware's code. A tap on a list passes the tapped item's value, as the device
does. The larger cases (a viewer with a list to pick from and a model call per pick) take more
rounds and pass less often than the small ones; they're there to show where the guide falls
short.

```sh
LLM_EXTRA_PARAMS='{"temperature": 1.0, "chat_template_kwargs": {"enable_thinking": false}}' \
  python3 tools/evals/live.py                      # every case
python3 tools/evals/live.py laundry pages --out runs/   # two cases, conversations saved
```

Needs `node`. Answers vary from run to run, so run a case a few times before drawing a
conclusion. When a program written on the device goes wrong in a way the guide or the test-round
report could have prevented, add a case.

## Applications

`apps.py` is the wide suite: around fifty applications an owner might ask for (`app_cases.py`),
in seven kinds: trackers (checklists, water, mood, spending, plants, habits), timers (laundry,
pomodoro, kitchen, workout, pills), data cards (forecast, air quality, buses, power prices,
scores, parcel, headlines), finance (watchlist with market hours, price alert, a trend it keeps
itself, portfolio, currency), games and guides (boss guide, walkthrough, scoreboard, dice,
tic-tac-toe, trivia, flashcards), automations (uptime, lights and thermostat through tools,
calendar, a tasks service) and controls (a recipe scaled by a stepper, a budget, a tip keypad,
room tiles to tap, a league table with coloured cells, a streak over days).

Where `live.py` judges a few hand-picked runs, `apps.py` lives with the program. Once the model
has a draft that test-ran clean, the program is started and then runs when its own schedule and
`again()` say, over a timeline of hours or days:

- the web and the tools change under it (`web`, `tools`; a fixture can be
  `{"__js": "(arg, world, ctx) => value"}`, a pretend service with a state that taps and runs
  share);
- the owner taps what's on the screen, found by its label, not by the event name the model
  chose (`do`; a tap can name another to look for with `or`, as a score is a + button or a
  stepper), and the screen wakes;
- the screen is checked at given times (`check`: what it shows and hides, widget kinds, ticked
  items, chart points, what can be tapped, or a function);
- every notification must fall in a window the case lists, with the right level and words;
  anything else notified is a failure, which is how "once, not on every check" is tested;
- tool calls, fetches and model calls can be counted between two times (a watchlist that
  stops fetching after the close, a viewer that only asks the model on a tap).

It also records what the device would note about the scenes (scrolling, clipped text), and asks
the model afterwards which widget or host call it missed; the answers are evidence for what to
add next. With `--out`, each checked screen is saved as a scene file that the simulator renders:

```sh
python3 tools/evals/apps.py --list
python3 tools/evals/apps.py --rounds 2 --jobs 4 --out runs/     # everything, twice
python3 tools/evals/apps.py pomodoro bosses --out runs/
cargo run -q -p w7c-sim -- --screenshots shots/ scene:runs/round1/bosses-1.json
```

A failure is the model's, the guide's, a missing widget's, or the case's: read the conversation
(`<case>.json`) and the script (`<case>.js`) before deciding which.
