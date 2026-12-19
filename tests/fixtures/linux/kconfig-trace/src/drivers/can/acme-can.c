// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_can_match[] = {
	{ .compatible = "acme,can" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_can_match);
