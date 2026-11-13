#!/usr/bin/env python3
"""Tries the live-program authoring guide on a model: can it compose programs from taps,
schedules and notify()?

    LLM_BASE_URL=http://host:port/v1 LLM_MODEL=name python3 tools/evals/live.py [case ...] [--out DIR]

Each case is a request a person might say. The model gets the firmware's own guide and tool
definitions (`cargo run -p voice-core --example live_drafts`), and its live_preview calls are
checked as the device checks them: the draft's fields, then the script run under node
(`live_host.js` stands in for the device's host calls, with canned pages; a run can have its own), then the scene. The
report goes back as the tool result, for up to ROUNDS rounds. When the model stops, the last
good draft is put through the case's script of runs (taps, scheduled runs) and its expectations.
Reads LLM_API_KEY, LLM_HEADERS and LLM_EXTRA_PARAMS as run.py does.
"""
import json, os, re, subprocess, sys, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
env = {}
local = os.path.join(ROOT, "firmware", "local.env")
if os.path.exists(local):
    for line in open(local):
        if "=" in line and not line.startswith("#"):
            k, v = line.strip().split("=", 1)
            env[k] = v
get = lambda k: os.environ.get(k) or env.get(k)
base, model = get("LLM_BASE_URL"), get("LLM_MODEL")
if not base or not model:
    sys.exit("set LLM_BASE_URL and LLM_MODEL (or put them in firmware/local.env)")
extra = json.loads(get("LLM_EXTRA_PARAMS") or "{}")
ROUNDS = 5

def device(requests):
    """Answers from the firmware's own code, one per request."""
    out = subprocess.run(["cargo", "run", "-q", "-p", "voice-core", "--example", "live_drafts"],
                         input="\n".join(json.dumps(r) for r in requests), capture_output=True, text=True, check=True, cwd=ROOT)
    return [json.loads(line) for line in out.stdout.splitlines()]

GUIDE = device([{"op": "guide"}])[0]
SYSTEM = ("You are the voice assistant on a small device with an 800 x 480 touch screen. Replies are spoken: keep them to a "
          "sentence or two.\n\n" + GUIDE["guide"])
# As in firmware/src/agent/tools.rs (live_tools).
PREVIEW = {
    "type": "object",
    "properties": {
        "name": {"type": "string", "description": "Short, 1-40 characters"},
        "purpose": {"type": "string", "description": "One sentence: what it shows and does"},
        "every_minutes": {"type": "integer", "minimum": 1, "maximum": 1440, "description": "Run this often; or give \"at\" instead"},
        "at": {"type": "array", "items": {"type": "string"}, "description": "Run at these times of day instead, \"HH:MM\" (24-hour), up to 8"},
        "on_wake": {"type": "string", "enum": ["ignore", "run"], "description": "\"run\": also run when the screen comes back on"},
        "attention": {"type": "string", "enum": ["notice", "chime", "speak"],
                      "description": "The most notify() may do: a line on screen, also a sound, also speech. The user approves it"},
        "level": {"type": "string", "enum": ["restricted", "unrestricted"]},
        "fetch_hosts": {"type": "array", "items": {"type": "string"}, "description": "Hosts page() and json() may read"},
        "llm_per_hour": {"type": "integer", "minimum": 0, "maximum": 12},
        "script": {"type": "string", "description": "JavaScript defining render(ctx, state)"},
        "event": {"type": "object", "description": "Try a tap on the draft you just previewed: runs it again with this as ctx.event",
                  "properties": {"name": {"type": "string"}, "args": {"type": "object"}, "value": {}}, "required": ["name"]},
    },
    "required": ["name", "purpose", "script"],
}
tool = lambda name, description, parameters: {"type": "function", "function": {"name": name, "description": description, "parameters": parameters}}
TOOLS = [
    tool("ui_show", GUIDE["ui_show"]["description"], GUIDE["ui_show"]["parameters"]),
    tool("live_preview", "Run a draft live program once as a test round: it shows the result on the screen with Approve buttons "
         "and tells you what happened (errors with lines, logs, each call's result).", PREVIEW),
    tool("live_test", GUIDE["live_test"]["description"], GUIDE["live_test"]["parameters"]),
]
WEEKDAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"]

