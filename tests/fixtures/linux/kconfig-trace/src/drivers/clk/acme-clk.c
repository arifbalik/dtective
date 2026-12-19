// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_clk_match[] = {
	{ .compatible = "acme,clk" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_clk_match);
