savedcmd_drivers/dma/dma-extra.o := cc -c -o drivers/dma/dma-extra.o ../src/drivers/dma/dma-extra.c

source_drivers/dma/dma-extra.o := ../src/drivers/dma/dma-extra.c

deps_drivers/dma/dma-extra.o := \
  include/linux/of.h \

drivers/dma/dma-extra.o: $(deps_drivers/dma/dma-extra.o)

$(deps_drivers/dma/dma-extra.o):
