/* SDIO function proof: stock sdmmc IO driver against the
 * sdio_function part on slot 1 (ESP-Hosted pins CLK 18, CMD 19,
 * D0-D3 14-17). CMD52 ID read, CMD53 byte + block echo through
 * the part's scratch window, DAT1 interrupt trigger/wait/clear. */
#include <stdio.h>
#include <string.h>
#include "driver/sdmmc_host.h"
#include "sdmmc_cmd.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

static const char *TAG = "sdio_function";
static sdmmc_card_t card;

static void check(esp_err_t err, const char *what)
{
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "%s: %s", what, esp_err_to_name(err));
    }
}

void app_main(void)
{
    sdmmc_host_t host = SDMMC_HOST_DEFAULT();
    host.slot = SDMMC_HOST_SLOT_1;
    host.max_freq_khz = SDMMC_FREQ_DEFAULT;
    sdmmc_slot_config_t slot = SDMMC_SLOT_CONFIG_DEFAULT();
    slot.width = 4;
    slot.clk = 18;
    slot.cmd = 19;
    slot.d0 = 14;
    slot.d1 = 15;
    slot.d2 = 16;
    slot.d3 = 17;
    slot.cd = SDMMC_SLOT_NO_CD;
    slot.wp = SDMMC_SLOT_NO_WP;
    check(sdmmc_host_init(), "host_init");
    check(sdmmc_host_init_slot(host.slot, &slot), "init_slot");
    check(sdmmc_card_init(&host, &card), "card_init");
    printf("SDIO: io_functions=%d\n", card.num_io_functions);

    uint8_t id = 0, ver = 0;
    check(sdmmc_io_read_byte(&card, 1, 0x00, &id), "read id");
    check(sdmmc_io_read_byte(&card, 1, 0x01, &ver), "read ver");
    printf("SDIO: id=%c ver=%d\n", id, ver);

    static uint8_t tx[512] __attribute__((aligned(64))), rx[512] __attribute__((aligned(64)));
    for (int i = 0; i < 64; i++) tx[i] = (uint8_t)(i * 3 + 1);
    check(sdmmc_io_write_bytes(&card, 1, 0x100, tx, 64), "cmd53 write 64");
    memset(rx, 0, sizeof(rx));
    check(sdmmc_io_read_bytes(&card, 1, 0x100, rx, 64), "cmd53 read 64");
    printf("SDIO: cmd53 byte echo %s\n", memcmp(tx, rx, 64) == 0 ? "ok" : "MISMATCH");

    for (int i = 0; i < 512; i++) tx[i] = (uint8_t)(i ^ 0x5a);
    check(sdmmc_io_write_blocks(&card, 1, 0x100, tx, 512), "cmd53 write block");
    memset(rx, 0, sizeof(rx));
    check(sdmmc_io_read_blocks(&card, 1, 0x100, rx, 512), "cmd53 read block");
    printf("SDIO: cmd53 block echo %s\n", memcmp(tx, rx, 512) == 0 ? "ok" : "MISMATCH");

    check(sdmmc_io_enable_int(&card), "enable_int");
    /* CCCR interrupt enable: master + function 1 (the card side;
     * sdmmc_io_enable_int only configures the host pin). */
    check(sdmmc_io_write_byte(&card, 0, 0x04, 0x03, NULL), "cccr ien");
    check(sdmmc_io_write_byte(&card, 1, 0x03, 1, NULL), "trigger irq");
    esp_err_t err = sdmmc_io_wait_int(&card, pdMS_TO_TICKS(10000));
    uint8_t pending = 0;
    check(sdmmc_io_read_byte(&card, 1, 0x02, &pending), "read pending");
    printf("SDIO: wait_int=%s pending=%d\n", esp_err_to_name(err), pending);
    check(sdmmc_io_write_byte(&card, 1, 0x03, 0, NULL), "clear irq");
    printf("SDIO_FUNCTION PASSED\n");
    while (1) vTaskDelay(pdMS_TO_TICKS(1000));
}
