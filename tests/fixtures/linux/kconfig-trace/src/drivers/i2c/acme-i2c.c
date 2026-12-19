// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_i2c_match[] = {
	{ .compatible = "acme,i2c" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_i2c_match);
