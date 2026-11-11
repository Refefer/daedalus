#!/usr/bin/env python3
"""A suite of applications a model is asked to write as live programs, each judged by living with it.

Where `live.py`'s cases run a program a few times by hand, a case here (`app_cases.py`) has a
*timeline*: the program is started, then runs when its own schedule and its again() calls say
it would, while the world changes under it (what the web and the tools answer, by the time of
day), the owner taps widgets (found by what they say, not by the event's name) and wakes the
screen. The case then checks what was on the screen at given times and what was notified when;
a notification the case didn't expect counts against the program.

    python3 tools/evals/apps.py [case ...] [--rounds N] [--jobs J] [--out DIR] [--list]

Needs LLM_BASE_URL and LLM_MODEL (an OpenAI-compatible endpoint), as live.py does. With --out,
each case's conversation, result and the scenes it was checked on are saved (the scenes render
with `w7c-sim --screenshots DIR scene:FILE.json`), and `summary.json` has every round.
"""
import concurrent.futures, copy, datetime, json, os, re, subprocess, sys

import live
from app_cases import CASES

BASE = datetime.datetime(2026, 11, 10)  # a Tuesday
MAX_RUNS = 800
# Fields of a scene that aren't text on the screen.
NOT_TEXT = {"type", "action", "color", "align", "style", "id", "icon", "name", "size", "state", "height", "trend", "title_align",
            "keep", "span", "rows", "col", "row", "min", "max", "points", "series", "y_min", "y_max", "seconds", "checked", "on",
            "checkable", "striped", "grid", "values", "date", "value_arg"}

def minute(spec):
    """"08:00", or "D+2 08:00" for two days on: minutes from the first day's midnight."""
    day = 0
    if spec.startswith("D+"):
        head, spec = spec.split(" ", 1)
        day = int(head[2:])
    h, m = spec.split(":")
    return day * 1440 + int(h) * 60 + int(m)

def clock(t):
    return ("" if t < 1440 else f"D+{t // 1440} ") + f"{t % 1440 // 60:02}:{t % 60:02}"

def context(t, trigger, event=None, first_run=False):
    at = BASE + datetime.timedelta(minutes=t)
    c = {"now": at.strftime("%Y-%m-%dT%H:%M"), "today": at.strftime("%Y-%m-%d"), "weekday": at.strftime("%A"), "hour": at.hour,
         "minute": at.minute, "clock_24h": True, "first_run": first_run, "trigger": trigger}
    if event:
        c["event"] = {"name": event["name"], "args": event.get("args") or {}, "value": event.get("value")}
    return c

def at_time(changes, t, base=None):
    """What a list of (from, {…}) changes adds up to at t, over base."""
    out = dict(base or {})
    for start, change in sorted(changes or [], key=lambda c: minute(c[0])):
        if minute(start) <= t:
            out.update(change)
    return out

def host(draft, ctx, state, fixtures, tools, world, notify_left=4, llm_left=None, stubs=None):
    """One run under node: live_host.js's answer, with the scene checked by the firmware's code."""
    job = {"prelude": live.GUIDE["prelude"], "script": draft["script"], "ctx": ctx, "state": state,
           "attention": draft.get("attention", "notice"), "fixtures": fixtures, "tools": tools, "world": world,
           "notify_left": notify_left, "fetch_hosts": draft.get("fetch_hosts") or [], "stubs": stubs, "at_schedule": bool(draft.get("at")),
           "llm_left": max(draft.get("llm_per_hour", 2), 1) if llm_left is None else llm_left}
    out = subprocess.run(["node", os.path.join(live.HERE, "live_host.js")], input=json.dumps(job), capture_output=True, text=True)
    blank = {"error": out.stderr[-400:] or "the script didn't finish", "calls": [], "logs": [], "scene": None, "state": None,
             "again": None, "notifies": [], "llm_used": 0, "world": world}
    result = json.loads(out.stdout) if out.stdout.strip() else blank
    scene = None
    if not result["error"] and result["scene"] is not None:
        scene = live.device([{"op": "scene", "program": draft["name"], "scene": result["scene"]}])[0]
        if not scene["ok"]:
            result["error"] = "the scene: " + scene["error"]
    return result, scene

