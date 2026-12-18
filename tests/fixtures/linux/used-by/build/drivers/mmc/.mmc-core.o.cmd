savedcmd_drivers/mmc/mmc-core.o := cc -c -o drivers/mmc/mmc-core.o ../src/drivers/mmc/mmc-core.c

source_drivers/mmc/mmc-core.o := ../src/drivers/mmc/mmc-core.c

deps_drivers/mmc/mmc-core.o := \
  include/linux/of.h \

drivers/mmc/mmc-core.o: $(deps_drivers/mmc/mmc-core.o)

$(deps_drivers/mmc/mmc-core.o):
