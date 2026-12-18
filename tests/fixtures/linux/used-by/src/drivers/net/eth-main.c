// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_eth_match[] = {
	{ .compatible = "acme,eth" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_eth_match);