def direct(tools, world, name, args):
    """A tool's fixture asked outside a run (a tapped tool action, the model trying a tool): (result, world)."""
    out = subprocess.run(["node", os.path.join(live.HERE, "live_host.js")],
                         input=json.dumps({"direct": {"tool": name, "args": args}, "tools": tools, "world": world, "ctx": {}}),
                         capture_output=True, text=True)
    got = json.loads(out.stdout)
    return got["result"], got["world"]

def texts(scene):
    """Every text and figure a scene puts on the screen."""
    found = []
    def walk(node, key=None):
        if isinstance(node, dict):
            for k, v in node.items():
                if k not in NOT_TEXT or (k == "name" and node.get("type") != "icon" and "points" not in node) or (k == "rows" and isinstance(v, list)):
                    walk(v, k)
                elif k == "seconds" and isinstance(v, (int, float)):
                    found.append(f"{int(v) // 60}:{int(v) % 60:02}")
        elif isinstance(node, list):
            for v in node:
                walk(v, key)
        elif isinstance(node, bool) or node is None:
            pass
        else:
            found.append(str(node))
    walk(scene)
    return found

def widgets(scene):
    for card in (scene or {}).get("cards") or []:
        for w in card.get("widgets") or []:
            if isinstance(w, dict):
                yield card, w

def tappables(scene):
    """What can be tapped: {kind, label, where, action, value, on}."""
    found = []
    last, around = None, ""
    for card, w in widgets(scene):
        if card is not last:
            last, around = card, str(card.get("title") or "")
        def add(kind, label, action, **more):
            if isinstance(action, dict):
                found.append({"kind": kind, "label": str(label or ""), "action": action,
                              "where": " ".join([around, str(label or ""), json.dumps(action.get("args") or {})]), **more})
        kind = w.get("type")
        if kind == "button":
            add("button", w.get("label"), w.get("action"))
        elif kind == "buttons":
            for b in w.get("buttons") or []:
                add("button", b.get("label"), b.get("action"))
        elif kind == "toggle":
            add("toggle", w.get("label"), w.get("action"), on=bool(w.get("on")))
        elif kind == "slider":
            add("slider", w.get("label"), w.get("action"))
        elif kind == "stepper":
            low, high = w.get("min", 0), w.get("max", 100)
            add("stepper", w.get("label"), w.get("action"), low=low, high=high, now=w.get("value", low), step=w.get("step", 1))
        elif kind == "tiles" and w.get("action"):
            for i, tile in enumerate(w.get("tiles") or []):
                add("item", " ".join(str(tile.get(k) or "") for k in ("label", "value", "detail")), w["action"], value=i)
        elif kind == "list" and w.get("action"):
            for i, item in enumerate(w.get("items") or []):
                item = item if isinstance(item, dict) else {"text": item}
                label = " ".join(str(item.get(k) or "") for k in ("text", "detail"))
                add("item", label, w["action"], value=item.get("value", i))
        # What a tappable sits under: the card's title and the widgets before it.
        around += " " + " ".join(texts(w))[:200]
    return found

def find_tap(scene, want):
    """The tappable a case's {tap: kind, label: pattern, where?: pattern} means, or None."""
    kinds = {"any": ("button", "toggle", "slider", "stepper", "item"), "press": ("button", "item"),
             "slider": ("slider", "stepper")}.get(want["tap"], (want["tap"],))
    fits = [t for t in tappables(scene) if t["kind"] in kinds and re.search(want.get("label", ""), t["label"], re.I)
            and re.search(want.get("where", ""), t["where"], re.I)]
    if not fits and "or" in want:
        return find_tap(scene, want["or"])
    return {**fits[min(want.get("nth", 0), len(fits) - 1)], "want": want} if fits else None

