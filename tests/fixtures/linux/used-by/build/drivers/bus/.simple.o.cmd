savedcmd_drivers/bus/simple.o := cc -c -o drivers/bus/simple.o ../src/drivers/bus/simple.c

source_drivers/bus/simple.o := ../src/drivers/bus/simple.c

deps_drivers/bus/simple.o := \
  include/linux/of.h \

drivers/bus/simple.o: $(deps_drivers/bus/simple.o)

$(deps_drivers/bus/simple.o):
