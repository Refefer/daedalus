#!/usr/bin/env python3
"""Runs the check evals against an OpenAI-compatible endpoint, with the prompts the firmware uses.

    LLM_BASE_URL=http://host:port/v1 LLM_MODEL=name python3 tools/evals/run.py [file.jsonl ...]

Reads firmware/local.env for LLM_BASE_URL, LLM_MODEL, LLM_API_KEY, LLM_HEADERS, LLM_EXTRA_PARAMS and
LLM_CHECK_PARAMS when they aren't in the environment. As on the device, the check fields merge in last
(whatever makes the model answer quickly); nothing model-specific is sent otherwise. CHECKER_MODEL overrides the model, to try a smaller checker.
"""
import glob, json, os, subprocess, sys, time, urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
env = {}
local = os.path.join(ROOT, "firmware", "local.env")
if os.path.exists(local):
    for line in open(local):
        if "=" in line and not line.startswith("#"):
            k, v = line.strip().split("=", 1)
            env[k] = v
get = lambda k: os.environ.get(k) or env.get(k)
base, model = get("LLM_BASE_URL"), get("CHECKER_MODEL") or get("LLM_MODEL")
if not base or not model:
    sys.exit("set LLM_BASE_URL and LLM_MODEL (or put them in firmware/local.env)")
extra = json.loads(get("LLM_EXTRA_PARAMS") or "{}")
check_params = json.loads(get("LLM_CHECK_PARAMS") or "{}")

def merge(body, fields):
    """Objects merge into objects at any depth; anything else replaces (voice_core::chat::merge)."""
    for key, value in fields.items():
        if isinstance(value, dict) and isinstance(body.get(key), dict):
            merge(body[key], value)
        else:
            body[key] = value
    return body
extra_headers = json.loads(get("LLM_HEADERS") or "{}")

files = sys.argv[1:] or sorted(glob.glob(os.path.join(os.path.dirname(__file__), "*.jsonl")))
total_bad = total = 0
for path in files:
    cases = subprocess.run(
        ["cargo", "run", "-q", "-p", "voice-core", "--example", "check_prompts"],
        stdin=open(path), capture_output=True, text=True, check=True, cwd=ROOT,
    ).stdout.splitlines()
    bad, times = 0, []
    for raw in cases:
        case = json.loads(raw)
        body = {"model": model, "messages": [{"role": "user", "content": case["prompt"]}], "max_tokens": 4096,
                "temperature": 0}  # as the device: room for a model that reasons first
        merge(merge(body, extra), check_params)
        headers = {"Content-Type": "application/json"}
        if get("LLM_API_KEY"):
            headers["Authorization"] = "Bearer " + get("LLM_API_KEY")
        headers.update(extra_headers)  # as the device: these replace its own
        req = urllib.request.Request(base.rstrip("/") + "/chat/completions", json.dumps(body).encode(), headers)
        t = time.time()
        answer = json.load(urllib.request.urlopen(req, timeout=60))["choices"][0]["message"]["content"] or ""
        times.append(time.time() - t)
        word = answer.strip().strip("*.!").lower().split()[0] if answer.strip() else ""
        ok = word.startswith(case["expect"])
        bad += not ok
        if not ok:
            print(f"  WRONG {os.path.basename(path)}:{case['line']} expected {case['expect']}, got {answer!r}")
    times.sort()
    print(f"{os.path.basename(path)}: {len(cases) - bad}/{len(cases)} right, median {times[len(times) // 2] * 1000:.0f} ms")
    total_bad += bad
    total += len(cases)
print(f"all: {total - total_bad}/{total} right")