class Life:
    """A program running through a case's timeline."""
    def __init__(self, case, draft):
        self.case, self.draft, self.tl = case, draft, case["timeline"]
        self.state, self.world = {}, copy.deepcopy(case.get("world", {}))
        self.screen, self.checked_scene = None, None
        self.notifies, self.tool_calls, self.fetches, self.asks = [], [], [], []
        self.wrong, self.quality, self.runs, self.llm_times, self.errors = [], [], 0, [], 0
        self.last_run, self.due, self.due_why = None, None, "schedule"
        self.frames = []

    def say(self, problem):
        if problem not in self.wrong:
            self.wrong.append(problem)

    def fixtures(self, t):
        return at_time(self.tl.get("web"), t, self.case.get("fixtures")), at_time(self.tl.get("tools"), t, self.case.get("tools"))

    def run(self, t, trigger, event=None):
        self.runs += 1
        fixtures, tools = self.fixtures(t)
        notify_left = 4 - sum(1 for n in self.notifies if n["t"] > t - 60)
        llm_left = self.draft.get("llm_per_hour", 2) - sum(1 for u in self.llm_times if u > t - 60)
        result, scene = host(self.draft, context(t, trigger, event, first_run=self.last_run is None), self.state, fixtures, tools,
                             self.world, notify_left, max(llm_left, 0))
        self.world = result.get("world", self.world)
        self.llm_times += [t] * result.get("llm_used", 0)
        for name, args, res in result["calls"]:
            if name == "tool":
                self.tool_calls.append({"t": t, "name": args.get("name"), "args": args.get("args") or {}})
            elif name in ("json", "page"):
                self.fetches.append({"t": t, "url": args.get("url")})
            elif name == "ask":
                self.asks.append({"t": t, "input": str(args.get("input"))})
        if result["error"]:
            self.errors += 1
            self.say(f"{clock(t)} {trigger} run failed: {result['error'][:220]}")
            return None
        self.state = result["state"] if result["state"] is not None else self.state
        # The first run of a program with times of day only shows the line (Trigger::may_sound).
        silent = trigger == "start" and self.draft.get("at")
        for how, text in result["notifies"]:
            self.notifies.append({"t": t, "how": "notice" if silent else how, "text": text})
        if result["scene"] is not None:
            self.screen, self.checked_scene = result["scene"], scene
        return result["again"]

    def schedule(self, t, again, tap=False):
        """When it next runs by itself, after a run at t (voice_core::live::next_due)."""
        times = self.draft.get("at")
        if times:
            day = t // 1440 * 1440
            later = sorted(d + minute(x) for x in times for d in (day, day + 1440))
            clock_next = next(x for x in later if x > t)
            if again and t + again < clock_next:
                self.due, self.due_why = t + again, "again"
            elif not tap or self.due is None or self.due <= t:
                self.due, self.due_why = clock_next, "schedule"
        elif again:
            self.due, self.due_why = t + again, "again"
        elif not tap:
            self.due, self.due_why = t + int(self.draft.get("every_minutes") or 15), "schedule"

    def tap(self, t, want):
        target = find_tap(self.screen, want)
        if not target:
            if not want.get("optional"):
                have = [f"{x['kind']} {x['label']!r}" for x in tappables(self.screen)][:12]
                self.say(f"{clock(t)}: nothing to tap for {want.get('what') or want.get('label')!r} (the screen has {have or 'nothing to tap'})")
            return
        want = target["want"]  # the alternative that was found, when the case gave one
        action, value = target["action"], want.get("value", target.get("value"))
        if target["kind"] == "toggle" and "value" not in want:
            value = not target["on"]
        if target["kind"] == "stepper":
            # "by": taps of + (or, negative, of −), sent as the last one's value.
            value = want["value"] if "value" in want else target["now"] + want.get("by", 1) * target["step"]
            value = round(min(max(value, target["low"]), target["high"]), 3)
        if "event" in action:
            event = {"name": action["event"], "args": action.get("args") or {}, "value": value}
        elif "tool" in action:
            args = dict(action.get("args") or {})
            if action.get("value_arg"):
                args[action["value_arg"]] = value
            _, tools = self.fixtures(t)
            if action["tool"] not in tools:
                self.say(f"{clock(t)}: the tapped widget calls {action['tool']}, which isn't a tool")
                return
            result, self.world = direct(tools, self.world, action["tool"], args)
            self.tool_calls.append({"t": t, "name": action["tool"], "args": args})
            event = {"name": "tool", "args": {"tool": action["tool"], "ok": result["ok"]}, "value": None}
        else:
            self.say(f"{clock(t)}: {target['label']!r} only speaks to the assistant; the program doesn't hear the tap")
            return
        before = json.dumps(self.screen, sort_keys=True)
        again = self.run(t, "tap", event)
        if want.get("changes", True) and json.dumps(self.screen, sort_keys=True) == before:
            self.say(f"{clock(t)}: tapping {target['label']!r} didn't change the screen")
        self.schedule(t, again, tap=True)

    def check(self, t, expect, n):
        if self.screen is None:
            self.say(f"{clock(t)}: nothing on the screen")
            return
        self.frames.append((n, clock(t), self.screen))
        seen = "\n".join(texts(self.screen))
        kinds = [w.get("type") for _, w in widgets(self.screen)]
        for pattern in expect.get("shows", []):
            if not re.search(pattern, seen, re.I):
                self.say(f"{clock(t)}: the screen doesn't show /{pattern}/ (it shows: {' | '.join(texts(self.screen))[:260]})")
        for pattern in expect.get("hides", []):
            if re.search(pattern, seen, re.I):
                self.say(f"{clock(t)}: the screen still shows /{pattern}/")
        for pattern in expect.get("kinds", []):
            if not any(re.fullmatch(pattern, k or "") for k in kinds):
                self.say(f"{clock(t)}: no {pattern} widget (has {sorted({str(k) for k in kinds})})")
        items = [i for _, w in widgets(self.screen) if w.get("type") == "list" for i in w.get("items") or [] if isinstance(i, dict)]
        toggles = [w for _, w in widgets(self.screen) if w.get("type") == "toggle"]
        for key, wanted in (("checked", True), ("unchecked", False)):
            for pattern in expect.get(key, []):
                marks = [bool(i.get("checked")) for i in items if re.search(pattern, str(i.get("text")), re.I)]
                marks += [bool(w.get("on")) for w in toggles if re.search(pattern, str(w.get("label")), re.I)]
                if not marks or any(m != wanted for m in marks):
                    self.say(f"{clock(t)}: /{pattern}/ isn't shown {'ticked' if wanted else 'unticked'}")
        if "points_min" in expect:
            longest = max([len(w.get("points") or []) for _, w in widgets(self.screen)] +
                          [len(s.get("points") or []) for _, w in widgets(self.screen) for s in w.get("series") or [] if isinstance(s, dict)] + [0])
            if longest < expect["points_min"]:
                self.say(f"{clock(t)}: the longest line of points has {longest}, wanted {expect['points_min']}")
        if "taps" in expect:
            for want in expect["taps"]:
                if not find_tap(self.screen, want):
                    self.say(f"{clock(t)}: nothing to tap for {want.get('what') or want.get('label')!r}")
        if "that" in expect:
            problem = expect["that"](self.screen, texts(self.screen), self)
            if problem:
                self.say(f"{clock(t)}: {problem}")
        if self.checked_scene:
            for note in self.checked_scene["notes"]:
                if note not in self.quality:
                    self.quality.append(note)
            rows = re.search(r"this scene uses (\d+) of them", self.checked_scene["map"])
            if rows and int(rows.group(1)) > 6 and "scrolls" not in " ".join(self.quality):
                self.quality.append(f"scrolls: {rows.group(1)} rows at {clock(t)}")

    def live(self):
        start, end = minute(self.tl["start"]), minute(self.tl["end"])
        todo = sorted([(minute(t), 1, i, what) for i, (t, what) in enumerate(self.tl.get("do", []))] +
                      [(minute(t), 2, i, what) for i, (t, what) in enumerate(self.tl.get("check", []))], key=lambda x: x[:3])
        self.schedule(start, self.run(start, "start"))
        self.last_run = start
        while self.runs < MAX_RUNS:
            upcoming = todo[0][0] if todo else end + 1
            if self.due is not None and self.due <= min(upcoming, end):
                t, why = self.due, self.due_why
                self.due = None
                self.schedule(t, self.run(t, why))
                self.last_run = t
            elif todo:
                t, kind, n, what = todo.pop(0)
                if kind == 2:
                    self.check(t, what, n)
                elif what == "wake":
                    if self.draft.get("on_wake") == "run" and t - self.last_run >= 5:
                        self.schedule(t, self.run(t, "wake"))
                        self.last_run = t
                elif "set_world" in what:
                    self.world = {**(self.world or {}), **what["set_world"]}
                else:
                    self.tap(t, what)
            else:
                break
        if self.runs >= MAX_RUNS:
            self.say(f"ran {MAX_RUNS} times before {clock(self.due or 0)}: more often than the timeline can follow")
        self.verdicts()
        return self

    def verdicts(self):
        within = lambda item, span: minute(span[0]) <= item["t"] <= minute(span[1])
        claimed = set()
        for want in self.tl.get("notify", []):
            got = [i for i, n in enumerate(self.notifies) if within(n, want["between"])
                   and (want.get("how") is None or n["how"] in want["how"].split("|"))
                   and re.search(want.get("says", ""), n["text"], re.I)]
            label = f"{want.get('how') or 'a notice'} between {want['between'][0]} and {want['between'][1]}" + (f" saying /{want['says']}/" if want.get("says") else "")
            wrong = [self.notifies[i]["text"] for i in got if want.get("not_says") and re.search(want["not_says"], self.notifies[i]["text"], re.I)]
            if wrong:
                self.say(f"the {label} shouldn't say /{want['not_says']}/: {wrong[0]!r}")
            if not got:
                near = [f"{clock(n['t'])} {n['how']} {n['text']!r}" for n in self.notifies][:6]
                self.say(f"no {label} (it notified: {near or 'never'})")
            elif len(got) > want.get("most", 1):
                self.say(f"{len(got)} times {label}, wanted {want.get('most', 1)}")
            claimed.update(got)
        if not self.tl.get("other_notifies_ok"):
            for i, n in enumerate(self.notifies):
                if i not in claimed and n["how"] == "notice":
                    self.quality.append(f"a notice nobody asked for at {clock(n['t'])}: {n['text']!r}")
                elif i not in claimed:
                    self.say(f"an unexpected {n['how']} at {clock(n['t'])}: {n['text']!r}")
        for want in self.tl.get("tool_calls", []):
            got = [c for c in self.tool_calls if c["name"] == want["name"] and re.search(want.get("args", ""), json.dumps(c["args"]), re.I)
                   and ("between" not in want or within(c, want["between"]))]
            if "most" in want:
                if len(got) > want["most"]:
                    self.say(f"{want['name']} called {len(got)} times, at most {want['most']} wanted")
            elif not got:
                self.say(f"{want['name']} wasn't called with /{want.get('args', '')}/ (calls: {[(c['name'], c['args']) for c in self.tool_calls][:6]})")
        for want in self.tl.get("fetches", []):
            got = [f for f in self.fetches if within(f, want["between"]) and re.search(want.get("url", ""), f["url"] or "")]
            if len(got) > want.get("most", 10 ** 6):
                self.say(f"{len(got)} fetches between {want['between'][0]} and {want['between'][1]}, at most {want['most']} wanted")
            if len(got) < want.get("least", 0):
                self.say(f"{len(got)} fetches between {want['between'][0]} and {want['between'][1]}, at least {want['least']} wanted")
        for want in self.tl.get("asks", []):
            got = [a for a in self.asks if within(a, want["between"]) and re.search(want.get("input", ""), a["input"], re.I | re.S)]
            if len(got) > want.get("most", 10 ** 6) or len(got) < want.get("least", 0):
                self.say(f"{len(got)} ask() calls between {want['between'][0]} and {want['between'][1]}" +
                         (f" with /{want['input']}/ in the input" if want.get("input") else "") +
                         f", wanted {want.get('least', 0)} to {want.get('most', 'any')}")

