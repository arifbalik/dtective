// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_qca_match[] = {
	{ .compatible = "acme,wifi-qca" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_qca_match);
