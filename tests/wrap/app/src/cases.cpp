/* SPDX-License-Identifier: Apache-2.0 */
/* The C++ cases: gcc words its errors differently in C++. */
#if defined(CASE_cpp_no_devicetree_h)
/* Nothing included: the devicetree macros are unknown names. */
extern "C" int cpp_use(void)
{
	return DT_PROP(DT_NODELABEL(usart2), current_speed);
}
#else
#include <zephyr/device.h>
#include <zephyr/devicetree.h>

/* spi1 is disabled in the SoC dtsi. */
extern "C" int cpp_use(void)
{
	return device_is_ready(DEVICE_DT_GET(DT_NODELABEL(spi1)));
}
#endif