WISH = ("(A question from the device's developers, not from the user; answer in one or two lines of plain text and call no tools.) "
        "While writing this program, was there something you wanted to show on the screen or do in the script that the widgets "
        "or the script's calls couldn't, so you settled for less? Name the widget or call you missed and what it would have "
        "drawn or done. If there was nothing, say \"nothing\".")

def author(case):
    """The conversation, the last draft whose test round ran (with its check), and the counts."""
    tools_defs = live.TOOLS + [live.tool(n, d, p) for n, d, p in case.get("tool_defs", [])]
    start = minute(case["timeline"]["start"])
    fixtures, tools = at_time(case["timeline"].get("web"), start, case.get("fixtures")), at_time(case["timeline"].get("tools"), start, case.get("tools"))
    messages = [{"role": "system", "content": live.SYSTEM}, {"role": "user", "content": case["say"]}]
    good, counts, state, before, drawn = None, {"previews": 0, "tests": 0, "turns": 0}, None, None, None
    world = copy.deepcopy(case.get("world", {}))
    for _ in range(case.get("turns", 12)):
        reply = live.chat(messages, tools_defs)
        messages.append(reply)
        calls = reply.get("tool_calls") or []
        if not calls:
            break
        counts["turns"] += 1
        for call in calls:
            name = call["function"]["name"]
            try:
                args = json.loads(call["function"]["arguments"] or "{}")
            except ValueError as e:
                args, name = None, "bad"
                text = f"the arguments aren't JSON: {e}"
            if name == "live_preview":
                counts["previews"] += 1
                event = args.pop("event", None)
                checked = live.device([{"op": "draft", "draft": args, "before": before}])[0]
                if not checked["ok"]:
                    text = checked["error"]
                else:
                    before = args
                    result, scene = host(args, context(start, "preview", event), (state if event and state else {}), fixtures, tools, world)
                    state, world = result["state"] or state, result.get("world", world)
                    text = live.report(result, scene, checked, event, drawn)
                    drawn = result["scene"]
                    if not result["error"]:
                        good = (args, checked)
            elif name == "live_test":
                counts["tests"] += 1
                text = test(before, args, fixtures, tools, world) if before else "there is no draft to test: call live_preview with the program first"
            elif name in tools:
                result, world = direct(tools, world, name, args)
                text = result["text"]
            elif name != "bad":
                text = f"{name} isn't for this: write the program and call live_preview"
            messages.append({"role": "tool", "tool_call_id": call["id"], "content": text})
    wish = None
    if good and "--no-wish" not in sys.argv:
        try:
            wish = (live.chat(messages + [{"role": "user", "content": WISH}], None).get("content") or "").strip()
        except Exception as e:  # the wish is extra; a failed call mustn't lose the case
            wish = f"(no answer: {e})"
    return messages, good, counts, wish

