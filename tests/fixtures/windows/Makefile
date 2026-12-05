# Programmes Windows de test d'Osmose (compilation croisée MinGW-w64).
#
#   make                  -> hello32.exe hello64.exe hello-gui32.exe hello-gui64.exe crash64.exe
#                            setup32.exe setup64.exe probe32.exe probe64.exe
#   make check WINE=wine  -> exécute les deux programmes console avec Wine et
#                            vérifie les marqueurs écrits (osmose-ok-32 / osmose-ok-64)
#
# Paquets (Debian/Ubuntu) : gcc-mingw-w64-i686 gcc-mingw-w64-x86-64

CC32 ?= i686-w64-mingw32-gcc
CC64 ?= x86_64-w64-mingw32-gcc
WINDRES32 ?= i686-w64-mingw32-windres
WINDRES64 ?= x86_64-w64-mingw32-windres
CFLAGS ?= -O2 -Wall -Wextra
# Liaison statique : aucune DLL MinGW (libgcc, winpthread) à fournir à Wine.
LDFLAGS ?= -static -static-libgcc -s
WINE ?= wine
OUT ?= $(CURDIR)/out
# Chemin Windows de $(OUT) (lecteur Z: = racine Unix dans Wine).
WINOUT = Z:$(subst /,\,$(OUT))

all: hello32.exe hello64.exe hello-gui32.exe hello-gui64.exe crash64.exe setup32.exe setup64.exe \
	probe32.exe probe64.exe

hello32.exe: hello.c
	$(CC32) $(CFLAGS) -o $@ $< $(LDFLAGS)

hello64.exe: hello.c
	$(CC64) $(CFLAGS) -o $@ $< $(LDFLAGS)

hello-gui32.exe: hello_gui.c
	$(CC32) $(CFLAGS) -mwindows -o $@ $< $(LDFLAGS)

hello-gui64.exe: hello_gui.c
	$(CC64) $(CFLAGS) -mwindows -o $@ $< $(LDFLAGS)

# Plante volontairement (détection de plantage d'osmose-winrun).
crash64.exe: crash.c
	$(CC64) $(CFLAGS) -o $@ $< $(LDFLAGS)

# Sonde du bac à sable d'osmose-winrun (voir probe.c).
probe32.exe: probe.c
	$(CC32) $(CFLAGS) -o $@ $< $(LDFLAGS)

probe64.exe: probe.c
	$(CC64) $(CFLAGS) -o $@ $< $(LDFLAGS)

# Même programme que hello*.exe, avec une ressource de version (ProductName) : nom
# générique d'installeur (tests d'identifiant d'application d'osmose-winrun, PE32 et PE32+).
setup32.exe: hello.c product.rc
	$(WINDRES32) -c 65001 -O coff -o product32.o product.rc
	$(CC32) $(CFLAGS) -o $@ $< product32.o $(LDFLAGS)
	rm -f product32.o

setup64.exe: hello.c product.rc
	$(WINDRES64) -c 65001 -O coff -o product64.o product.rc
	$(CC64) $(CFLAGS) -o $@ $< product64.o $(LDFLAGS)
	rm -f product64.o

check: hello32.exe hello64.exe
	mkdir -p $(OUT)
	rm -f $(OUT)/ok32.txt $(OUT)/ok64.txt
	$(WINE) ./hello64.exe '$(WINOUT)\ok64.txt'
	$(WINE) ./hello32.exe '$(WINOUT)\ok32.txt'
	test "$$(cat $(OUT)/ok64.txt)" = osmose-ok-64
	test "$$(cat $(OUT)/ok32.txt)" = osmose-ok-32
	@echo "Wine : programmes 32 et 64 bits OK"

clean:
	rm -f hello32.exe hello64.exe hello-gui32.exe hello-gui64.exe crash64.exe setup32.exe setup64.exe
	rm -f probe32.exe probe64.exe
	rm -f $(OUT)/ok32.txt $(OUT)/ok64.txt

.PHONY: all check clean
