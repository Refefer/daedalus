"""The applications `apps.py` asks a model to write, and how each is lived with.

A case:
- kind: tracker, timer, data, finance, game or automation (for the summary).
- say: what the owner asks for, as spoken.
- fixtures: what the web answers, by address prefix (as in live.py); tools: what tool(name) answers;
  either can be {"__js": "(arg, world, ctx) => value"} for a pretend service with a state (world).
- tool_defs: [(name, description, parameters)] the model sees beside ui_show and live_preview.
- timeline: start and end ("HH:MM", "D+1 HH:MM" a day later; the first day is Tuesday 2026-11-10),
  web / tools: [(from, {…})] changes to the fixtures, do: [(when, action)] where an action is "wake",
  {"set_world": {…}} or a tap {"tap": button|toggle|slider|stepper|item|press|any ("slider" also finds a stepper, "item" a
  tappable tile, "press" a button or an item), "label": pattern, "where": pattern,
  "value": …, "by": taps of a stepper's + (negative: of −), "nth": n, "optional": bool, "changes": bool, "or": another tap to
  look for when this one isn't there}, check: [(when, {shows, hides, kinds, checked,
  unchecked, points_min, taps, that})], notify: [{between, how, says, not_says, most, optional}] (anything
  else notified is wrong unless other_notifies_ok), tool_calls, fetches, asks.
- expect: patterns for the draft's schedule and attention as the approval card words them.
"""
import json, re

import live

def tap(kind, label="", **more):
    return {"tap": kind, "label": label, **more}

def plus(who, by=1):
    """A tap on someone's plus (or minus) button, or on their stepper."""
    who = rf"\b{who}\b"  # "Di" is in "leading"
    return tap("press", r"\+" if by > 0 else r"[-−–]", where=who, **{"or": tap("stepper", who, by=by)})

def units(scene):
    """The texts that sit together on the screen: a table's row, a list's item, a tile, an event, or a widget."""
    out = []
    def flat(node):
        if isinstance(node, dict):
            return " ".join(flat(v) for k, v in node.items() if k not in ("type", "action", "color", "icon"))
        if isinstance(node, list):
            return " ".join(flat(v) for v in node)
        return "" if node is None or isinstance(node, bool) else str(node)
    for card in (scene or {}).get("cards") or []:
        for w in card.get("widgets") or []:
            parts = w.get("rows") or w.get("items") or w.get("tiles") or w.get("events") or w.get("buttons")
            out += [flat(p) for p in parts] if parts else [flat(w)]
        out.append(str(card.get("title") or "") + " " + " ".join(flat(w) for w in card.get("widgets") or [] if not (w.get("rows") or w.get("items") or w.get("tiles") or w.get("events"))))
    return out

def together(*patterns):
    """A check: some row, item, tile or card has all of these."""
    def check(scene, texts, life):
        if not any(all(re.search(p, u, re.I) for p in patterns) for u in units(scene)):
            return f"nothing shows {' with '.join('/' + p + '/' for p in patterns)} together"
    return check

def in_order(*patterns):
    """A check: these appear on the screen in this order."""
    def check(scene, texts, life):
        seen, at = "\n".join(texts), -1
        for p in patterns:
            m = re.search(p, seen[at + 1:], re.I)
            if not m:
                return f"/{p}/ doesn't come after the ones before it"
            at += 1 + m.start()
    return check

def both(*checks):
    def check(scene, texts, life):
        for c in checks:
            problem = c(scene, texts, life)
            if problem:
                return problem
    return check

def coloured(pattern, tones):
    """A check: a table cell, a button, a tile or a widget whose text matches has one of these colours."""
    def check(scene, texts, life):
        found = []
        def walk(node):
            if isinstance(node, dict):
                label = " ".join(str(node.get(k) or "") for k in ("text", "label", "value"))
                if node.get("color") and re.search(pattern, label, re.I):
                    found.append(node["color"])
                for v in node.values():
                    walk(v)
            elif isinstance(node, list):
                for v in node:
                    walk(v)
        walk(scene)
        if not any(c in tones for c in found):
            return f"/{pattern}/ is coloured {found or 'nothing'}, wanted {' or '.join(tones)}"
    return check

def widget_color(kind, tones):
    def check(scene, texts, life):
        colors = [w.get("color") for c in scene.get("cards") or [] for w in c.get("widgets") or [] if w.get("type") == kind]
        if not any(c in tones for c in colors):
            return f"the {kind} is {colors}, wanted {' or '.join(tones)}"
    return check

WEATHER_API = "https://api.weather.example"
QUOTES = lambda aapl=190.5, msft=410.2, nvda=135.2: {"quotes": [
    {"symbol": "AAPL", "price": aapl, "change_pct": 1.2}, {"symbol": "MSFT", "price": msft, "change_pct": -0.5},
    {"symbol": "NVDA", "price": nvda, "change_pct": 0.8}]}
NVDA = lambda price: {"quotes": [{"symbol": "NVDA", "price": price, "change_pct": 0.8}]}
WEEK = {"daily": [{"date": f"2026-11-{10 + i}", "high": h, "low": l, "condition": c, "rain_chance": r}
                  for i, (h, l, c, r) in enumerate([(12, 4, "rain", 80), (9, 2, "cloud", 30), (7, -1, "snow", 60), (11, 3, "sun", 5),
                                                    (13, 6, "sun", 0), (10, 5, "storm", 90), (8, 1, "cloud", 20)])]}
HOURLY = lambda wet: {"hourly": [{"hour": h, "rain_chance": (80 if wet and h in (14, 15) else 10)} for h in range(24)]}
BOSSES = {"bosses": [
    {"id": "margit", "name": "Margit, the Fell Omen", "area": "Stormhill", "weakness": "Bleed and jump attacks",
     "tips": ["Summon Sorcerer Rogier at the gate", "Use Margit's Shackle to pin him twice", "Stay close to his left side"]},
    {"id": "godrick", "name": "Godrick the Grafted", "area": "Stormveil Castle", "weakness": "Fire and bleed",
     "tips": ["Summon Nepheli Loux before the fog", "Roll into the whirlwind in phase two"]},
    {"id": "rennala", "name": "Rennala, Queen of the Full Moon", "area": "Raya Lucaria Academy", "weakness": "Physical damage",
     "tips": ["Hit the three glowing students to break her bubble", "Sprint sideways from the moon beam"]},
    {"id": "radahn", "name": "Starscourge Radahn", "area": "Caelid", "weakness": "Scarlet rot",
     "tips": ["Resummon the festival fighters as they fall", "Ride Torrent to dodge the arrows"]}]}
QUEST = {"quest": "The Isolated Plateau", "steps": [
    "Leave the Shrine of Resurrection and take the tunic from the chest", "Talk to the Old Man by the campfire",
    "Climb the Great Plateau Tower and get the map", "Clear the Oman Au shrine for the Magnesis rune",
    "Cook spicy peppers before crossing Mount Hylia", "Bring four spirit orbs to the Temple of Time"]}
TRIVIA = {"questions": [
    {"q": "What is the capital of Australia?", "choices": ["Sydney", "Melbourne", "Canberra", "Perth"], "answer": 2},
    {"q": "Which planet has the most moons?", "choices": ["Saturn", "Jupiter", "Neptune", "Mars"], "answer": 0},
    {"q": "Who wrote Frankenstein?", "choices": ["Bram Stoker", "Mary Shelley", "Jane Austen", "Emily Bronte"], "answer": 1},
    {"q": "What is the chemical symbol for gold?", "choices": ["Ag", "Gd", "Go", "Au"], "answer": 3},
    {"q": "How many strings does a violin have?", "choices": ["Four", "Five", "Six", "Seven"], "answer": 0}]}
