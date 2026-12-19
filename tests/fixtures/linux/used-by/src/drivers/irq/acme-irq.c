// SPDX-License-Identifier: Apache-2.0
#include <linux/of.h>

IRQCHIP_DECLARE(acme, "acme,irq", acme_irq_init);
CLK_OF_DECLARE_DRIVER(acme_clk, "acme,clk", acme_clk_init);
CPU_METHOD_OF_DECLARE(acme_smp, "acme,smp", &acme_smp_ops);

IRQCHIP_PLATFORM_DRIVER_BEGIN(acme_l2)
IRQCHIP_MATCH("acme,l2-intc", acme_l2_init)
IRQCHIP_PLATFORM_DRIVER_END(acme_l2)

static const struct of_device_id acme_transport_match[] = {
	{ .compatible = "acme,transport" },
	{}
};

DEFINE_ACME_TRANSPORT_DRIVER(acme_transport, acme_transport_driver,
			     acme_transport_match, core);

TIMER_OF_DECLARE(acme_timer, "acme,timer", acme_timer_init);
