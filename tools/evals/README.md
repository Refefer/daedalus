# Check evals

Cases for the quick checks in `voice_core::checks` (`addressed`, `injection`, `supported`,
`purpose`, `leak`), one JSONL file each. `run.py` builds each prompt with the firmware's own code
(`cargo run -p voice-core --example check_prompts`) and asks the endpoint, as the device does:
thinking off, temperature 0, three tokens.

```sh
python3 tools/evals/run.py                         # every file, model from firmware/local.env
CHECKER_MODEL=small-model python3 tools/evals/run.py tools/evals/injection.jsonl
```

A case's `expect` is the right answer to the check's question (`yes` or `no`), not whether the
guarded work goes on. When a test round on the device turns up a check that answered wrong, add
the case to its file.