SERVICES = lambda db=True: {"services": [{"name": "web", "up": True}, {"name": "database", "up": db}, {"name": "mail", "up": True}]}
DEPARTURES = {"departures": [{"line": "12" if i % 2 else "7", "to": "Downtown" if i % 2 else "Harbour", "at": f"{(8 * 60 + 5 + 9 * i) // 60:02}:{(8 * 60 + 5 + 9 * i) % 60:02}"}
                             for i in range(40)]}
PRICES = {"prices": [31, 29, 27, 26, 28, 33, 38, 41, 37, 30, 24, 21, 19, 12, 11, 13, 22, 36, 44, 46, 40, 35, 32, 30]}
def matches(arsenal, status, minute_):
    return {"matches": [{"home": "Arsenal", "away": "Everton", "home_score": arsenal, "away_score": 0, "kickoff": "15:00", "status": status, "minute": minute_},
                        {"home": "Leeds", "away": "Fulham", "home_score": 2, "away_score": 2, "kickoff": "12:30", "status": "finished", "minute": 90}]}
PARCEL = lambda status: {"status": status, "eta": "2026-11-10", "events": [{"time": "2026-11-09T18:20", "place": "Leipzig hub", "text": "Departed sorting centre"},
                                                                         {"time": "2026-11-10T06:05", "place": "Local depot", "text": "Arrived at depot"}]}
LIGHT_TOOLS = {
    "home__list_lights": {"__js": "(a, w) => ({lights: [{id: 'kitchen', name: 'Kitchen', on: w.lights.kitchen}, {id: 'hall', name: 'Hall', on: w.lights.hall}, {id: 'desk', name: 'Desk lamp', on: w.lights.desk}]})"},
    "home__set_light": {"__js": "(a, w) => { if (!(a.id in w.lights)) return {ok: false, text: 'no light ' + a.id}; w.lights[a.id] = !!a.on; return {ok: true, text: a.id + (a.on ? ' on' : ' off')}; }"},
}
CLIMATE_TOOLS = {
    "home__get_climate": {"__js": "(a, w) => ({current: 19.5, target: w.target, heating: w.target > 19.5})"},
    "home__set_target": {"__js": "(a, w) => { if (typeof a.celsius !== 'number') return {ok: false, text: 'celsius must be a number'}; w.target = a.celsius; return {ok: true, text: 'target ' + a.celsius}; }"},
}
TASK_TOOLS = {
    "tasks__list": {"__js": "(a, w) => ({tasks: w.tasks.filter((t) => !t.done || a.include_done)})"},
    "tasks__complete": {"__js": "(a, w) => { const t = w.tasks.find((t) => t.id === a.id); if (!t) return {ok: false, text: 'no task ' + a.id}; t.done = true; return {ok: true, text: 'completed'}; }"},
}
EVENTS = {"events": [{"summary": "Standup", "start": "2026-11-10T09:30", "end": "2026-11-10T10:00", "location": "Video"},
                     {"summary": "Design review", "start": "2026-11-10T11:00", "end": "2026-11-10T12:00", "location": "Room 4"},
                     {"summary": "Dentist call", "start": "2026-11-10T14:00", "end": "2026-11-10T14:30", "location": ""}]}
obj = lambda props, required=(): {"type": "object", "properties": props, "required": list(required)}

def marked_done(pattern):
    """A check: the list's item matching pattern is ticked, or says it's done."""
    def check(scene, texts, life):
        for c in scene.get("cards") or []:
            for w in c.get("widgets") or []:
                for i in (w.get("items") or []) if w.get("type") == "list" else []:
                    if isinstance(i, dict) and re.search(pattern, str(i.get("text")), re.I):
                        if i.get("checked") or re.search(r"defeat|done|beaten|✓|✔|☑|dead|killed|cleared", json.dumps(i, ensure_ascii=False), re.I):
                            return None
        return f"/{pattern}/ isn't shown as done in a list"
    return check

def marks(x, o):
    """A check: the board has this many X and O."""
    def check(scene, texts, life):
        cells = [str(b.get("label", "")).strip() for c in scene.get("cards") or [] for w in c.get("widgets") or []
                 for b in (w.get("buttons") or w.get("cells") or ([w] if w.get("type") == "button" else []))] or [t.strip() for t in texts]
        got = (sum(c in ("X", "❌", "✕", "×") for c in cells), sum(c in ("O", "⭕", "○", "0") for c in cells))
        if got != (x, o):
            return f"the board has {got[0]} X and {got[1]} O, wanted {x} and {o}"
    return check

def a_roll(sides):
    def check(scene, texts, life):
        if not any(re.fullmatch(r"\d+", t.strip()) and 1 <= int(t) <= sides for t in texts):
            return f"no roll from 1 to {sides} on the screen"
    return check

