savedcmd_drivers/tty/acme-hub.o := cc -c -o drivers/tty/acme-hub.o ../src/drivers/tty/acme-hub.c

source_drivers/tty/acme-hub.o := ../src/drivers/tty/acme-hub.c

deps_drivers/tty/acme-hub.o := \
  include/linux/of.h \