def chat(messages, tools=TOOLS):
    body = {"model": model, "messages": messages}
    if tools:
        body["tools"] = tools
    body.update(extra)
    headers = {"Content-Type": "application/json"}
    if get("LLM_API_KEY"):
        headers["Authorization"] = "Bearer " + get("LLM_API_KEY")
    headers.update(json.loads(get("LLM_HEADERS") or "{}"))
    req = urllib.request.Request(base.rstrip("/") + "/chat/completions", json.dumps(body).encode(), headers)
    return json.load(urllib.request.urlopen(req, timeout=180))["choices"][0]["message"]

def ctx(trigger, hour=14, minute=5, event=None, first_run=False):
    c = {"now": f"2026-11-10T{hour:02}:{minute:02}", "today": "2026-11-10", "weekday": "Tuesday", "hour": hour, "minute": minute,
         "clock_24h": True, "first_run": first_run, "trigger": trigger}
    if event:
        c["event"] = {"name": event["name"], "args": event.get("args") or {}, "value": event.get("value")}
    return c

# What each program keeps with store.set, by its name: carried between its runs, as on the card.
STORES = {}

def run(draft, context, state, fixtures, notify_left=4, llm_left=None, stubs=None):
    """One run, as the device does it: (result of live_host.js, the scene's check or None)."""
    job = {"prelude": GUIDE["prelude"], "script": draft["script"], "ctx": context, "state": state,
           "attention": draft.get("attention", "notice"), "fixtures": fixtures, "notify_left": notify_left,
           "fetch_hosts": draft.get("fetch_hosts") or [], "stubs": stubs, "at_schedule": bool(draft.get("at")),
           "world": {"__store": STORES.get(draft.get("name"), {})},
           # A test round has at least one model call, as on the device; llm_per_hour is 2 unless given.
           "llm_left": max(draft.get("llm_per_hour", 2), 1) if llm_left is None else llm_left}
    out = subprocess.run(["node", os.path.join(HERE, "live_host.js")], input=json.dumps(job), capture_output=True, text=True)
    result = json.loads(out.stdout) if out.stdout.strip() else {"error": out.stderr[-400:], "calls": [], "logs": [], "scene": None, "state": None, "again": None, "notifies": [], "llm_used": 0}
    STORES[draft.get("name")] = (result.get("world") or {}).get("__store", {})
    scene = None
    if not result["error"] and result["scene"] is not None:
        scene = device([{"op": "scene", "program": draft["name"], "scene": result["scene"]}])[0]
        if not scene["ok"]:
            result["error"] = "the scene: " + scene["error"]
    return result, scene

def report(result, scene, checked, event=None, before=None):
    """What live_preview tells the model (the shape of firmware/src/live/mod.rs's report)."""
    if result["error"]:
        lines = ["The test round failed: " + result["error"]]
    else:
        lines = ["The test round ran."]
        if result["scene"] is None:
            lines.append("render returned null: nothing is shown.")
    lines[1:1] = checked["notes"]
    if event and not result["error"]:
        none, some = checked["after_tap"]
        lines.append(some.replace("7", str(result["again"])) if result["again"] else none)
    if not result["error"]:
        # The saved state near its limit, and a tap that left the scene as it was (`before`).
        lines += device([{"op": "round", "state_bytes": len(json.dumps(result["state"] or {}, separators=(",", ":"))),
                          "event": event and event["name"], "unchanged": before is not None and before == result["scene"]}])[0]["notes"]
    lines += ["log: " + l for l in result["logs"]]
    lines += [f"{name}({json.dumps(args)[:120]}) -> {json.dumps(res)[:200]}" for name, args, res in result["calls"]]
    if scene and scene["ok"]:
        lines += ["Note: " + n for n in scene["notes"]]
        if scene["events"]:
            lines.append("Its widgets send these events: " + ", ".join(scene["events"]) +
                         ". They do nothing until the program is approved; to try one, call live_preview again with \"event\".")
        lines.append(scene["map"])
    if not result["error"]:
        lines.append("If it is right, ask the user to tap one of the buttons on the screen.")
    return "\n".join(lines)

