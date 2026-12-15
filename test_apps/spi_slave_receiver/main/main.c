/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

/* An SPI slave receiver: the stock spi_slave driver on SPI2, clocked
 * by a host MCU (the spi_master part). MOSI 11, SCLK 12, MISO 13,
 * CS 10, handshake 14 (raised when a transaction is loaded).
 *
 * Two 32-byte CPU-buffer transactions, then the bus is freed and
 * re-initialised with DMA for two more, then DMA transactions
 * repeat. Each prints what arrived and its trans_len. */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "driver/gpio.h"
#include "driver/spi_slave.h"
#include "esp_err.h"

#define GPIO_MOSI 11
#define GPIO_SCLK 12
#define GPIO_MISO 13
#define GPIO_CS 10
#define GPIO_HANDSHAKE 14
#define LEN 32

static void post_setup_cb(spi_slave_transaction_t *trans)
{
    (void)trans;
    gpio_set_level(GPIO_HANDSHAKE, 1);
}

static void post_trans_cb(spi_slave_transaction_t *trans)
{
    (void)trans;
    gpio_set_level(GPIO_HANDSHAKE, 0);
}

static void run_phase(spi_dma_chan_t dma, const char *name, int count, int *n)
{
    spi_bus_config_t buscfg = {
        .mosi_io_num = GPIO_MOSI,
        .miso_io_num = GPIO_MISO,
        .sclk_io_num = GPIO_SCLK,
        .quadwp_io_num = -1,
        .quadhd_io_num = -1,
        .max_transfer_sz = 128,
    };
    spi_slave_interface_config_t slvcfg = {
        .mode = 0,
        .spics_io_num = GPIO_CS,
        .queue_size = 3,
        .post_setup_cb = post_setup_cb,
        .post_trans_cb = post_trans_cb,
    };
    ESP_ERROR_CHECK(spi_slave_initialize(SPI2_HOST, &buscfg, &slvcfg, dma));
    char *sendbuf = spi_bus_dma_memory_alloc(SPI2_HOST, LEN + 1, 0);
    char *recvbuf = spi_bus_dma_memory_alloc(SPI2_HOST, LEN + 1, 0);
    for (int i = 0; i < count; i++) {
        memset(recvbuf, 0, LEN + 1);
        snprintf(sendbuf, LEN + 1, "Slave reply number %04d........", *n);
        spi_slave_transaction_t t = {
            .length = LEN * 8,
            .tx_buffer = sendbuf,
            .rx_buffer = recvbuf,
            .flags = SPI_SLAVE_TRANS_DMA_BUFFER_ALIGN_AUTO,
        };
        ESP_ERROR_CHECK(spi_slave_transmit(SPI2_HOST, &t, portMAX_DELAY));
        printf("SPI_SLAVE: %s n=%d trans_len=%d received=\"%s\"\n",
               name, *n, (int)t.trans_len, recvbuf);
        (*n)++;
        if (*n == 4) printf("SPI_SLAVE: done\n");
    }
    if (count >= 0 && dma == SPI_DMA_DISABLED) {
        ESP_ERROR_CHECK(spi_slave_free(SPI2_HOST));
    }
}

void app_main(void)
{
    gpio_config_t io_conf = {
        .intr_type = GPIO_INTR_DISABLE,
        .mode = GPIO_MODE_OUTPUT,
        .pin_bit_mask = BIT64(GPIO_HANDSHAKE),
    };
    gpio_config(&io_conf);
    gpio_set_level(GPIO_HANDSHAKE, 0);
    int n = 0;
    run_phase(SPI_DMA_DISABLED, "cpu", 2, &n);
    run_phase(SPI_DMA_CH_AUTO, "dma", 1000000, &n);
}