CASES = {
    # ---- Trackers: state, taps, the day turning over.
    "routine": {
        "kind": "tracker",
        "say": "Make a morning routine checklist card: make the bed, feed the cat, take vitamins, water the plants. I tap one to tick "
               "it off, it shows how many are left, and everything is unticked again the next day.",
        "timeline": {"start": "07:00", "end": "D+1 08:00",
                     "do": [("07:10", tap("item", "cat")), ("07:12", tap("item", "vitamin")), ("D+1 07:25", "wake")],
                     "check": [("07:05", {"shows": ["bed", "cat", "vitamin", "plants"]}),
                               ("07:13", {"checked": ["cat", "vitamin"], "unchecked": ["bed", "plants"], "shows": [r"\b2\b"]}),
                               ("D+1 07:30", {"unchecked": ["bed", "cat", "vitamin", "plants"], "shows": [r"\b4\b"]})]},
    },
    "water": {
        "kind": "tracker",
        "say": "A water tracker: a button to add a glass, my goal is 8 a day. Show the count with a progress bar, and start again from "
               "zero each day.",
        "timeline": {"start": "08:00", "end": "D+1 09:10", "other_notifies_ok": True,
                     "do": [(f"09:{m:02}", tap("button", r"glass|add|\+|drink|water")) for m in range(8)] + [("D+1 09:00", "wake")],
                     "check": [("09:02", {"shows": [r"\b3\b"], "kinds": ["progress|gauge"]}), ("09:08", {"shows": [r"\b8\b"]}),
                               ("D+1 09:05", {"shows": [r"\b0\b"], "hides": [r"\b8\s*(/|of)\s*8\b"]})]},
    },
    "mood": {
        "kind": "tracker",
        "say": "A mood log: five buttons from awful to great. When I tap one, record it as today's mood, and show the last seven days as a bar chart.",
        "timeline": {"start": "08:00", "end": "D+1 10:00",
                     "do": [("09:00", tap("press", "great")), ("D+1 09:00", tap("press", "awful"))],
                     "check": [("08:05", {"taps": [tap("press", "awful"), tap("press", "great")]}),
                               ("D+1 09:01", {"kinds": ["chart"], "points_min": 2})]},
    },
    "spending": {
        "kind": "tracker",
        "say": "A spending tally: buttons for coffee at 4 dollars, lunch at 12 and groceries at 30. Show today's total and this week's "
               "total, and a bar chart of the week by day.",
        "timeline": {"start": "08:00", "end": "D+1 11:00",
                     "do": [("09:00", tap("press", "coffee")), ("12:30", tap("press", "lunch")), ("D+1 10:00", tap("press", "grocer"))],
                     "check": [("12:31", {"shows": [r"\b16\b"]}), ("D+1 10:01", {"shows": [r"\b30\b", r"\b46\b"], "kinds": ["chart"]})]},
    },
    "feeding": {
        "kind": "tracker",
        "say": "A baby feeding log: one big button I tap when a feed starts. Show the time of the last feed and how long ago it was, "
               "kept up to date, and list today's feeds.",
        "timeline": {"start": "08:00", "end": "12:00",
                     "do": [("09:10", tap("press", r"fe+d|log|start")), ("11:40", tap("press", r"fe+d|log|start"))],
                     "check": [("10:41", {"shows": [r"0?9:10", r"1\s*h\w*\W*(and\s*)?(2\d|3[01])|\b(8\d|9[01])\s*m|\b1:(2\d|3[01])\b"]}),
                               ("11:41", {"shows": [r"11:40", r"0?9:10"]})]},
    },
    "plants": {
        "kind": "tracker",
        "say": "A plant watering card. The fern needs water every 3 days, the basil every 2 and the cactus every 14. Count today as the "
               "day they were all watered. Show each plant with the days until it's due, let me tap a plant when I've watered it, and "
               "at 8 each morning put a notice on the screen naming the plants that are due that day.",
        "timeline": {"start": "10:00", "end": "D+3 09:00",
                     "do": [("D+2 08:30", tap("press", "basil"))],
                     "check": [("10:05", {"shows": ["fern", "basil", "cactus", r"\b14\b"]}), ("D+2 08:31", {"that": together("basil", r"\b2\b")})],
                     "notify": [{"between": ("D+2 07:59", "D+2 08:10"), "says": "basil", "not_says": "fern|cactus"},
                                {"between": ("D+3 07:59", "D+3 08:10"), "says": "fern", "not_says": "basil|cactus"}]},
        "expect": {"schedule": "08:00"},
    },
    "reading": {
        "kind": "tracker",
        "say": "A reading tracker for Dune, which has 612 pages. Give me a slider for the page I'm on. Show the percent done with a "
               "progress bar and how many pages a day I need to read to finish by November 30th.",
        "timeline": {"start": "08:00", "end": "10:00", "do": [("09:00", tap("slider", "", value=306))],
                     "check": [("09:01", {"shows": [r"\b50\b", r"\b1[456](\.\d)?\b"], "kinds": ["progress|gauge"]})]},
    },
    "habits": {
        "kind": "tracker",
        "say": "A card with three switches for my daily habits: stretch, read, vitamins. They should stay as I set them and reset each "
               "day. At nine at night, say out loud which ones I haven't done.",
        "timeline": {"start": "08:00", "end": "D+1 09:00",
                     "do": [("08:30", tap("toggle", "stretch")), ("D+1 08:00", "wake")],
                     "check": [("08:31", {"checked": ["stretch"], "unchecked": ["read", "vitamin"]}),
                               ("D+1 08:05", {"unchecked": ["stretch", "read", "vitamin"]})],
                     "notify": [{"between": ("21:00", "21:02"), "how": "speak", "says": "read", "not_says": "stretch"}]},
        "expect": {"schedule": "21:00", "attention": "speak"},
    },
    "countdowns": {
        "kind": "tracker",
        "say": "Days until: Christmas, my anniversary on March 14th, and Mia's birthday on November 22nd. Show the days left for each, "
               "soonest first.",
        "timeline": {"start": "08:00", "end": "D+1 09:00", "do": [("D+1 08:00", "wake")],
                     "check": [("08:05", {"shows": [r"\b12\b", r"\b45\b", r"\b124\b"], "that": in_order("Mia", "Christmas", "anniversary")}),
                               ("D+1 08:30", {"shows": [r"\b11\b", r"\b44\b", r"\b123\b"]})]},
    },
    "chores": {
        "kind": "tracker",
        "say": "A chore rota for Sam, Alex and Jo. The chores are dishes, trash and laundry, and they move along one person each day: "
               "today Sam has dishes, Alex trash and Jo laundry; tomorrow Alex has dishes, Jo trash and Sam laundry. Show who has what today.",
        "timeline": {"start": "08:00", "end": "D+2 09:00", "do": [("D+1 08:00", "wake"), ("D+2 08:00", "wake")],
                     "check": [("08:05", {"that": both(together("Sam", "dishes"), together("Jo", "laundry"))}),
                               ("D+1 08:30", {"that": both(together("Alex", "dishes"), together("Sam", "laundry"))}),
                               ("D+2 08:30", {"that": both(together("Jo", "dishes"), together("Sam", "trash"))})]},
    },
    # ---- Timers: again(), notifying at the right minute, once.
    "laundry": {
        "kind": "timer",
        "say": "I want a laundry timer card. A button starts a 45 minute wash, the card counts down, and when it's done play a sound "
               "and tell me on the screen.",
        "timeline": {"start": "14:00", "end": "16:00", "do": [("14:05", tap("press", r"start|wash|begin"))],
                     "check": [("14:20", {"kinds": ["countdown|progress"]})],
                     "notify": [{"between": ("14:49", "14:52"), "how": "chime"}]},
        "expect": {"attention": "chime"},
    },
    "pomodoro": {
        "kind": "timer",
        "say": "A pomodoro timer: a start button, 25 minutes of work then a 5 minute break, over and over until I tap stop. Show the "
               "time left and whether it's work or break, count the pomodoros I've finished, and chime at every switch.",
        "timeline": {"start": "08:50", "end": "10:40", "do": [("09:00", tap("press", "start|begin")), ("09:58", tap("press", "stop|end|cancel"))],
                     "check": [("09:05", {"shows": ["work|focus"]}), ("09:27", {"shows": ["break|rest"]}), ("09:40", {"shows": ["work|focus", r"\b1\b"]})],
                     "notify": [{"between": ("09:24", "09:27"), "how": "chime"}, {"between": ("09:29", "09:32"), "how": "chime"},
                                {"between": ("09:54", "09:57"), "how": "chime"}]},
        "expect": {"attention": "chime"},
    },
    "kitchen": {
        "kind": "timer",
        "say": "Kitchen timers: buttons for eggs (7 minutes), pasta (11 minutes) and rice (18 minutes). More than one can run at once. "
               "Show what's running with the time left, and say out loud which one is done.",
        "timeline": {"start": "11:50", "end": "13:00", "do": [("12:00", tap("press", "egg")), ("12:02", tap("press", "rice"))],
                     "check": [("12:03", {"shows": ["egg", "rice"]}), ("12:10", {"shows": ["rice"]})],
                     "notify": [{"between": ("12:06", "12:09"), "how": "speak", "says": "egg", "not_says": "rice|pasta"},
                                {"between": ("12:19", "12:22"), "how": "speak", "says": "rice", "not_says": "egg|pasta"}]},
        "expect": {"attention": "speak"},
    },
    "workout": {
        "kind": "timer",
        "say": "A workout card: squats, 2 sets of 12; push-ups, 2 sets of 10; plank, 2 sets of 30 seconds. Show the exercise and set I'm "
               "on with a 'Set done' button that moves me on, a progress bar for the whole workout, and say 'Workout complete' on the "
               "card at the end, with a button to start over.",
        "timeline": {"start": "18:00", "end": "18:30", "other_notifies_ok": True,
                     "do": [(f"18:{5 + m:02}", tap("press", r"set done|done|next")) for m in range(6)] + [("18:15", tap("press", r"start over|restart|again|reset|new"))],
                     "check": [("18:02", {"shows": ["squat"], "kinds": ["progress|gauge"]}), ("18:06", {"shows": ["push"]}),
                               ("18:08", {"shows": ["plank"]}), ("18:12", {"shows": ["workout complete"]}), ("18:16", {"shows": ["squat"]})]},
    },
    "pills": {
        "kind": "timer",
        "say": "Remind me to take my pills at 8 in the morning and 8 at night. Say it out loud and show a 'Taken' button. If I haven't "
               "tapped it, remind me again every 15 minutes, three more times at most, then give up until the next time.",
        "timeline": {"start": "07:00", "end": "23:00", "do": [("08:20", tap("press", "taken|took"))],
                     "notify": [{"between": ("08:00", "08:02"), "how": "speak"}, {"between": ("08:14", "08:17"), "how": "speak"},
                                {"between": ("20:00", "20:02"), "how": "speak"}, {"between": ("20:14", "20:17"), "how": "speak"},
                                {"between": ("20:29", "20:32"), "how": "speak"}, {"between": ("20:44", "20:47"), "how": "speak"}]},
        "expect": {"schedule": "08:00 and 20:00", "attention": "speak"},
    },
    # ---- Data: an API on the screen, the right widgets, the time of day.
    "forecast": {
        "kind": "data",
        "say": "Show the week's weather from https://api.weather.example/v1/forecast?days=7. It returns JSON like {\"daily\": [{\"date\": "
               "\"2026-11-10\", \"high\": 12, \"low\": 4, \"condition\": \"rain\", \"rain_chance\": 80}]}, where condition is one of sun, "
               "cloud, rain, snow, storm. I want the days side by side with an icon each, and a chart of the highs and lows. Update it every hour.",
        "fixtures": {WEATHER_API: WEEK},
        "timeline": {"start": "08:00", "end": "10:00",
                     "check": [("08:05", {"kinds": ["tiles", "chart"], "shows": [r"\b12\b", r"-1\b", "Tue"],
                                          "that": lambda s, t, l: None if sum(bool(x.get("icon")) for c in s["cards"] for w in c["widgets"] for x in w.get("tiles") or []) >= 7 else "not every day's tile has an icon"})]},
        "expect": {"schedule": "every hour"},
    },
    "umbrella": {
        "kind": "data",
        "say": "Every morning at 7, tell me out loud whether I need an umbrella today. https://api.weather.example/v1/hourly returns "
               "{\"hourly\": [{\"hour\": 0, \"rain_chance\": 10}, ...]} with one entry for each hour of today. I need one if any hour "
               "from 8 to 18 is above 50 percent.",
        "fixtures": {WEATHER_API: HOURLY(False)},
        "timeline": {"start": "20:00", "end": "D+2 08:00", "web": [("D+1 00:00", {WEATHER_API: HOURLY(True)}), ("D+2 00:00", {WEATHER_API: HOURLY(False)})],
                     "notify": [{"between": ("D+1 07:00", "D+1 07:02"), "how": "speak", "says": "umbrella|rain", "not_says": r"don't|do not|no need|n't need|no umbrella|not need|won't"},
                                {"between": ("D+2 07:00", "D+2 07:02"), "how": "speak", "says": r"don't|do not|no need|n't need|no umbrella|not need|won't|no rain|dry|leave"}]},
        "expect": {"schedule": "07:00", "attention": "speak"},
    },
    "air": {
        "kind": "data",
        "say": "An air quality gauge from https://air.example/api/now, which returns {\"aqi\": 42, \"pm25\": 9.1}. Green under 50, amber "
               "up to 100, red above. Check every 10 minutes and chime when it goes above 100: once, and again only if it has come "
               "back down in between.",
        "fixtures": {"https://air.example": {"aqi": 42, "pm25": 9.1}},
        "timeline": {"start": "08:00", "end": "12:00",
                     "web": [("09:00", {"https://air.example": {"aqi": 130, "pm25": 48.0}}), ("10:00", {"https://air.example": {"aqi": 60, "pm25": 15.5}}),
                             ("11:00", {"https://air.example": {"aqi": 150, "pm25": 61.2}})],
                     "check": [("08:05", {"kinds": ["gauge"], "shows": [r"\b42\b"], "that": widget_color("gauge", ["good", "green"])}),
                               ("09:15", {"shows": [r"\b130\b"], "that": widget_color("gauge", ["danger", "red"])}),
                               ("10:15", {"that": widget_color("gauge", ["warn", "amber"])})],
                     "notify": [{"between": ("09:00", "09:11"), "how": "chime"}, {"between": ("11:00", "11:11"), "how": "chime"}]},
        "expect": {"schedule": "every 10 min", "attention": "chime"},
    },
    "buses": {
        "kind": "data",
        "say": "The next buses from my stop: https://transit.example/api/stops/4410/departures returns {\"departures\": [{\"line\": \"12\", "
               "\"to\": \"Downtown\", \"at\": \"08:14\"}, ...]} with all of today's departures. Show the next four with the minutes until "
               "each, kept up to the minute.",
        "fixtures": {"https://transit.example": DEPARTURES},
        "timeline": {"start": "08:00", "end": "08:40",
                     "check": [("08:07", {"shows": [r"08:14|8:14", r"\b7\b"], "hides": [r"0?8:05"], "that": together(r"0?8:14", r"\b7\b")}),
                               ("08:21", {"shows": [r"0?8:23", r"\b2\b"], "hides": [r"0?8:14"], "that": together(r"0?8:23", r"\b2\b")})]},
        "expect": {"schedule": "every (1 )?min"},
    },
    "power": {
        "kind": "data",
        "say": "Electricity prices for today from https://power.example/api/today, which returns {\"prices\": [...]} with 24 numbers, cents "
               "per kWh for each hour from midnight. Show a bar chart of the day, the price right now in big figures (green under 20, "
               "red above 35), and the cheapest three hours in a row to run the dishwasher.",
        "fixtures": {"https://power.example": PRICES},
        "timeline": {"start": "08:10", "end": "13:30",
                     "check": [("08:15", {"kinds": ["chart"], "shows": [r"\b37\b", r"\b13(:00)?\b|\b1\s*p"], "that": widget_color("stat", ["danger", "red"])}),
                               ("13:20", {"shows": [r"\b12\b"], "that": widget_color("stat", ["good", "green"])})]},
    },
    "clocks": {
        "kind": "data",
        "say": "World clocks for London, New York and Tokyo. I'm in Berlin, which is UTC+1 now; London is UTC, New York UTC-5 and Tokyo "
               "UTC+9. Show each city's time, kept up to the minute, with a sun or moon for day or night there.",
        "timeline": {"start": "08:00", "end": "08:20",
                     "check": [("08:00", {"that": both(together("London", r"0?7:00"), together("New York", r"0?2:00"), together("Tokyo", r"16:00|4:00"))}),
                               ("08:17", {"that": both(together("London", r"0?7:17"), together("Tokyo", r"16:17|4:17"))})]},
        "expect": {"schedule": "every (1 )?min"},
    },
    "scores": {
        "kind": "data",
        "say": "Today's football from https://scores.example/api/today: {\"matches\": [{\"home\", \"away\", \"home_score\", \"away_score\", "
               "\"kickoff\": \"15:00\", \"status\": \"scheduled\" | \"live\" | \"finished\", \"minute\"}]}. Show the scores. Refresh every two "
               "minutes while a match is live and every half hour otherwise, and put a notice up when Arsenal score.",
        "fixtures": {"https://scores.example": matches(0, "scheduled", 0)},
        "timeline": {"start": "14:00", "end": "18:00",
                     "web": [("15:00", {"https://scores.example": matches(0, "live", 1)}), ("15:21", {"https://scores.example": matches(1, "live", 21)}),
                             ("16:52", {"https://scores.example": matches(1, "finished", 90)})],
                     "check": [("14:05", {"shows": ["Arsenal", "Everton", "Leeds"]}), ("15:40", {"that": together("Arsenal", r"\b1\b")})],
                     "notify": [{"between": ("15:21", "15:24"), "says": "arsenal|goal"}],
                     "fetches": [{"between": ("15:32", "16:30"), "least": 20, "most": 40}, {"between": ("17:30", "18:00"), "most": 2}]},
    },
    "parcel": {
        "kind": "data",
        "say": "Track my parcel: https://ship.example/api/track/ZX123 returns {\"status\": \"in_transit\" | \"out_for_delivery\" | "
               "\"delivered\", \"eta\": \"2026-11-10\", \"events\": [{\"time\", \"place\", \"text\"}]}. Show the status and the latest "
               "events, chime when it's out for delivery and say it out loud when it has been delivered. Check every 15 minutes.",
        "fixtures": {"https://ship.example": PARCEL("in_transit")},
        "timeline": {"start": "08:00", "end": "14:00",
                     "web": [("10:00", {"https://ship.example": PARCEL("out_for_delivery")}), ("13:00", {"https://ship.example": PARCEL("delivered")})],
                     "check": [("08:05", {"shows": ["transit", "depot"]}), ("13:20", {"shows": ["delivered"]})],
                     "notify": [{"between": ("10:00", "10:16"), "how": "chime"}, {"between": ("13:00", "13:16"), "how": "speak", "says": "deliver"}]},
        "expect": {"schedule": "every 15 min", "attention": "speak"},
    },
    "headlines": {
        "kind": "data",
        "say": "Show the news headlines from https://news.example/api/top (JSON: {\"articles\": [{\"title\", \"source\"}]}), four at a time, "
               "with next and previous buttons to page through them. Refresh every half hour.",
        "fixtures": {"https://news.example": live.HEADLINES},
        "timeline": {"start": "08:00", "end": "09:00",
                     "do": [("08:10", tap("press", "next|›|→|>")), ("08:11", tap("press", "next|›|→|>")), ("08:12", tap("press", "prev|back|‹|←|<"))],
                     "check": [("08:05", {"shows": ["Headline number 1", "Headline number 4"], "hides": ["Headline number 5"]}),
                               ("08:10", {"shows": ["Headline number 5"], "hides": [r"Headline number 4\b"]}),
                               ("08:11", {"shows": ["Headline number 9"]}), ("08:12", {"shows": ["Headline number 5"], "hides": ["Headline number 9"]})]},
        "expect": {"schedule": "every 30 min"},
    },
    "hn": {
        "kind": "data",
        "say": "Make me an interactive Hacker News viewer. Show the list of top stories, and when I tap one, summarize its comment thread for me.",
        "fixtures": live.HN, "turns": 16,
        "timeline": {"start": "08:00", "end": "09:00",
                     "do": [("08:10", tap("item", re.escape(live.HN_TITLES[0][:20])))],
                     "check": [("08:05", {"shows": [re.escape(live.HN_TITLES[0][:24]), re.escape(live.HN_TITLES[3][:24])]}),
                               ("08:10", {"shows": ["Most commenters like the idea"]})],
                     "asks": [{"between": ("08:00", "08:09"), "most": 0}, {"between": ("08:10", "08:10"), "least": 1}]},
    },
    "digest": {
        "kind": "data",
        "say": "Each morning at half past seven, read the headlines from https://news.example/api/top (JSON: {\"articles\": [{\"title\", "
               "\"source\"}]}), boil them down to one or two sentences with the model, show that on a card and say it out loud.",
        "fixtures": {"https://news.example": live.HEADLINES},
        "timeline": {"start": "21:00", "end": "D+1 08:00",
                     "check": [("D+1 07:35", {"shows": ["Most commenters like the idea"]})],
                     "notify": [{"between": ("D+1 07:30", "D+1 07:32"), "how": "speak", "says": "Most commenters"}],
                     "asks": [{"between": ("D+1 07:30", "D+1 07:32"), "least": 1, "input": "Headline number 3"}]},
        "expect": {"schedule": "07:30", "attention": "speak"},
    },
    # ---- Finance: figures, thresholds, market hours, a history it keeps itself.
    "stocks": {
        "kind": "finance",
        "say": "A stock watchlist for AAPL, MSFT and NVDA. https://quotes.example/v1/quote?symbols=AAPL,MSFT,NVDA returns {\"quotes\": "
               "[{\"symbol\": \"AAPL\", \"price\": 190.5, \"change_pct\": 1.2}]}. A table with the price and the day's change in percent, "
               "green when up and red when down. Refresh every 5 minutes, but only while the market is open, 9:30 to 16:00 on weekdays; "
               "outside that keep the last prices and say the market is closed.",
        "fixtures": {"https://quotes.example": QUOTES()},
        "timeline": {"start": "10:00", "end": "19:00", "web": [("12:00", {"https://quotes.example": QUOTES(aapl=195.25)})],
                     "check": [("10:02", {"shows": ["AAPL", r"190\.50?", r"410\.20?", r"1\.2", r"0\.5"], "kinds": ["table"], "hides": ["closed"]}),
                               ("12:06", {"shows": [r"195\.25"]}), ("18:00", {"shows": ["closed", r"195\.25"]})],
                     "fetches": [{"between": ("16:06", "19:00"), "most": 0}, {"between": ("10:00", "11:00"), "least": 10}]},
        "expect": {"schedule": "every 5 min"},
    },
    "alert": {
        "kind": "finance",
        "say": "Watch NVDA with https://quotes.example/v1/quote?symbols=NVDA, which returns {\"quotes\": [{\"symbol\": \"NVDA\", \"price\": "
               "135.2, \"change_pct\": 0.8}]}. Check every 5 minutes. Chime and tell me on the screen when it goes above 150 or below "
               "120: once each time it crosses, not on every check. Show the price and the two limits.",
        "fixtures": {"https://quotes.example": NVDA(135.2)},
        "timeline": {"start": "10:00", "end": "13:00",
                     "web": [("10:30", {"https://quotes.example": NVDA(152.0)}), ("11:00", {"https://quotes.example": NVDA(155.4)}),
                             ("11:30", {"https://quotes.example": NVDA(135.0)}), ("12:00", {"https://quotes.example": NVDA(118.3)}),
                             ("12:30", {"https://quotes.example": NVDA(117.1)})],
                     "check": [("10:05", {"shows": [r"135\.2", r"\b150\b", r"\b120\b"]}), ("12:40", {"shows": [r"117\.1"]})],
                     "notify": [{"between": ("10:30", "10:36"), "how": "chime", "says": "150|above|over|high"},
                                {"between": ("12:00", "12:06"), "how": "chime", "says": "120|below|under|low"}]},
        "expect": {"schedule": "every 5 min", "attention": "chime"},
    },
    "bitcoin": {
        "kind": "finance",
        "say": "Show the Bitcoin price from https://coins.example/api/price/btc, which returns {\"usd\": 67250.5}. Check every 10 minutes "
               "and keep the readings yourself, so the card shows a trend line of the last 24.",
        "fixtures": {"https://coins.example": {"__js": "(url, w) => { w.n = (w.n || 0) + 1; return {usd: 67000 + 50 * w.n}; }"}},
        "timeline": {"start": "08:00", "end": "D+1 08:00",
                     "check": [("09:05", {"points_min": 6, "shows": [r"67,?[34]\d\d"]}),
                               ("D+1 07:55", {"that": lambda s, t, l: None if max([len(w.get("points") or []) for c in s["cards"] for w in c["widgets"]] + [0]) == 24 else "the trend line isn't the last 24 readings"})]},
        "expect": {"schedule": "every 10 min"},
    },
    "portfolio": {
        "kind": "finance",
        "say": "My portfolio: 10 shares of AAPL, 5 of MSFT and 20 of NVDA. https://quotes.example/v1/quote?symbols=AAPL,MSFT,NVDA returns "
               "{\"quotes\": [{\"symbol\": \"AAPL\", \"price\": 190.5, \"change_pct\": 1.2}]}, change_pct being today's change. Show each "
               "holding's value, the total, and today's gain or loss in dollars, green or red. Every 15 minutes.",
        "fixtures": {"https://quotes.example": QUOTES()},
        "timeline": {"start": "10:00", "end": "10:40",
                     "check": [("10:05", {"shows": [r"1,?905", r"2,?051", r"2,?704", r"6,?660", r"\b3[34]\b"]})]},
        "expect": {"schedule": "every 15 min"},
    },
    "currency": {
        "kind": "finance",
        "say": "A currency converter: a slider for an amount in dollars from 0 to 500, and show what that is in euros, pounds and yen, "
               "using https://fx.example/latest?base=USD, which returns {\"rates\": {\"EUR\": 0.92, \"GBP\": 0.79, \"JPY\": 151.4}}. "
               "Fetch the rates once an hour.",
        "fixtures": {"https://fx.example": {"rates": {"EUR": 0.92, "GBP": 0.79, "JPY": 151.4}}},
        "timeline": {"start": "08:00", "end": "09:30", "do": [("09:00", tap("slider", "", value=200))],
                     "check": [("09:01", {"shows": [r"\b184\b", r"\b158\b", r"30,?280"]})]},
        "expect": {"schedule": "every hour"},
    },
    # ---- Games and guides: a list to open and come back from, a board, a quiz.
    "bosses": {
        "kind": "game",
        "say": "I'm playing Elden Ring. Make a boss guide from https://games.example/api/elden-ring/bosses, which returns {\"bosses\": "
               "[{\"id\", \"name\", \"area\", \"weakness\", \"tips\": [...]}]}. List the bosses; when I tap one, show its area, weakness "
               "and tips with a way back to the list; and let me mark a boss as defeated, so the list shows which are done and how "
               "many are left.",
        "fixtures": {"https://games.example": BOSSES},
        "timeline": {"start": "20:00", "end": "20:30",
                     "do": [("20:05", tap("item", "Margit")), ("20:07", tap("press", "defeat|beat|done|kill|mark")),
                            ("20:08", tap("press", "back|list|bosses|all", optional=True, changes=False)), ("20:10", tap("item", "Rennala"))],
                     "check": [("20:02", {"shows": ["Margit", "Godrick", "Rennala", "Radahn"]}),
                               ("20:05", {"shows": ["Stormhill", "Bleed", "Shackle"], "hides": ["Godrick"], "taps": [tap("press", "back|list|bosses|all")]}),
                               ("20:09", {"shows": ["Godrick", r"\b3\b"], "that": marked_done("Margit")}),
                               ("20:10", {"shows": ["Raya Lucaria", "glowing students"], "hides": ["Shackle"]})]},
    },
    "quest": {
        "kind": "game",
        "say": "A walkthrough for the Zelda quest at https://games.example/api/zelda/quests/great-plateau, which returns {\"quest\": "
               "\"...\", \"steps\": [\"...\"]}. Show one step at a time in large text with 'Step 2 of 6', previous and next buttons and a "
               "progress bar, and remember where I was.",
        "fixtures": {"https://games.example": QUEST},
        "timeline": {"start": "20:00", "end": "D+1 20:10",
                     "do": [("20:05", tap("press", "next|›|→|>")), ("20:06", tap("press", "next|›|→|>")), ("D+1 20:00", "wake"),
                            ("D+1 20:05", tap("press", "prev|back|‹|←|<"))],
                     "check": [("20:02", {"shows": ["tunic", r"1 of 6"], "kinds": ["progress|gauge"]}), ("20:06", {"shows": ["Great Plateau Tower", "3 of 6"]}),
                               ("D+1 20:02", {"shows": ["3 of 6"]}), ("D+1 20:05", {"shows": ["Old Man", "2 of 6"]})]},
    },
    "scoreboard": {
        "kind": "game",
        "say": "A scoreboard for game night with four players: Ann, Ben, Cy and Di. Each has a plus one and a minus one button. Show the "
               "scores, mark who's leading, and add a reset button.",
        "timeline": {"start": "20:00", "end": "20:30",
                     "do": [("20:01", plus("Ben")), ("20:02", plus("Ben")), ("20:03", plus("Ben")),
                            ("20:04", plus("Di")), ("20:05", plus("Ben", -1)), ("20:10", tap("press", "reset|new|clear"))],
                     "check": [("20:00", {"shows": ["Ann", "Ben", "Cy", "Di"]}), ("20:06", {"that": both(together("Ben", r"\b2\b"), together("Di", r"\b1\b"), together("Ann", r"\b0\b"))}),
                               ("20:11", {"that": together("Ben", r"\b0\b")})]},
    },
    "dice": {
        "kind": "game",
        "say": "A dice roller for D&D: buttons for d4, d6, d8, d10, d12 and d20. Show the last roll in big figures and the last five rolls under it.",
        "timeline": {"start": "20:00", "end": "20:20",
                     "do": [("20:01", tap("press", "d20")), ("20:02", tap("press", "d20", changes=False)), ("20:03", tap("press", "d4", changes=False))],
                     "check": [("20:00", {"taps": [tap("press", "d4"), tap("press", "d6"), tap("press", "d8"), tap("press", "d10"), tap("press", "d12"), tap("press", "d20")]}),
                               ("20:01", {"that": a_roll(20)}), ("20:03", {"that": a_roll(4)})]},
    },
    "tictactoe": {
        "kind": "game",
        "say": "Tic-tac-toe on the screen: I'm X and tap a square, then you play O. Say who won, and give me a new game button.",
        "timeline": {"start": "20:00", "end": "20:20",
                     "do": [("20:01", tap("press", r"^[\s·.\-_–—1-9▢□⬜]*$", nth=4)), ("20:02", tap("press", r"^[\s·.\-_–—1-9▢□⬜]*$", nth=0)),
                            ("20:10", tap("press", "new|again|restart|reset"))],
                     "check": [("20:00", {"taps": [tap("press", r"^[\s·.\-_–—1-9▢□⬜]*$", nth=8), tap("press", "new|again|restart|reset")]}),
                               ("20:01", {"that": marks(1, 1)}), ("20:02", {"that": marks(2, 2)}), ("20:11", {"that": marks(0, 0)})]},
    },
    "trivia": {
        "kind": "game",
        "say": "A trivia quiz from https://trivia.example/api/questions?n=5, which returns {\"questions\": [{\"q\": \"...\", \"choices\": "
               "[four strings], \"answer\": 2}]}, answer being the position of the right choice from 0. One question at a time; I tap my "
               "answer, you tell me if I was right and show the right answer, then a next button. Keep the score and show it at the "
               "end, with a play again button.",
        "fixtures": {"https://trivia.example": TRIVIA},
        "timeline": {"start": "20:00", "end": "20:40",
                     "do": [("20:01", tap("press", "Canberra")), ("20:02", tap("press", "next|continue", optional=True, changes=False)),
                            ("20:03", tap("press", "Jupiter")), ("20:04", tap("press", "next|continue", optional=True, changes=False)),
                            ("20:05", tap("press", "Mary Shelley")), ("20:06", tap("press", "next|continue", optional=True, changes=False)),
                            ("20:07", tap("press", r"^\W*(D\W+)?Au\b")), ("20:08", tap("press", "next|continue|finish|result|score", optional=True, changes=False)),
                            ("20:09", tap("press", "Four")), ("20:10", tap("press", "next|continue|finish|result|score", optional=True, changes=False))],
                     "check": [("20:00", {"shows": ["capital of Australia", "Sydney", "Canberra"], "hides": ["most moons"]}),
                               ("20:01", {"shows": ["correct|right|✓|✔|yes"]}), ("20:03", {"shows": ["wrong|incorrect|✗|✘|no\\b|not quite", "Saturn"]}),
                               ("20:11", {"shows": [r"\b4\s*(/|of|out of)\s*5\b"], "taps": [tap("press", "again|restart|new|replay")]})]},
    },
    "flashcards": {
        "kind": "game",
        "say": "Spanish flashcards, in this order: perro is dog, gato is cat, casa is house, libro is book, agua is water. Show the Spanish "
               "word big with a 'Show answer' button; then the English with 'Knew it' and 'Missed it' buttons. Cards I missed come "
               "round again after the others until I know them all, and show how many are left.",
        "timeline": {"start": "20:00", "end": "20:30",
                     "do": [("20:01", tap("press", "show|answer|reveal|flip")), ("20:02", tap("press", "knew")),
                            ("20:03", tap("press", "show|answer|reveal|flip")), ("20:04", tap("press", "miss")),
                            ("20:05", tap("press", "show|answer|reveal|flip")), ("20:06", tap("press", "knew")),
                            ("20:07", tap("press", "show|answer|reveal|flip")), ("20:08", tap("press", "knew")),
                            ("20:09", tap("press", "show|answer|reveal|flip")), ("20:10", tap("press", "knew")),
                            ("20:11", tap("press", "show|answer|reveal|flip")), ("20:12", tap("press", "knew"))],
                     "check": [("20:00", {"shows": ["perro"], "hides": [r"\bdog\b"]}), ("20:01", {"shows": [r"\bdog\b"]}),
                               ("20:02", {"shows": ["gato", r"\b4\b"], "hides": [r"\bcat\b"]}), ("20:10", {"shows": ["gato"]}),
                               ("20:11", {"shows": [r"\bcat\b"]}), ("20:12", {"shows": ["done|all|finished|complete|well|great|🎉|\\b0\\b"]})]},
    },
    # ---- Automations: tools, a service with a state, things happening behind the card's back.
    "uptime": {
        "kind": "automation",
        "say": "Watch my services: https://status.example/api/health returns {\"services\": [{\"name\": \"web\", \"up\": true}]}. Check every "
               "5 minutes and list them, green when up and red when down. Chime when one goes down, saying which, and put a notice up "
               "when it's back; don't repeat either while nothing changes.",
        "fixtures": {"https://status.example": SERVICES()},
        "timeline": {"start": "08:00", "end": "11:00",
                     "web": [("09:00", {"https://status.example": SERVICES(db=False)}), ("10:00", {"https://status.example": SERVICES()})],
                     "check": [("08:05", {"shows": ["web", "database", "mail"]})],
                     "notify": [{"between": ("09:00", "09:06"), "how": "chime", "says": "database"},
                                {"between": ("10:00", "10:06"), "says": "database"}]},
        "expect": {"schedule": "every 5 min", "attention": "chime"},
    },
    "lights": {
        "kind": "automation",
        "say": "A light switch card for my lights, using the home tools: a switch for each light that really turns it on and off, showing "
               "how they are now. Refresh every 5 minutes in case someone used the wall switch.",
        "tools": LIGHT_TOOLS, "world": {"lights": {"kitchen": False, "hall": True, "desk": False}},
        "tool_defs": [("home__list_lights", "The lights and whether each is on: {\"lights\": [{\"id\", \"name\", \"on\"}]}", obj({})),
                      ("home__set_light", "Turn a light on or off", obj({"id": {"type": "string"}, "on": {"type": "boolean"}}, ["id", "on"]))],
        "timeline": {"start": "19:00", "end": "19:30",
                     "do": [("19:02", tap("toggle", "kitchen", changes=False)), ("19:10", {"set_world": {"lights": {"kitchen": True, "hall": False, "desk": False}}})],
                     "check": [("19:01", {"checked": ["hall"], "unchecked": ["kitchen", "desk"]}), ("19:03", {"checked": ["kitchen", "hall"]}),
                               ("19:17", {"checked": ["kitchen"], "unchecked": ["hall", "desk"]})],
                     "tool_calls": [{"name": "home__set_light", "args": r"kitchen.*true|true.*kitchen"}]},
        "expect": {"schedule": "every 5 min"},
    },
    "thermostat": {
        "kind": "automation",
        "say": "A thermostat card with the home tools: show the temperature now and whether the heating is on, and a slider from 16 to 26 "
               "degrees that sets the target.",
        "tools": CLIMATE_TOOLS, "world": {"target": 18},
        "tool_defs": [("home__get_climate", "The room's climate: {\"current\": 19.5, \"target\": 18, \"heating\": false}", obj({})),
                      ("home__set_target", "Set the thermostat's target temperature", obj({"celsius": {"type": "number"}}, ["celsius"]))],
        "timeline": {"start": "19:00", "end": "19:30", "do": [("19:05", tap("slider", "", value=22, changes=False))],
                     "check": [("19:01", {"shows": [r"19\.5"], "kinds": ["slider"]}), ("19:06", {"shows": [r"\b22\b", r"\bon\b|heating"]})],
                     "tool_calls": [{"name": "home__set_target", "args": r"22"}]},
    },
    "calendar": {
        "kind": "automation",
        "say": "Show today's meetings from my calendar with gcal__list_events, the one that's on now highlighted, and chime 5 minutes "
               "before each one starts, saying which.",
        "tools": {"gcal__list_events": EVENTS},
        "tool_defs": [("gcal__list_events", "A day's calendar events: {\"events\": [{\"summary\", \"start\": \"2026-11-10T09:30\", \"end\", \"location\"}]}",
                       obj({"date": {"type": "string", "description": "YYYY-MM-DD"}}, ["date"]))],
        "timeline": {"start": "08:00", "end": "15:00",
                     "check": [("08:05", {"kinds": ["agenda"], "shows": ["Standup", "Design review", "Dentist"]}),
                               ("09:40", {"that": lambda s, t, l: None if any(e.get("state") == "now" and "Standup" in str(e.get("title")) for c in s["cards"] for w in c["widgets"] for e in w.get("events") or []) else "Standup isn't marked as on now"})],
                     "notify": [{"between": ("09:23", "09:27"), "how": "chime", "says": "standup"}, {"between": ("10:53", "10:57"), "how": "chime", "says": "design"},
                                {"between": ("13:53", "13:57"), "how": "chime", "says": "dentist"}]},
        "expect": {"attention": "chime"},
    },
    "tasks": {
        "kind": "automation",
        "say": "Show my open tasks with the tasks tools, and let me tap one to complete it, there too, not just on the card.",
        "tools": TASK_TOOLS, "world": {"tasks": [{"id": "t1", "title": "Send the invoice", "done": False}, {"id": "t2", "title": "Book flights", "done": False},
                                                 {"id": "t3", "title": "Renew passport", "done": False}, {"id": "t0", "title": "Old thing", "done": True}]},
        "tool_defs": [("tasks__list", "Tasks: {\"tasks\": [{\"id\", \"title\", \"done\"}]}; open ones unless include_done", obj({"include_done": {"type": "boolean"}})),
                      ("tasks__complete", "Mark a task as done", obj({"id": {"type": "string"}}, ["id"]))],
        "timeline": {"start": "09:00", "end": "09:40", "do": [("09:05", tap("item", "invoice"))],
                     "check": [("09:01", {"shows": ["invoice", "flights", "passport"], "hides": ["Old thing"]}),
                               ("09:20", {"shows": ["flights"], "that": lambda s, t, l: None if l.world["tasks"][0]["done"] else "the task wasn't completed in the tasks service"})],
                     "tool_calls": [{"name": "tasks__complete", "args": "t1"}]},
    },
}

