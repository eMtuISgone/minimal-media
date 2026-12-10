PREFIX ?= $(HOME)/.local
DESTDIR ?=
CARGO ?= cargo

APP_ID := app.minimalmedia.viewer
BIN_NAME := mm
BIN_SRC := target/release/$(BIN_NAME)
ICON_SRC := data/$(APP_ID).svg
DESKTOP_SRC := data/$(APP_ID).desktop

BIN_DEST := $(DESTDIR)$(PREFIX)/bin/$(BIN_NAME)
ICON_DEST := $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps/$(APP_ID).svg
DESKTOP_DEST := $(DESTDIR)$(PREFIX)/share/applications/$(APP_ID).desktop

.PHONY: all build install uninstall set-default check clean

all: build

build:
	$(CARGO) build --release

install: build
	install -Dm755 "$(BIN_SRC)" "$(BIN_DEST)"
	install -Dm644 "$(ICON_SRC)" "$(ICON_DEST)"
	install -Dm644 "$(DESKTOP_SRC)" "$(DESKTOP_DEST)"
	@if [ -z "$(DESTDIR)" ]; then \
		command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$(PREFIX)/share/applications" 2>/dev/null || true; \
		command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f "$(PREFIX)/share/icons/hicolor" 2>/dev/null || true; \
	fi

uninstall:
	rm -f "$(BIN_DEST)" "$(ICON_DEST)" "$(DESKTOP_DEST)"
	@if [ -z "$(DESTDIR)" ]; then \
		command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$(PREFIX)/share/applications" 2>/dev/null || true; \
		command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f "$(PREFIX)/share/icons/hicolor" 2>/dev/null || true; \
	fi

set-default:
	bash scripts/install.sh --no-build --set-default --prefix "$(PREFIX)"

check:
	$(CARGO) fmt --check
	$(CARGO) check --all-targets
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) test
	$(CARGO) check --no-default-features
	$(CARGO) check --no-default-features --features image-edit

clean:
	$(CARGO) clean
