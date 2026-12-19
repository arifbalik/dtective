// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_alarm_match[] = {
	{ .compatible = "acme,alarm" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_alarm_match);
