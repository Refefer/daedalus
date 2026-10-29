#include "w7c_shim.h"

#include "esp_wifi.h"

esp_err_t w7c_wifi_init(void)
{
    wifi_init_config_t config = WIFI_INIT_CONFIG_DEFAULT();
    // Settings stay in RAM: the network thread never writes flash (its stack is in PSRAM).
    config.nvs_enable = 0;
    return esp_wifi_init(&config);
}