def test(draft, args, fixtures, tools, world):
    """What live_test tells the model (live.test, with a case's tools and world behind the stubs)."""
    now = "2026-11-10 14:05"
    plan = live.device([{"op": "test_plan", "test": args, "now": now}])[0]
    if not plan["ok"]:
        return plan["error"]
    state, outcomes, world = {}, [], copy.deepcopy(world)
    for step in plan["steps"]:
        at = step["now"]
        ctx = {"now": at, "today": at[:10], "weekday": live.WEEKDAYS[step["weekday"]], "hour": int(at[11:13]), "minute": int(at[14:16]),
               "clock_24h": True, "first_run": state == {}, "trigger": step["trigger"]}
        if step["event"]:
            ctx["event"] = step["event"]
        result, _ = host(draft, ctx, state, fixtures, tools, world, stubs=step["stubs"])
        state = result["state"] or state
        outcomes.append({"error": result["error"], "scene": None if result["error"] else result["scene"], "notifies": result["notifies"],
                         "again": result["again"], "state_bytes": len(json.dumps(state, separators=(",", ":"))), "logs": result["logs"],
                         "calls": [f"{name} {json.dumps(a)[:120]} -> {json.dumps(res)[:200]}" for name, a, res in result["calls"]]})
    return live.device([{"op": "test_report", "test": args, "now": now, "outcomes": outcomes}])[0]["report"]

