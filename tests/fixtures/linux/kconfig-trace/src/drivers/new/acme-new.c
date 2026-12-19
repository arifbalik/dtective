// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_new_match[] = {
	{ .compatible = "acme,new" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_new_match);
