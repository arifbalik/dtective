// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id odd_match[] = {
	{ .compatible = "acme,odd" },
	{}
};
MODULE_DEVICE_TABLE(of, odd_match);
