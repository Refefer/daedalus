#include "w7c_shim.h"

#include "esp_wifi.h"

esp_err_t w7c_wifi_init(void)
{
    wifi_init_config_t config = WIFI_INIT_CONFIG_DEFAULT();
    // Settings stay in RAM: the network thread never writes flash (its stack is in PSRAM).
    config.nvs_enable = 0;
    return esp_wifi_init(&config);
}

#include <stdio.h>
#include <string.h>

#include "esp_random.h"
#include "mbedtls/ctr_drbg.h"
#include "mbedtls/ecp.h"
#include "mbedtls/entropy.h"
#include "mbedtls/pk.h"
#include "mbedtls/sha256.h"
#include "mbedtls/x509_crt.h"

int w7c_make_cert(const char *host, char *cert_pem, size_t cert_cap, char *key_pem, size_t key_cap)
{
    mbedtls_entropy_context entropy;
    mbedtls_ctr_drbg_context drbg;
    mbedtls_pk_context key;
    mbedtls_x509write_cert crt;
    mbedtls_entropy_init(&entropy);
    mbedtls_ctr_drbg_init(&drbg);
    mbedtls_pk_init(&key);
    mbedtls_x509write_crt_init(&crt);

    char name[96];
    uint8_t serial[16];
    esp_fill_random(serial, sizeof serial);
    serial[0] &= 0x7f; // a positive integer
    snprintf(name, sizeof name, "CN=%s,O=W7C device", host);
    mbedtls_x509_san_list san = {
        .node = { .type = MBEDTLS_X509_SAN_DNS_NAME,
                  .san.unstructured_name = { .p = (unsigned char *)host, .len = strlen(host) } },
        .next = NULL,
    };

    int rc;
    if ((rc = mbedtls_ctr_drbg_seed(&drbg, mbedtls_entropy_func, &entropy, (const unsigned char *)"w7c-cert", 8)) ||
        (rc = mbedtls_pk_setup(&key, mbedtls_pk_info_from_type(MBEDTLS_PK_ECKEY))) ||
        (rc = mbedtls_ecp_gen_key(MBEDTLS_ECP_DP_SECP256R1, mbedtls_pk_ec(key), mbedtls_ctr_drbg_random, &drbg)) ||
        (rc = mbedtls_pk_write_key_pem(&key, (unsigned char *)key_pem, key_cap))) {
        goto done;
    }
    mbedtls_x509write_crt_set_version(&crt, MBEDTLS_X509_CRT_VERSION_3);
    mbedtls_x509write_crt_set_md_alg(&crt, MBEDTLS_MD_SHA256);
    mbedtls_x509write_crt_set_subject_key(&crt, &key);
    mbedtls_x509write_crt_set_issuer_key(&crt, &key);
    if ((rc = mbedtls_x509write_crt_set_serial_raw(&crt, serial, sizeof serial)) ||
        (rc = mbedtls_x509write_crt_set_validity(&crt, "20260101000000", "20460101000000")) ||
        (rc = mbedtls_x509write_crt_set_subject_name(&crt, name)) ||
        (rc = mbedtls_x509write_crt_set_issuer_name(&crt, name)) ||
        (rc = mbedtls_x509write_crt_set_basic_constraints(&crt, 0, -1)) ||
        (rc = mbedtls_x509write_crt_set_subject_alternative_name(&crt, &san)) ||
        (rc = mbedtls_x509write_crt_pem(&crt, (unsigned char *)cert_pem, cert_cap, mbedtls_ctr_drbg_random, &drbg))) {
        goto done;
    }
done:
    mbedtls_x509write_crt_free(&crt);
    mbedtls_pk_free(&key);
    mbedtls_ctr_drbg_free(&drbg);
    mbedtls_entropy_free(&entropy);
    return rc;
}

int w7c_cert_fingerprint(const char *cert_pem, uint8_t out[32])
{
    mbedtls_x509_crt crt;
    mbedtls_x509_crt_init(&crt);
    int rc = mbedtls_x509_crt_parse(&crt, (const unsigned char *)cert_pem, strlen(cert_pem) + 1);
    if (rc == 0) {
        rc = mbedtls_sha256(crt.raw.p, crt.raw.len, out, 0);
    }
    mbedtls_x509_crt_free(&crt);
    return rc;
}
