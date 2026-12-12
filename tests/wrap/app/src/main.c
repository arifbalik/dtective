/* SPDX-License-Identifier: Apache-2.0 */
/* One devicetree mistake per CASE, for stm32u083c_dk. tests/wrap/run.sh builds each. */
#if defined(CASE_no_devicetree_h)
/* Nothing included: the devicetree macros are unknown names. */
#elif defined(CASE_no_device_h)
/* devicetree.h without device.h: DEVICE_DT_GET is unknown. */
#include <zephyr/devicetree.h>
#else
#include <zephyr/device.h>
#include <zephyr/devicetree.h>
#include <zephyr/drivers/gpio.h>
#endif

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
#elif defined(CASE_prop_dashes)
/* A property name written as in DTS: in C, current-speed is current_speed. */
#define USE() DT_PROP(DT_NODELABEL(usart2), current-speed)
#elif defined(CASE_label_case)
/* Labels are case sensitive: the label is usart2. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_NODELABEL(Usart2)))
#elif defined(CASE_label_macro)
/* USART2 is a C macro of ST's HAL, so it expands before DT_NODELABEL reads it. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_NODELABEL(USART2)))
#elif defined(CASE_path_at)
/* A unit address written as in DTS: in C, serial@40004400 is serial_40004400. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_PATH(soc, serial@40004400)))
#elif defined(CASE_bad_path)
/* No node at /soc/serial@40004000. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_PATH(soc, serial_40004000)))
#elif defined(CASE_no_child)
/* /leds has no child led_9. */
#define USE() DT_REG_ADDR(DT_CHILD(DT_NODELABEL(leds), led_9))
#elif defined(CASE_no_reg)
/* /leds has no reg. */
#define USE() DT_REG_ADDR(DT_NODELABEL(leds))
#elif defined(CASE_no_irq)
/* dac1 has no interrupts. */
#define USE() DT_IRQN(DT_NODELABEL(dac1))
#elif defined(CASE_idx_range)
/* led0's gpios has one entry, so index 2 does not exist. */
static const struct gpio_dt_spec led = GPIO_DT_SPEC_GET_BY_IDX(DT_ALIAS(led0), gpios, 2);
#define USE() gpio_is_ready_dt(&led)
#elif defined(CASE_no_pinctrl_state)
/* dac1 has the pinctrl state default only. */
#define USE() DT_REG_ADDR(DT_PINCTRL_BY_NAME(DT_NODELABEL(dac1), sleep, 0))
#elif defined(CASE_inst_no_compat) || defined(CASE_inst_disabled) || defined(CASE_inst_range)
/* The mistake is in src/inst.c: a DT_DRV_COMPAT in main.c would make it a driver for every case. */
int inst_use(void);
#define USE() inst_use()
#elif defined(CASE_get_one_none)
/* No okay node has the compatible st,stm32-dacx. */
#define USE() device_is_ready(DEVICE_DT_GET_ONE(st_stm32_dacx))
#elif defined(CASE_alias_disabled)
/* cases/alias_disabled.overlay points the alias myspi at the disabled spi1. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_ALIAS(myspi)))
#elif defined(CASE_no_binding)
/* cases/no_binding.overlay adds a node whose compatible has no binding and no driver. */
#define USE() device_is_ready(DEVICE_DT_GET(DT_NODELABEL(widget)))
#elif defined(CASE_no_devicetree_h)
#define USE() DT_PROP(DT_NODELABEL(usart2), current_speed)
#elif defined(CASE_no_device_h)
#define USE() (DEVICE_DT_GET(DT_NODELABEL(usart2)) != 0)
#elif defined(CASE_cpp_disabled) || defined(CASE_cpp_no_devicetree_h)
/* The mistake is in src/cases.cpp. */
int cpp_use(void);
#define USE() cpp_use()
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
