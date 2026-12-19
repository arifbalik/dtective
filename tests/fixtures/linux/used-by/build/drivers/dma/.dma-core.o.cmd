savedcmd_drivers/dma/dma-core.o := cc -c -o drivers/dma/dma-core.o ../src/drivers/dma/dma-core.c

source_drivers/dma/dma-core.o := ../src/drivers/dma/dma-core.c

deps_drivers/dma/dma-core.o := \
  include/linux/of.h \

drivers/dma/dma-core.o: $(deps_drivers/dma/dma-core.o)

$(deps_drivers/dma/dma-core.o):
