// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_stale_match[] = {
	{ .compatible = "acme,stale" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_stale_match);
