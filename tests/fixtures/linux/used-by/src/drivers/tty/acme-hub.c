// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>
#include "acme-hub.h"

static struct platform_driver acme_hub = {
	.driver = { .of_match_table = acme_hub_match },
};
