// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id simple_match[] = {
	{ .compatible = "simple-bus" },
	{}
};
MODULE_DEVICE_TABLE(of, simple_match);
