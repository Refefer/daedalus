#!/usr/bin/env python3
"""Writes the final notes on a transcript off the device, with the requests the firmware sends.

    LLM_BASE_URL=http://host:port/v1 LLM_MODEL=name python3 tools/evals/notes.py TRANSCRIPT [YYYY-MM-DD] [--json OUT]

TRANSCRIPT is a session's transcript.txt (download it from the device's web page). Reads
firmware/local.env for LLM_BASE_URL, LLM_MODEL, LLM_API_KEY, LLM_HEADERS and LLM_EXTRA_PARAMS when
they aren't in the environment; LLM_EXTRA_PARAMS (a JSON object) merges into each request as the
model's options do on the device. Prints the notes as an outline, and with --json saves them.
"""
import json, os, subprocess, sys, time, urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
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
extra_headers = json.loads(get("LLM_HEADERS") or "{}")

def merge(body, fields):
    """Objects merge into objects at any depth; anything else replaces (voice_core::chat::merge)."""
    for key, value in fields.items():
        if isinstance(value, dict) and isinstance(body.get(key), dict):
            merge(body[key], value)
        else:
            body[key] = value
    return body

args = sys.argv[1:]
out = None
if "--json" in args:
    i = args.index("--json")
    out = args[i + 1]
    del args[i:i + 2]
if not args:
    sys.exit(__doc__)
example = ["cargo", "run", "-q", "-p", "voice-core", "--example", "notes_prompts", "--"]
requests = subprocess.run(example + ["request"] + [os.path.abspath(a) for a in args[:1]] + args[1:2],
                          capture_output=True, text=True, check=True, cwd=ROOT).stdout.splitlines()
answers = []
for n, raw in enumerate(requests, 1):
    body = merge(json.loads(raw), extra)
    body["model"], body["stream"] = model, False
    headers = {"Content-Type": "application/json"}
    if get("LLM_API_KEY"):
        headers["Authorization"] = "Bearer " + str(get("LLM_API_KEY"))
    headers.update(extra_headers)
    req = urllib.request.Request(base.rstrip("/") + "/chat/completions", json.dumps(body).encode(), headers)
    t = time.time()
    reply = json.load(urllib.request.urlopen(req, timeout=600))
    usage = reply.get("usage") or {}
    print(f"part {n} of {len(requests)}: {time.time() - t:.1f} s, {usage.get('prompt_tokens')} in, "
          f"{usage.get('completion_tokens')} out", file=sys.stderr)
    answers.append(reply["choices"][0]["message"]["content"] or "")
if out:
    json.dump(answers, open(out + ".answers", "w"), indent=1)
parsed = subprocess.run(example + ["parse", os.path.abspath(args[0])], input="".join(json.dumps(a) + "\n" for a in answers),
                        capture_output=True, text=True, cwd=ROOT)
if parsed.returncode != 0:
    sys.exit("the answer didn't parse: " + parsed.stderr.strip().splitlines()[-1])
notes = json.loads(parsed.stdout)
if out:
    json.dump(notes, open(out, "w"), indent=1)

def at(topic):
    ms = topic.get("at_ms")
    return "--:--:--" if ms is None else time.strftime("%H:%M:%S", time.gmtime(ms // 1000))

print("#", notes.get("title"))
print(notes.get("summary"))
for topic in notes["topics"]:
    print(f"\n[{at(topic)}] {topic['title']}")
    for kind in ("points", "decisions"):
        for item in topic.get(kind, []):
            print(f"  {kind[0]} {item}")
    for q in topic.get("questions", []):
        print(f"  ? {q['text']}")
print("\nTo-dos:")
for todo in notes.get("todos", []):
    extra = ", ".join(x for x in (todo.get("owner"), todo.get("due"), todo.get("topic")) if x)
    print(f"  - {todo['text']} ({extra})")