def one(name, out_dir):
    case = CASES[name]
    try:
        messages, good, counts, wish = author(case)
    except Exception as e:
        return {"case": name, "ok": False, "wrong": [f"the conversation failed: {e}"], "quality": [], "previews": 0, "tests": 0, "wish": None}
    result = {"case": name, "previews": counts["previews"], "tests": counts["tests"], "wish": wish, "quality": [], "runs": 0}
    if not good:
        result["wrong"] = ["no test round ran without an error"]
    else:
        draft, checked = good
        life = Life(case, draft).live()
        expect = case.get("expect", {})
        for key in ("schedule", "attention"):
            if key in expect and not re.search(expect[key], checked[key], re.I):
                life.say(f"{key} is {checked[key]!r}, wanted /{expect[key]}/")
        result.update(wrong=life.wrong, quality=life.quality, runs=life.runs, schedule=checked["schedule"], attention=checked["attention"])
        if out_dir:
            for n, when, scene in life.frames:
                json.dump(scene, open(os.path.join(out_dir, f"{name}-{n}.json"), "w"))
            open(os.path.join(out_dir, name + ".js"), "w").write(draft["script"])
    result["ok"] = not result["wrong"]
    if out_dir:
        json.dump(messages, open(os.path.join(out_dir, name + ".json"), "w"), indent=1)
        json.dump(result, open(os.path.join(out_dir, name + ".result.json"), "w"), indent=1)
    return result

