// Small C helpers for things that only exist as ESP-IDF macros.
#pragma once
#include "esp_err.h"

// esp_wifi_init() with WIFI_INIT_CONFIG_DEFAULT() for the ESP-IDF being built, but without NVS.
// esp-idf-svc 0.53 builds this config in Rust and leaves `wifi_task_stack_size` (added in
// ESP-IDF 5.5.x) at 0, so the Wi-Fi task can't be created. Calling this first makes
// esp-idf-svc's own esp_wifi_init() a no-op (it returns early when already initialised).
esp_err_t w7c_wifi_init(void);
