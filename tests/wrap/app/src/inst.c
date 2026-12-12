/* SPDX-License-Identifier: Apache-2.0 */
/* The DT_INST cases, apart from main.c: a file that defines DT_DRV_COMPAT is taken for a driver. */
#include <zephyr/device.h>
#include <zephyr/devicetree.h>

#if defined(CASE_inst_no_compat)
/* DT_INST APIs need DT_DRV_COMPAT. */
#define USE() device_is_ready(DEVICE_DT_INST_GET(0))
#elif defined(CASE_inst_disabled)
/* The only st,stm32-watchdog node, iwdg, is disabled. */
#define DT_DRV_COMPAT st_stm32_watchdog
#define USE() device_is_ready(DEVICE_DT_INST_GET(0))
#elif defined(CASE_inst_range)
/* dac1 is the only st,stm32-dac node: instance 1 does not exist. */
#define DT_DRV_COMPAT st_stm32_dac
#define USE() device_is_ready(DEVICE_DT_INST_GET(1))
#endif

int inst_use(void)
{
	return USE();
}