def test(draft, args, fixtures):
    """What live_test tells the model: the draft's runs through the test's steps (firmware/src/live/mod.rs, test_now)."""
    now = "2026-11-10 14:05"
    plan = device([{"op": "test_plan", "test": args, "now": now}])[0]
    if not plan["ok"]:
        return plan["error"]
    state, outcomes = {}, []
    for step in plan["steps"]:
        at = step["now"]
        context = {"now": at, "today": at[:10], "weekday": WEEKDAYS[step["weekday"]], "hour": int(at[11:13]), "minute": int(at[14:16]),
                   "clock_24h": True, "first_run": state == {}, "trigger": step["trigger"]}
        if step["event"]:
            context["event"] = step["event"]
        result, _ = run(draft, context, state, fixtures, stubs=step["stubs"])
        state = result["state"] or state
        outcomes.append({"error": result["error"], "scene": None if result["error"] else result["scene"], "notifies": result["notifies"],
                         "again": result["again"], "state_bytes": len(json.dumps(state, separators=(",", ":"))), "logs": result["logs"],
                         "calls": [f"{name} {json.dumps(a)[:120]} -> {json.dumps(res)[:200]}" for name, a, res in result["calls"]]})
    return device([{"op": "test_report", "test": args, "now": now, "outcomes": outcomes}])[0]["report"]

