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
