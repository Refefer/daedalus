// Extra C APIs for esp-idf-sys bindgen: audio codecs (esp_codec_dev) and the speech front end
// (esp-sr: AFE with AEC, VAD and WakeNet).
#include "esp_codec_dev.h"
#include "esp_codec_dev_defaults.h"
#include "esp_afe_sr_iface.h"
#include "esp_afe_sr_models.h"
#include "esp_afe_config.h"
#include "model_path.h"
#include "esp_wn_iface.h"
#include "esp_wn_models.h"
#include "esp_vadn_models.h"
#include "w7c_shim.h"
#include "driver/usb_serial_jtag.h"
#include "driver/usb_serial_jtag_vfs.h"
