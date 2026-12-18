// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_wifi_match[] = {
	{ .compatible = "acme,wifi" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_wifi_match);
