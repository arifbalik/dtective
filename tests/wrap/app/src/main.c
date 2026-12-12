/* SPDX-License-Identifier: Apache-2.0 */
/* One devicetree mistake per CASE, for stm32u083c_dk. tests/wrap/run.sh builds each. */
#include <zephyr/device.h>
#include <zephyr/devicetree.h>
#include <zephyr/drivers/gpio.h>

#if defined(CASE_disabled)
/* spi1 is disabled in the SoC dtsi. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_NODELABEL(spi1)))
#elif defined(CASE_overlay_disabled)
/* i2c1 is okay on the board, cases/overlay_disabled.overlay turns it off. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_NODELABEL(i2c1)))
#elif defined(CASE_no_driver)
/* dac1 is okay, but nothing turns on CONFIG_DAC, so no driver defines its device. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_NODELABEL(dac1)))
#elif defined(CASE_kconfig_off)
/* i2c1 is okay, but cases/kconfig_off.conf sets CONFIG_I2C=n. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_NODELABEL(i2c1)))
#elif defined(CASE_bad_label)
/* No node has the label spi9. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_NODELABEL(spi9)))
#elif defined(CASE_no_alias)
/* The board has no alias led7. */
static const struct gpio_dt_spec led = GPIO_DT_SPEC_GET(DT_ALIAS(led7), gpios);
#define USE() gpio_is_ready_dt(&led)
#elif defined(CASE_no_chosen)
/* /chosen has no zephyr,display. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_CHOSEN(zephyr_display)))
#elif defined(CASE_no_prop)
/* usart2 has no property foo-bar. */
#define USE() DT_PROP(DT_NODELABEL(usart2), foo_bar)
#elif defined(CASE_no_gpios)
/* dac1 has no reset-gpios. */
static const struct gpio_dt_spec rst = GPIO_DT_SPEC_GET(DT_NODELABEL(dac1), reset_gpios);
#define USE() gpio_is_ready_dt(&rst)
#elif defined(CASE_deleted_node)
/* cases/deleted_node.overlay deletes usart4. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_NODELABEL(usart4)))
#elif defined(CASE_not_devicetree)
/* A C error with no devicetree in it: the output stays the compiler's alone. */
#define USE() undeclared_thing
#endif

#ifndef USE
#define USE() 0
#endif

int main(void)
{
	/* Using the device keeps the linker from dropping it, so a missing driver fails the link. */
	return USE();
}