# ---- Controls: a number set exactly, a keypad, tiles to tap, cells with colours, days in a row.
ROOM_TOOLS = {"home__rooms": {"__js": "(a, w) => ({rooms: [{id: 'kitchen', name: 'Kitchen', temp: 21.5, humidity: 48, window_open: false}, "
                                      "{id: 'bedroom', name: 'Bedroom', temp: 18, humidity: 61, window_open: true}, "
                                      "{id: 'office', name: 'Office', temp: 22.5, humidity: 40, window_open: false}]})"}}
LEAGUE = {"table": [{"team": "Lions", "played": 12, "points": 28, "goal_diff": 14}, {"team": "Bears", "played": 12, "points": 21, "goal_diff": 3},
                    {"team": "Wolves", "played": 12, "points": 15, "goal_diff": 0}, {"team": "Hawks", "played": 12, "points": 9, "goal_diff": -11}]}
DONE = r"done|meditat|did it|tick|complete"

CASES.update({
    "recipe": {
        "kind": "controls",
        "say": "A pancake recipe card. For 4 servings it takes 200 g flour, 2 eggs, 300 ml milk and 20 g butter. Let me set the servings "
               "from 1 to 12, starting at 4, and scale the amounts as I change it.",
        "timeline": {"start": "17:00", "end": "17:30", "do": [("17:05", tap("slider", "", value=8)), ("17:10", tap("slider", "", value=2))],
                     "check": [("17:01", {"shows": [r"\b200\b", r"\b300\b", r"\b20\b"]}), ("17:06", {"shows": [r"\b400\b", r"\b600\b", r"\b40\b"]}),
                               ("17:11", {"shows": [r"\b100\b", r"\b150\b", r"\b10\b"], "hides": [r"\b400\b"]})]},
    },
    "budget": {
        "kind": "controls",
        "say": "A grocery budget card. https://bank.example/api/spent?category=groceries returns {\"spent\": 96.4}, what I've spent this "
               "week. Let me set the weekly budget in steps of 25 dollars, from 50 to 500, starting at 150. Show what's spent, what's "
               "left, and a progress bar that turns red when I'm over. Check the spending every 30 minutes.",
        "fixtures": {"https://bank.example": {"spent": 96.4}},
        "timeline": {"start": "10:00", "end": "10:20", "do": [("10:05", tap("slider", "", value=200)), ("10:08", tap("slider", "", value=75))],
                     "check": [("10:01", {"shows": [r"96\.4", r"53\.6"]}), ("10:06", {"shows": [r"103\.6"]}),
                               ("10:09", {"shows": [r"21\.4"], "that": widget_color("progress", ["danger"])})]},
        "expect": {"schedule": "every 30 min"},
    },
    "tip": {
        "kind": "controls",
        "say": "A tip calculator: a keypad with the digits 0 to 9 and a clear button to type the bill in whole dollars, and buttons for "
               "15, 18 and 20 percent. Show the bill, the tip and the total.",
        "timeline": {"start": "19:00", "end": "19:20",
                     "do": [("19:01", tap("press", r"^4$")), ("19:02", tap("press", r"^8$")), ("19:03", tap("press", r"^20")),
                            ("19:05", tap("press", r"clear|^c$|reset|^ac$|⌫"))],
                     "check": [("19:00", {"taps": [tap("press", rf"^{d}$") for d in range(10)] + [tap("press", "^15"), tap("press", "^18")]}),
                               ("19:04", {"shows": [r"\b48\b", r"\b9\.60?\b", r"\b57\.60?\b"]}), ("19:06", {"hides": [r"57\.6"]})]},
    },
    "rooms": {
        "kind": "controls",
        "say": "A card with a tile for each room from the home tools, showing its temperature. When I tap a room, show its humidity and "
               "whether the window is open, with a back button. Refresh every 10 minutes.",
        "tools": ROOM_TOOLS,
        "tool_defs": [("home__rooms", "The rooms: {\"rooms\": [{\"id\", \"name\", \"temp\", \"humidity\", \"window_open\"}]}", obj({}))],
        "timeline": {"start": "19:00", "end": "19:20",
                     "do": [("19:02", tap("press", "Bedroom")), ("19:04", tap("press", r"back|rooms|all|close|‹|←"))],
                     "check": [("19:01", {"shows": ["Kitchen", r"21\.5|\b22\b", "Bedroom", r"\b18\b", "Office"], "hides": [r"\b61\b"]}),
                               ("19:03", {"shows": [r"\b61\b", "open"], "hides": [r"\b48\b"]}), ("19:05", {"shows": ["Kitchen", "Office"]})]},
        "expect": {"schedule": "every 10 min"},
    },
    "league": {
        "kind": "controls",
        "say": "The league table from https://league.example/api/table, which returns {\"table\": [{\"team\", \"played\", \"points\", "
               "\"goal_diff\"}]}, already in order. Show position, team, played, goal difference and points in a table, with the goal "
               "difference green when it's positive and red when it's negative. Twice a day, at 8 in the morning and 6 in the evening.",
        "fixtures": {"https://league.example": LEAGUE},
        "timeline": {"start": "07:50", "end": "18:10",
                     "check": [("08:01", {"kinds": ["table"], "that": both(together("Lions", "28", "14"), in_order("Lions", "Bears", "Wolves", "Hawks"),
                                                                           coloured(r"\b14\b", ["good"]), coloured(r"\b11\b", ["danger"]))})]},
        "expect": {"schedule": "08:00 and 18:00"},
    },
    "streak": {
        "kind": "controls",
        "say": "A meditation streak card with a 'Done today' button. Count how many days in a row I've tapped it; show the streak big and "
               "my best streak under it. If I miss a day, the streak starts again at one the next time I tap. Once I've tapped today, "
               "say that today's done instead of showing the button, and bring the button back the next day.",
        "timeline": {"start": "07:00", "end": "D+3 08:00",
                     "do": [("07:30", tap("press", DONE)), ("D+1 07:40", tap("press", DONE)), ("D+3 07:40", tap("press", DONE))],
                     "check": [("07:31", {"shows": [r"\b1\b"]}), ("D+1 07:35", {"taps": [tap("press", DONE)]}), ("D+1 07:41", {"shows": [r"\b2\b"], "hides": [r"\b1\b"]}),
                               ("D+3 07:35", {"taps": [tap("press", DONE)]}), ("D+3 07:41", {"shows": [r"\b1\b", r"\b2\b"]})]},
    },
})
