// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_dma_match[] = {
	{ .compatible = "acme,dma", .data = NULL },
	{}
};
MODULE_DEVICE_TABLE(of, acme_dma_match);
