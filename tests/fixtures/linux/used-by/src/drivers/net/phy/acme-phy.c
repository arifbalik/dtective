// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_phy_match[] = {
	{ .compatible = "acme,phy" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_phy_match);
