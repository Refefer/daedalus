# Live programs

Small programs the assistant writes, with the owner, that keep part of the screen up to date
from the web or an MCP server: "keep today's calendar on the screen", "a new recipe every hour".
The assistant drafts a program, runs it once as a test round on the screen, and the owner
approves it; from then on the device runs it on a schedule, without the model (unless the
program asks for one structured answer, within a budget).

## Runtime

Programs are JavaScript, run by QuickJS-ng (the `espressif/quickjs-ng` component) behind a small
C interface (`firmware/components/w7c_js`, wrapped by `firmware/src/live/js.rs`):

- values cross between the device and the script as JSON;
- the script reaches the device only through one function, `__host(name, args)`, answered in Rust;
  the standard JavaScript library is there, but no files, timers, sockets or modules;
- its memory comes from PSRAM, with a limit (1 MB), and its stack is limited;
- it is stopped once its time budget is spent; time spent waiting in host calls doesn't count;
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
