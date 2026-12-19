// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id acme_uart_match[] = {
	{ .compatible = "acme,uart-v1" },
	{ .compatible = "acme,uart" },
	{}
};
MODULE_DEVICE_TABLE(of, acme_uart_match);

static const struct of_device_id acme_quirks[] = {
	{ .compatible = "acme,dma" },
	{}
};

OF_EARLYCON_DECLARE(acme, "acme,uart", acme_early_setup);
