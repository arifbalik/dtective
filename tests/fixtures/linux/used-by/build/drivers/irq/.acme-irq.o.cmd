savedcmd_drivers/irq/acme-irq.o := cc -c -o drivers/irq/acme-irq.o ../src/drivers/irq/acme-irq.c

source_drivers/irq/acme-irq.o := ../src/drivers/irq/acme-irq.c

deps_drivers/irq/acme-irq.o := \
  include/linux/of.h \

drivers/irq/acme-irq.o: $(deps_drivers/irq/acme-irq.o)

$(deps_drivers/irq/acme-irq.o):