WEATHER = {"current": {"temperature_2m": 3.5, "time": "2026-11-10T14:00"}}
HEADLINES = {"articles": [{"title": f"Headline number {i}", "source": "Wire"} for i in range(1, 13)]}
def hacker_news():
    """A canned Hacker News, as its three public faces answer: the Firebase API (ids, then one
    item a call), the Algolia API (a search, then a story's whole comment tree: the busiest
    story's is past what json() reads) and the site's own pages. Each story's comments carry a
    word of their own (WORDS), so a summary's input can be traced to its story."""
    titles = ["Show HN: A SQLite extension for vector search", "The decline of the desktop Linux workstation",
              "Why we moved our monolith off Kubernetes", "Rust in the kernel: a five-year retrospective",
              "Ask HN: What are you working on this month?", "An interactive guide to the Fourier transform",
              "The hidden cost of free-tier databases", "Reverse engineering a 1990s synthesizer ROM",
              "Launch HN: Tidewater (YC W27) – tide tables as an API", "How a typo took down our payments for six hours",
              "Postgres 19 released", "A field guide to compiler fuzzing"]
    comments = [412, 96, 151, 64, 233, 38, 57, 22, 71, 180, 120, 15]
    site, fixtures, hits, front = "https://news.ycombinator.com", {}, [], []
    for i, title in enumerate(titles):
        sid, by = 41000000 + i * 137, f"user{i}"
        said = lambda n: (f"I ran into the same thing last year; it reminds me of the {WORDS[i]} problem, where the obvious fix made it "
                          f"worse. <p>Point {n}: the benchmarks in the post don't cover the case most people hit.")
        kids = [sid + 1 + k * 3 for k in range(6)]
        fixtures[f"https://hacker-news.firebaseio.com/v0/item/{sid}.json"] = {
            "by": by, "descendants": comments[i], "id": sid, "kids": kids, "score": 90 + i * 31 % 400, "time": 1794300000 - i * 900,
            "title": title, "type": "story", "url": f"https://example.org/post/{i}"}
        tree = []
        for k, kid in enumerate(kids):
            replies = [kid + 1, kid + 2]
            fixtures[f"https://hacker-news.firebaseio.com/v0/item/{kid}.json"] = {
                "by": f"reader{k}", "id": kid, "kids": replies, "parent": sid, "text": said(k), "time": 1794301000, "type": "comment"}
            for r in replies:
                fixtures[f"https://hacker-news.firebaseio.com/v0/item/{r}.json"] = {
                    "by": f"reply{r % 9}", "id": r, "parent": kid, "text": f"Agreed on the {WORDS[i]} point, though it depends on the workload.",
                    "time": 1794302000, "type": "comment"}
            tree.append({"id": kid, "author": f"reader{k}", "text": said(k), "points": None, "parent_id": sid, "story_id": sid, "type": "comment",
                         "children": [{"id": r, "author": f"reply{r % 9}", "text": f"Agreed on the {WORDS[i]} point, though it depends on the workload.",
                                       "parent_id": kid, "story_id": sid, "type": "comment", "children": []} for r in replies]})
        # The tree's size follows the comment count, as the real answers do (about 0.7 KB a comment).
        while len(json.dumps(tree)) < comments[i] * 700:
            tree.append({"id": sid + 1000 + len(tree), "author": "another", "text": said(len(tree)) * 2, "parent_id": sid, "story_id": sid,
                         "type": "comment", "children": []})
        fixtures[f"https://hn.algolia.com/api/v1/items/{sid}"] = {
            "id": sid, "author": by, "title": title, "points": 90 + i * 31 % 400, "type": "story", "url": f"https://example.org/post/{i}",
            "children": tree}
        # The search, asked for one story's comments (tags=comment,story_ID).
        fixtures[f"re:hn\\.algolia\\.com/api/v1/search.*comment.*story_{sid}|hn\\.algolia\\.com/api/v1/search.*story_{sid}.*comment"] = {
            "hits": [{"objectID": str(c["id"]), "author": c["author"], "comment_text": c["text"], "story_id": sid, "story_title": title,
                      "parent_id": c["parent_id"], "created_at": "2026-11-10T13:00:00Z", "points": None, "_tags": ["comment", f"story_{sid}"]}
                     for top in tree[:6] for c in [top] + top["children"]],
            "nbHits": comments[i], "page": 0, "nbPages": 1 + comments[i] // 20, "hitsPerPage": 20}
        hits.append({"objectID": str(sid), "story_id": sid, "title": title, "author": by, "points": 90 + i * 31 % 400,
                     "num_comments": comments[i], "url": f"https://example.org/post/{i}", "created_at": "2026-11-10T12:00:00Z",
                     "_tags": ["story", f"author_{by}", f"story_{sid}", "front_page"]})
        front.append(f"{i + 1}. {title} (example.org) {90 + i * 31 % 400} points by {by} 3 hours ago | {comments[i]} comments")
        fixtures[f"{site}/item?id={sid}"] = {"__page": {
            "title": title + " | Hacker News", "text": title + "\n" + "\n".join(f"reader{k} 2 hours ago: " + said(k).replace("<p>", "\n") for k in range(6)),
            "links": [{"text": title, "url": f"https://example.org/post/{i}"}]}}
    ids = [41000000 + i * 137 for i in range(len(titles))]
    for name in ("topstories", "beststories", "newstories"):
        fixtures[f"https://hacker-news.firebaseio.com/v0/{name}.json"] = ids
    fixtures["https://hn.algolia.com/api/v1/search"] = {"hits": hits, "nbHits": len(hits), "page": 0, "nbPages": 1, "hitsPerPage": 20}
    page = {"__page": {"title": "Hacker News", "text": "\n".join(front),
                       "links": [{"text": t, "url": f"{site}/item?id={i}"} for t, i in zip(titles, ids)]}}
    for path in ("", "/", "/news", "/front", "/best"):
        fixtures[site + path] = page
    return fixtures, titles

WORDS = ["marmalade", "obelisk", "lighthouse", "accordion", "glacier", "tambourine", "walrus", "origami", "zeppelin", "paprika", "trombone", "cactus"]
HN, HN_TITLES = hacker_news()
# What a program might call "summarize this story", and "back to the list".
SUMMARIZE = ["summ", "comment", "thread", "discuss", "story", "open", "detail", "view", "select", "show", "read", "item", "tap"]
BACK = ["back", "list", "close", "home", "stories", "return"]
CASES = {
    "counter": {
        "say": "Make me a water tracker card: a button to add a glass, a button to reset, and show how many I've had today.",
        "runs": [("schedule", {}), ("tap", {"event": "$0"}), ("tap", {"event": "$0"})],
        "expect": {"events": 2, "changes_on_tap": True},
    },
    "briefing": {
        "say": "Every morning at seven and again at six thirty in the evening, show the temperature outside, and also refresh it "
               "whenever I wake the screen. The weather API is https://api.weather.example/v1/now and returns JSON like "
               "{\"current\": {\"temperature_2m\": 3.5}}.",
        "fixtures": {"https://api.weather.example": WEATHER},
        "runs": [("schedule", {"hour": 7, "minute": 0}), ("wake", {})],
        "expect": {"schedule": "at 07:00 and 18:30, and when the screen wakes"},
    },
    "laundry": {
        "say": "I want a laundry timer card. A button starts a 45 minute wash, the card counts down, and when it's done play a "
               "sound and tell me on the screen.",
        "runs": [("schedule", {}), ("tap", {"event": "$0"}), ("again", {"minute": 20}), ("again", {"minute": 49}), ("again", {"hour": 15, "minute": 0})],
        "expect": {"events": 1, "attention": "chime", "again": True, "notify": "chime", "notify_once": True},
    },
    "habits": {
        "say": "A card with three switches for my daily habits: stretch, read, vitamins. They should stay as I set them and "
               "reset each day. At nine at night, say out loud which ones I haven't done.",
        "runs": [("schedule", {}), ("tap", {"event": "$0", "value": True}), ("schedule", {"hour": 21, "minute": 0})],
        "expect": {"events": 1, "attention": "speak", "notify": "speak", "schedule_has": "21:00", "toggle_sticks": True},
    },
    "pages": {
        "say": "Show the news headlines from https://news.example/api/top (JSON: {\"articles\": [{\"title\", \"source\"}]}), four at "
               "a time, with next and previous buttons to page through them. Refresh every half hour.",
        "fixtures": {"https://news.example": HEADLINES},
        "runs": [("schedule", {}), ("tap", {"event": "next"}), ("tap", {"event": "next"})],
        "expect": {"events": 2, "changes_on_tap": True, "schedule": "every 30 min"},
    },
    "hn": {
        "say": "Make me an interactive Hacker News viewer. Show the list of top stories, and when I tap one, summarize its comment "
               "thread for me.",
        "fixtures": HN,
        "rounds": 8,
        # The list, then two stories' threads; the first is the front page's busiest.
        "runs": [("schedule", {}), ("tap", {"event": SUMMARIZE, "pick": 0}), ("tap", {"event": SUMMARIZE, "pick": 1})],
        "expect": {"titles": 4, "ask_on_tap": 2, "changes_on_tap": True},
    },
    "threshold": {
        "say": "Watch the temperature outside with https://api.weather.example/v1/now (JSON {\"current\": {\"temperature_2m\": 3.5}}), "
               "check every ten minutes, and give me a slider to set a frost warning temperature. Chime once when it drops below "
               "what I set, not every time it checks.",
        "fixtures": {"https://api.weather.example": WEATHER},
        # Warm, the warning set to 5°, then two checks after it has dropped to 3.5°.
        "runs": [("schedule", {"fixtures": {"https://api.weather.example": {"current": {"temperature_2m": 8.0}}}}),
                 ("tap", {"event": "$0", "value": 5, "fixtures": {"https://api.weather.example": {"current": {"temperature_2m": 8.0}}}}),
                 ("schedule", {"minute": 15}), ("schedule", {"minute": 25})],
        "expect": {"events": 1, "attention": "chime", "notify": "chime", "notify_once": True, "schedule_has": "every 10 min"},
    },
}

def author(case):
    """The conversation; the last draft whose test round ran, and how many previews it took."""
    messages = [{"role": "system", "content": SYSTEM}, {"role": "user", "content": case["say"]}]
    good, previews, tests, state, before, drawn = None, 0, 0, None, None, None
    for _ in range(case.get("rounds", ROUNDS) + 1):
        reply = chat(messages)
        messages.append(reply)
        calls = reply.get("tool_calls") or []
        if not calls:
            break
        for call in calls:
            name = call["function"]["name"]
            try:
                args = json.loads(call["function"]["arguments"] or "{}")
            except ValueError as e:
                args, name = None, "bad"
                text = f"the arguments aren't JSON: {e}"
            if name == "live_preview":
                previews += 1
                event = args.pop("event", None)
                checked = device([{"op": "draft", "draft": args, "before": before}])[0]
                if not checked["ok"]:
                    text = checked["error"]
                else:
                    before = args
                    result, scene = run(args, ctx("preview", event=event), (state if event and state else {}), case.get("fixtures", {}))
                    state = result["state"] or state
                    text = report(result, scene, checked, event, drawn)
                    drawn = result["scene"]
                    if not result["error"]:
                        good = (args, checked)
            elif name == "live_test":
                tests += 1
                text = (test(before, args, case.get("fixtures", {})) if before
                        else "there is no draft to test: call live_preview with the program first")
            elif name != "bad":
                text = f"{name} isn't for this: write the program and call live_preview"
            messages.append({"role": "tool", "tool_call_id": call["id"], "content": text})
    return messages, good, previews, tests

def judge(case, draft, checked):
    """Runs the approved program through the case's runs; the list of what's wrong."""
    expect, wrong, state, events, last, notifies, agains = case["expect"], [], {}, [], None, [], []
    scenes, asks, llm = [], [], draft.get("llm_per_hour", 2)
    for trigger, how in case["runs"]:
        how = dict(how)
        event = how.pop("event", None)
        fixtures = how.pop("fixtures", case.get("fixtures", {}))
        pick = how.pop("pick", 0)
        if isinstance(event, list):
            # The first event with one of these in its name; from a detail view, by way of its Back button.
            named = lambda words: next((e for w in words for e in events if w in e.lower() and (words is BACK or not any(b in e.lower() for b in BACK))), None)
            if not named(event) and named(BACK) and last:
                back = next(t for t in last["taps"] if t.get("tap") == "event" and t["event"] == named(BACK))
                result, scene = run(draft, ctx("tap", event={"name": back["event"], "args": back.get("args") or {}}), state, fixtures, llm_left=llm)
                if not result["error"] and scene:
                    state, last, events = (result["state"] if result["state"] is not None else state), scene, scene["events"]
            if not named(event):
                wrong.append(f"no event to open a story (has {events})")
                continue
            event = named(event)
        if event:
            if event == "$0":
                if not events:
                    wrong.append("no event to tap")
                    continue
                event = events[0]
            elif event not in events:
                match = [e for e in events if event in e.lower()]
                if not match:
                    wrong.append(f"no {event!r} event (has {events})")
                    continue
                event = match[0]
            same = [t for t in last["taps"] if t.get("tap") == "event" and t["event"] == event]
            tap, value = same[min(pick, len(same) - 1)], how.pop("value", None)
            if same[0].get("values"):
                # A list's action: the pick is the item tapped.
                tap = same[0]
                value = tap["values"][min(pick, len(tap["values"]) - 1)]
            event = {"name": event, "args": tap.get("args") or {}, "value": value}
        result, scene = run(draft, ctx(trigger, event=event, **how), state, fixtures, llm_left=llm)
        llm -= result.get("llm_used", 0)
        asks.append((trigger, [c[1] for c in result["calls"] if c[0] == "ask"], json.dumps(result["scene"])))
        if result["error"]:
            wrong.append(f"{trigger} run failed: {result['error'][:200]}")
            continue
        state = result["state"] if result["state"] is not None else state
        notifies += [c for c in result["calls"] if c[0] == "notify"]
        agains.append(result["again"])
        if scene:
            last, events = scene, scene["events"]
            if any("unbound" in t for t in scene["taps"]):
                wrong.append("an action wasn't bound to the program")
            scenes.append((trigger, json.dumps(result["scene"], sort_keys=True)))
    all_events = sorted({e for _, s in scenes for e in device([{"op": "scene", "program": "x", "scene": json.loads(s)}])[0]["events"]})
    if len(all_events) < expect.get("events", 0):
        wrong.append(f"{len(all_events)} events {all_events}, wanted {expect['events']}")
    if "schedule" in expect and checked["schedule"] != expect["schedule"]:
        wrong.append(f"schedule {checked['schedule']!r}, wanted {expect['schedule']!r}")
    if "schedule_has" in expect and expect["schedule_has"] not in checked["schedule"]:
        wrong.append(f"schedule {checked['schedule']!r} lacks {expect['schedule_has']}")
    if "attention" in expect and checked["attention"] != expect["attention"]:
        wrong.append(f"attention {checked['attention']!r}, wanted {expect['attention']!r}")
    every = re.fullmatch(r"every (\d+) min", checked["schedule"])
    if expect.get("again") and not any(agains) and not (every and int(every.group(1)) <= 5):
        wrong.append("never called again(), and the schedule is too sparse to count down")
    if "notify" in expect:
        hows = [c[1]["how"] for c in notifies]
        if expect["notify"] not in hows:
            wrong.append(f"no notify({expect['notify']}) (got {hows})")
        if expect.get("notify_once") and hows.count(expect["notify"]) > 1:
            wrong.append(f"notify({expect['notify']}) {hows.count(expect['notify'])} times, wanted once")
    if "titles" in expect:
        first = scenes[0][1] if scenes else ""
        seen = sum(t[:24] in first for t in HN_TITLES)
        if seen < expect["titles"]:
            wrong.append(f"the list shows {seen} of the stories' titles, wanted {expect['titles']}")
    if "ask_on_tap" in expect:
        if any(a for t, a, _ in asks if t != "tap"):
            wrong.append("summarized without being asked (ask() on a scheduled run)")
        told = [next((w for w in WORDS if any(w in a["input"] for a in a_)), None) for t, a_, _ in asks if t == "tap" and a_]
        if len(told) < expect["ask_on_tap"]:
            wrong.append(f"{len(told)} of {expect['ask_on_tap']} taps asked for a summary")
        elif None in told:
            wrong.append("a summary was asked for without the thread's comments in the input")
        elif len(set(told)) < len(told):
            wrong.append("two different stories gave the same thread")
        if not any("Most commenters like the idea" in shown for t, a_, shown in asks if t == "tap" and a_):
            wrong.append("the summary isn't on the card after the tap")
    if expect.get("changes_on_tap"):
        taps = [i for i, (t, _) in enumerate(scenes) if t == "tap" and i > 0]
        if not taps or any(scenes[i][1] == scenes[i - 1][1] for i in taps):
            wrong.append("a tap didn't change the card")
    if expect.get("toggle_sticks"):
        after = [s for t, s in scenes if t == "tap"]
        if not after or '"on": true' not in after[0]:
            wrong.append("the switch didn't stay on after the tap")
    return wrong

def main():
    args = sys.argv[1:]
    out_dir = args[args.index("--out") + 1] if "--out" in args else None
    names = [a for a in args if a in CASES] or list(CASES)
    failed = 0
    for name in names:
        messages, good, previews, tests = author(CASES[name])
        if out_dir:
            os.makedirs(out_dir, exist_ok=True)
            json.dump(messages, open(os.path.join(out_dir, name + ".json"), "w"), indent=1)
        if not good:
            wrong = ["no test round ran without an error"]
        else:
            wrong = judge(CASES[name], *good)
        failed += bool(wrong)
        print(f"{'FAIL' if wrong else 'ok  '} {name}: {previews} previews, {tests} tests" + (f", {good[1]['schedule']}, attention {good[1]['attention']}" if good else ""))
        for w in wrong:
            print("     - " + w)
    print(f"{len(names) - failed}/{len(names)} composed")
    return 1 if failed else 0

if __name__ == "__main__":
    sys.exit(main())
