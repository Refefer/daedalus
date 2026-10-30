// Small C helpers for things that only exist as ESP-IDF macros, or are easier in C (mbedTLS).
#pragma once
#include "esp_err.h"

// esp_wifi_init() with WIFI_INIT_CONFIG_DEFAULT() for the ESP-IDF being built, but without NVS.
// esp-idf-svc 0.53 builds this config in Rust and leaves `wifi_task_stack_size` (added in
// ESP-IDF 5.5.x) at 0, so the Wi-Fi task can't be created. Calling this first makes
// esp-idf-svc's own esp_wifi_init() a no-op (it returns early when already initialised).
esp_err_t w7c_wifi_init(void);

#include <stddef.h>
#include <stdint.h>

// A new ECDSA P-256 key and a self-signed certificate for `host` (CN and the only DNS name),
// valid 2026–2046, both PEM with a terminating NUL. Returns 0 or an mbedTLS error code.
int w7c_make_cert(const char *host, char *cert_pem, size_t cert_cap, char *key_pem, size_t key_cap);

// SHA-256 of a PEM certificate's DER encoding. Returns 0 or an mbedTLS error code.
int w7c_cert_fingerprint(const char *cert_pem, uint8_t out[32]);