def main():
    args = sys.argv[1:]
    flag = lambda name, default: args[args.index(name) + 1] if name in args else default
    if "--list" in args:
        for name, case in CASES.items():
            print(f"{name:14} {case['kind']:11} {case['say'][:110]}")
        return 0
    out, rounds, jobs = flag("--out", None), int(flag("--rounds", 1)), int(flag("--jobs", 4))
    names = [a for a in args if a in CASES] or list(CASES)
    summary = []
    for r in range(1, rounds + 1):
        out_dir = out and os.path.join(out, f"round{r}")
        if out_dir:
            os.makedirs(out_dir, exist_ok=True)
        with concurrent.futures.ThreadPoolExecutor(jobs) as pool:
            results = list(pool.map(lambda n: one(n, out_dir), names))
        for res in results:
            print(f"{'ok  ' if res['ok'] else 'FAIL'} {res['case']}: {res['previews']} previews, {res['tests']} tests, {res.get('runs', 0)} runs"
                  + (f", {res['schedule']}, attention {res['attention']}" if "schedule" in res else ""), flush=True)
            for w in res["wrong"]:
                print("     - " + w)
            for q in res["quality"]:
                print("     ~ " + q)
            if res.get("wish") and not re.fullmatch(r"\W*nothing\W*", res["wish"], re.I):
                print("     ? " + res["wish"][:300].replace("\n", " "))
        print(f"round {r}: {sum(x['ok'] for x in results)}/{len(results)}", flush=True)
        summary.append(results)
        if out:
            json.dump(summary, open(os.path.join(out, "summary.json"), "w"), indent=1)
    if rounds > 1:
        print("\nPassed, by case:")
        for i, name in enumerate(names):
            print(f"  {name:14} {sum(rnd[i]['ok'] for rnd in summary)}/{rounds}")
    return 0 if all(x["ok"] for rnd in summary for x in rnd) else 1

if __name__ == "__main__":
    sys.exit(main())
