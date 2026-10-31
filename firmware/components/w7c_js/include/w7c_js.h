// A narrow interface to QuickJS-ng for live programs: values cross as JSON text, the script's
// memory comes from PSRAM with a limit, its stack is limited, and it is stopped once its time
// budget is spent (time inside host calls doesn't count). The script sees the standard
// JavaScript library plus one function, `__host(name, args)`, that calls back into the device.
#pragma once
#include <stddef.h>
#include <stdint.h>

typedef struct w7c_js w7c_js;

// A host call from the script: `name` and its arguments as JSON. Returns a malloc'd JSON answer,
// or NULL with *error set to a malloc'd message (thrown as an Error in the script).
typedef char *(*w7c_js_host)(void *ctx, const char *name, const char *args_json, char **error);

// NULL when out of memory.
w7c_js *w7c_js_new(size_t memory_limit, size_t stack_limit, w7c_js_host host, void *host_ctx);
void w7c_js_free(w7c_js *js);

// Evaluates `source` (named `filename` in errors), e.g. functions every program gets. 0, or -1
// with *error a malloc'd message.
int w7c_js_eval(w7c_js *js, const char *source, size_t source_len, const char *filename, uint32_t budget_ms, char **error);

// Runs `source` as a script, then calls the global function `function` with the arguments in
// `args_json` (a JSON array), giving up after `budget_ms` of script time. Returns 0 with
// *result a malloc'd JSON text of the return value ("null" for undefined), or -1 with *error a
// malloc'd message (with the line where the script failed, when known). The script's globals
// stay for the next run.
int w7c_js_run(w7c_js *js, const char *source, size_t source_len, const char *function, const char *args_json,
               uint32_t budget_ms, char **result, char **error);

// Memory the script's runtime holds now (bytes).
size_t w7c_js_memory(w7c_js *js);

void w7c_js_free_string(char *s);
