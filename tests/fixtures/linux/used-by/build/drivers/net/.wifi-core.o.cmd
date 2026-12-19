savedcmd_drivers/net/wifi-core.o := cc -c -o drivers/net/wifi-core.o ../src/drivers/net/wifi-core.c

source_drivers/net/wifi-core.o := ../src/drivers/net/wifi-core.c

deps_drivers/net/wifi-core.o := \
  include/linux/of.h \
