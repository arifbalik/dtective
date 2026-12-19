savedcmd_drivers/net/eth-main.o := cc -c -o drivers/net/eth-main.o ../src/drivers/net/eth-main.c

source_drivers/net/eth-main.o := ../src/drivers/net/eth-main.c

deps_drivers/net/eth-main.o := \
  include/linux/of.h \
