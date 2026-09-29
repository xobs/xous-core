// Default ESP32-S31 esp_phy_init_data_t (128-byte params array).
// Source: esp-idf/components/esp_phy/esp32s31/phy_init_data.c, using the
// default CONFIG_ESP_PHY_MAX_TX_POWER=20 from components/esp_phy/Kconfig.

.section .rodata
.balign 4
.global xous_phy_init_data
.type xous_phy_init_data, @object
xous_phy_init_data:
.byte 0x01, 0x00
.byte 0x50, 0x50, 0x50, 0x50, 0x4c, 0x48
.byte 0x50, 0x50, 0x4c, 0x48, 0x40, 0x3c
.byte 0x3c, 0x3c, 0x4c, 0x4c, 0x48, 0x44
.zero 107
.byte 0x51
.size xous_phy_init_data, 128
