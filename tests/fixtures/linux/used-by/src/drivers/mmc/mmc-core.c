// SPDX-License-Identifier: Apache-2.0
#include <linux/amba/bus.h>

#define ACME_AMBA_ID(pid) { .id = pid, .mask = 0x000fffff }

static const struct amba_id acme_mmc_ids[] = {
	{
		.id	= 0x00041180,
		.mask	= 0xff0fffff,
	},
	{
		.id	= 0x00341181,
		.mask	= 0xf0ffffff,
	},
	{ .id = 0x00041181, .mask = 0x000fffff },
	ACME_AMBA_ID(0x000bb956),
	{ 0, 0 },
};
MODULE_DEVICE_TABLE(amba, acme_mmc_ids);

static bool legacy(struct device_node *np)
{
	return of_device_is_compatible(np, "acme,mmc-legacy");
}
