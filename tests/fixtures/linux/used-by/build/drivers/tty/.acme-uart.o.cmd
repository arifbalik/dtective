savedcmd_drivers/tty/acme-uart.o := cc -c -o drivers/tty/acme-uart.o ../src/drivers/tty/acme-uart.c

source_drivers/tty/acme-uart.o := ../src/drivers/tty/acme-uart.c

deps_drivers/tty/acme-uart.o := \
  include/linux/of.h \

drivers/tty/acme-uart.o: $(deps_drivers/tty/acme-uart.o)

$(deps_drivers/tty/acme-uart.o):
