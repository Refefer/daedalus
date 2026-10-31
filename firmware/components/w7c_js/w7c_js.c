#include "w7c_js.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "esp_heap_caps.h"
#include "esp_timer.h"
#include "quickjs.h"

struct w7c_js {
    JSRuntime *rt;
    JSContext *ctx;
    w7c_js_host host;
    void *host_ctx;
    // When the running script must stop (0: not running).
    int64_t deadline_us;
    bool timed_out;
};

// ---- PSRAM allocation (internal RAM is scarce, and QuickJS makes many small blocks) ----

static void *ps_malloc(void *opaque, size_t size) {
    (void)opaque;
    return heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
}

static void *ps_calloc(void *opaque, size_t count, size_t size) {
    (void)opaque;
    return heap_caps_calloc(count, size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
}

static void ps_free(void *opaque, void *ptr) {
    (void)opaque;
    heap_caps_free(ptr);
}

static void *ps_realloc(void *opaque, void *ptr, size_t size) {
    (void)opaque;
    return heap_caps_realloc(ptr, size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
}

static size_t ps_usable_size(const void *ptr) {
    return ptr ? heap_caps_get_allocated_size((void *)ptr) : 0;
}

static const JSMallocFunctions PSRAM_MALLOC = {
    .js_calloc = ps_calloc,
    .js_malloc = ps_malloc,
    .js_free = ps_free,
    .js_realloc = ps_realloc,
    .js_malloc_usable_size = ps_usable_size,
};

// ---- helpers ----

static char *copy(const char *s) {
    size_t n = strlen(s);
    char *out = malloc(n + 1);
    if (out) memcpy(out, s, n + 1);
    return out;
}

static int interrupt(JSRuntime *rt, void *opaque) {
    (void)rt;
    w7c_js *js = opaque;
    if (js->deadline_us && esp_timer_get_time() > js->deadline_us) {
        js->timed_out = true;
        return 1;
    }
    return 0;
}

// The pending exception as a message: "Error: what\n    at render (<program>:12:5)".
static char *exception_text(w7c_js *js) {
    JSValue exception = JS_GetException(js->ctx);
    if (js->timed_out) {
        JS_FreeValue(js->ctx, exception);
        return copy("the program ran out of time (an endless loop?)");
    }
    if (JS_IsNull(exception) || JS_IsUndefined(exception)) {
        // QuickJS throws null when an allocation fails.
        return copy("the program ran out of memory");
    }
    const char *text = JS_ToCString(js->ctx, exception);
    char *out = NULL;
    bool error = JS_IsObject(exception);
    JSValue stack = error ? JS_GetPropertyStr(js->ctx, exception, "stack") : JS_UNDEFINED;
    const char *trace = JS_IsString(stack) ? JS_ToCString(js->ctx, stack) : NULL;
    if (trace && !trace[0]) {
        JS_FreeCString(js->ctx, trace);
        trace = NULL;
    }
    // A syntax error has no stack, but says where.
    char where[48] = "";
    if (!trace && error) {
        JSValue line = JS_GetPropertyStr(js->ctx, exception, "lineNumber");
        JSValue column = JS_GetPropertyStr(js->ctx, exception, "columnNumber");
        int32_t l = 0, c = 0;
        if (JS_IsNumber(line) && JS_ToInt32(js->ctx, &l, line) == 0 && l > 0) {
            if (JS_IsNumber(column)) JS_ToInt32(js->ctx, &c, column);
            snprintf(where, sizeof where, " (line %d, column %d)", (int)l, (int)c);
        }
        JS_FreeValue(js->ctx, line);
        JS_FreeValue(js->ctx, column);
    }
    size_t n = (text ? strlen(text) : 7) + strlen(where) + (trace ? strlen(trace) + 1 : 0) + 1;
    out = malloc(n);
    if (out) snprintf(out, n, "%s%s%s%s", text ? text : "unknown", where, trace ? "\n" : "", trace ? trace : "");
    if (trace) JS_FreeCString(js->ctx, trace);
    if (text) JS_FreeCString(js->ctx, text);
    JS_FreeValue(js->ctx, stack);
    JS_FreeValue(js->ctx, exception);
    return out ? out : copy("out of memory");
}

// `__host(name, args)`: the device's functions, JSON in and out.
static JSValue host_call(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    w7c_js *js = JS_GetContextOpaque(ctx);
    if (argc < 1) return JS_ThrowTypeError(ctx, "__host needs a name");
    const char *name = JS_ToCString(ctx, argv[0]);
    if (!name) return JS_EXCEPTION;
    JSValue args = JS_JSONStringify(ctx, argc > 1 ? argv[1] : JS_UNDEFINED, JS_UNDEFINED, JS_UNDEFINED);
    if (JS_IsException(args)) {
        JS_FreeCString(ctx, name);
        return JS_EXCEPTION;
    }
    const char *args_text = JS_IsUndefined(args) ? NULL : JS_ToCString(ctx, args);
    char *error = NULL;
    int64_t started = esp_timer_get_time();
    char *answer = js->host(js->host_ctx, name, args_text ? args_text : "null", &error);
    // Waiting for the network doesn't use up the script's time.
    if (js->deadline_us) js->deadline_us += esp_timer_get_time() - started;
    if (args_text) JS_FreeCString(ctx, args_text);
    JS_FreeValue(ctx, args);
    JS_FreeCString(ctx, name);
    if (!answer) {
        JSValue thrown = JS_ThrowPlainError(ctx, "%s", error ? error : "the device call failed");
        free(error);
        return thrown;
    }
    JSValue value = JS_ParseJSON(ctx, answer, strlen(answer), "<device>");
    free(answer);
    return value;
}

// ---- interface ----

w7c_js *w7c_js_new(size_t memory_limit, size_t stack_limit, w7c_js_host host, void *host_ctx) {
    w7c_js *js = calloc(1, sizeof *js);
    if (!js) return NULL;
    js->host = host;
    js->host_ctx = host_ctx;
    js->rt = JS_NewRuntime2(&PSRAM_MALLOC, NULL);
    if (!js->rt) goto fail;
    JS_SetMemoryLimit(js->rt, memory_limit);
    JS_SetMaxStackSize(js->rt, stack_limit);
    JS_SetInterruptHandler(js->rt, interrupt, js);
    js->ctx = JS_NewContext(js->rt);
    if (!js->ctx) goto fail;
    JS_SetContextOpaque(js->ctx, js);
    JSValue global = JS_GetGlobalObject(js->ctx);
    JS_SetPropertyStr(js->ctx, global, "__host", JS_NewCFunction(js->ctx, host_call, "__host", 2));
    JS_FreeValue(js->ctx, global);
    return js;
fail:
    w7c_js_free(js);
    return NULL;
}

void w7c_js_free(w7c_js *js) {
    if (!js) return;
    if (js->ctx) JS_FreeContext(js->ctx);
    if (js->rt) JS_FreeRuntime(js->rt);
    free(js);
}

int w7c_js_eval(w7c_js *js, const char *source, size_t source_len, const char *filename, uint32_t budget_ms, char **error) {
    *error = NULL;
    JS_UpdateStackTop(js->rt);
    js->timed_out = false;
    js->deadline_us = esp_timer_get_time() + (int64_t)budget_ms * 1000;
    char *program = malloc(source_len + 1);
    if (!program) {
        js->deadline_us = 0;
        *error = copy("out of memory");
        return -1;
    }
    memcpy(program, source, source_len);
    program[source_len] = 0;
    JSValue evaluated = JS_Eval(js->ctx, program, source_len, filename, JS_EVAL_TYPE_GLOBAL);
    free(program);
    int status = 0;
    if (JS_IsException(evaluated)) {
        *error = exception_text(js);
        status = -1;
    }
    JS_FreeValue(js->ctx, evaluated);
    js->deadline_us = 0;
    return status;
}

int w7c_js_run(w7c_js *js, const char *source, size_t source_len, const char *function, const char *args_json,
               uint32_t budget_ms, char **result, char **error) {
    *result = NULL;
    *error = NULL;
    JSContext *ctx = js->ctx;
    JS_UpdateStackTop(js->rt);
    js->timed_out = false;
    js->deadline_us = esp_timer_get_time() + (int64_t)budget_ms * 1000;
    int status = -1;
    JSValue global = JS_GetGlobalObject(ctx);
    JSValue fn = JS_UNDEFINED, args = JS_UNDEFINED, out = JS_UNDEFINED, json = JS_UNDEFINED;
    JSValue *argv = NULL;
    int64_t argc = 0;

    // The source must end in NUL for QuickJS's parser.
    char *program = malloc(source_len + 1);
    if (!program) {
        *error = copy("out of memory");
        goto done;
    }
    memcpy(program, source, source_len);
    program[source_len] = 0;
    JSValue evaluated = JS_Eval(ctx, program, source_len, "<program>", JS_EVAL_TYPE_GLOBAL);
    free(program);
    if (JS_IsException(evaluated)) {
        *error = exception_text(js);
        goto done;
    }
    JS_FreeValue(ctx, evaluated);

    fn = JS_GetPropertyStr(ctx, global, function);
    if (!JS_IsFunction(ctx, fn)) {
        size_t n = strlen(function) + 64;
        *error = malloc(n);
        if (*error) snprintf(*error, n, "the program has no function %s()", function);
        goto done;
    }
    args = JS_ParseJSON(ctx, args_json, strlen(args_json), "<arguments>");
    if (JS_IsException(args) || !JS_IsArray(args) || JS_GetLength(ctx, args, &argc) < 0 || argc > 8) {
        *error = copy("the arguments must be a JSON array of at most 8 values");
        goto done;
    }
    argv = calloc(argc ? argc : 1, sizeof(JSValue));
    if (!argv) {
        argc = 0;
        *error = copy("out of memory");
        goto done;
    }
    for (int64_t i = 0; i < argc; i++) argv[i] = JS_GetPropertyUint32(ctx, args, (uint32_t)i);
    out = JS_Call(ctx, fn, global, (int)argc, (JSValueConst *)argv);
    if (JS_IsException(out)) {
        *error = exception_text(js);
        goto done;
    }
    if (JS_IsPromise(out)) {
        *error = copy("the function must return its result, not a promise (don't make it async)");
        goto done;
    }
    json = JS_JSONStringify(ctx, out, JS_UNDEFINED, JS_UNDEFINED);
    if (JS_IsException(json)) {
        *error = exception_text(js);
        goto done;
    }
    const char *text = JS_IsUndefined(json) ? NULL : JS_ToCString(ctx, json);
    *result = copy(text ? text : "null");
    if (text) JS_FreeCString(ctx, text);
    status = *result ? 0 : -1;

done:
    for (int64_t i = 0; argv && i < argc; i++) JS_FreeValue(ctx, argv[i]);
    free(argv);
    JS_FreeValue(ctx, json);
    JS_FreeValue(ctx, out);
    JS_FreeValue(ctx, args);
    JS_FreeValue(ctx, fn);
    JS_FreeValue(ctx, global);
    js->deadline_us = 0;
    if (status != 0 && !*error) *error = copy("the program failed");
    return status;
}

size_t w7c_js_memory(w7c_js *js) {
    JSMemoryUsage usage;
    JS_ComputeMemoryUsage(js->rt, &usage);
    return (size_t)usage.malloc_size;
}

void w7c_js_free_string(char *s) {
    free(s);
}
