// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

static const struct of_device_id __maybe_unused acme_spi_match[] = {
	{ .compatible = "acme,spi" },
	{}
};
static struct platform_driver acme_spi = {
	.driver = { .of_match_table = of_match_ptr(acme_spi_match) },
};
