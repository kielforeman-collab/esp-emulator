/* SDIO slave proof: direct-register HINF/SLCHOST/SLC echo for
 * the sdio_host part. IDF's sdio_slave driver does not support
 * the ESP32-S3 (no SOC_SDIO_SLAVE_SUPPORTED, no
 * hal/esp32s3/sdio_slave_ll.h in IDF v5.5.5), so this runs the
 * register sequence IDF's sdio_slave_hal runs on the supported
 * chips (esp32/esp32c5/esp32c6/esp32c61): IOREADY1,
 * FUNC1_INT_ENA, SLC interrupt enables, descriptor links, and
 * per packet LEN_CONF + INTVEC_TOHOST for DAT1. Bases: IDF
 * v5.5.5 components/soc/esp32s3/register/soc/reg_base.h:19,26,29
 * (HINF 0x6000B000, SLCHOST 0x60015000, SLC 0x60018000).
 * Not built on the dev VM (no Xtensa toolchain); see README.md. */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

static const char *TAG = "sdio_slave";

#define REG(addr) (*(volatile uint32_t *)(addr))
#define HINF_CFG_DATA1   REG(0x6000b004)
#define SLCHOST_FUNC1_INT_ENA REG(0x600150dc)
#define SLC_CONF0        REG(0x60018000)
#define SLC_INT_RAW      REG(0x60018004)
#define SLC_INT_ENA      REG(0x6001800c)
#define SLC_INT_CLR      REG(0x60018010)
#define SLC_RX_LINK      REG(0x6001803c)
#define SLC_RX_LINK_ADDR REG(0x60018040)
#define SLC_TX_LINK      REG(0x60018044)
#define SLC_TX_LINK_ADDR REG(0x60018048)
#define SLC_INTVEC_TOHOST REG(0x6001805c)
#define SLC_TOKEN1       REG(0x60018064)
#define SLC_LEN_CONF     REG(0x600180f4)

#define HINT_NEW_PACKET  (1u << 23)
#define SINT_TX_SUC_EOF  (1u << 19)
#define SINT_RX_DONE     (1u << 22)
#define LINK_START       (1u << 30)
#define TOKEN_WR         (1u << 31)
#define LEN_WR           (1u << 31)
#define RX_AUTO_WRBACK   (1u << 6)

/* One descriptor each way over one packet buffer, as the HAL's
 * link lists carry them: size, length, EOF, owner. */
typedef struct {
    volatile uint32_t word0;
    volatile uint32_t buf;
    volatile uint32_t next;
} desc_t;

static desc_t rx_desc __attribute__((aligned(4)));
static desc_t tx_desc __attribute__((aligned(4)));
static uint8_t packet[512] __attribute__((aligned(4)));

static void load_receive(void)
{
    rx_desc.word0 = sizeof(packet) | (1u << 31); /* size, owner */
    rx_desc.buf = (uint32_t)packet;
    rx_desc.next = 0;
    SLC_TX_LINK_ADDR = (uint32_t)&rx_desc;
    SLC_TX_LINK = LINK_START;
    SLC_TOKEN1 = TOKEN_WR | 1; /* one buffer loaded */
}

void app_main(void)
{
    HINF_CFG_DATA1 |= 1u << 1; /* IOREADY1 */
    SLCHOST_FUNC1_INT_ENA = 0xff | HINT_NEW_PACKET;
    SLC_INT_ENA = SINT_TX_SUC_EOF | SINT_RX_DONE;
    SLC_CONF0 |= RX_AUTO_WRBACK;
    load_receive();
    printf("SDIO_SLAVE: ready\n");

    for (;;) {
        if (!(SLC_INT_RAW & SINT_TX_SUC_EOF)) {
            vTaskDelay(pdMS_TO_TICKS(1));
            continue;
        }
        SLC_INT_CLR = SINT_TX_SUC_EOF;
        uint32_t len = (rx_desc.word0 >> 14) & 0x1fff;
        printf("SDIO_SLAVE: packet len=%u\n", (unsigned)len);
        /* Echo it back: send link, length, to-host interrupt. */
        tx_desc.word0 = sizeof(packet) | (len << 14) | (1u << 30) | (1u << 31);
        tx_desc.buf = (uint32_t)packet;
        tx_desc.next = 0;
        SLC_RX_LINK_ADDR = (uint32_t)&tx_desc;
        SLC_RX_LINK = LINK_START;
        SLC_LEN_CONF = LEN_WR | len;
        SLC_INTVEC_TOHOST = 1;
        printf("SDIO_SLAVE: echo sent len=%u\n", (unsigned)len);
        load_receive();
    }
}
