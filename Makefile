PREFIX ?= $(HOME)/.local
APP_ID := app.minimalmedia.viewer

.PHONY: build install install-no-build install-no-mime install-system uninstall check preflight

build:
	cargo build --release

install:
	PREFIX="$(PREFIX)" bash scripts/install.sh

install-no-build:
	PREFIX="$(PREFIX)" bash scripts/install.sh --no-build

install-no-mime:
	PREFIX="$(PREFIX)" bash scripts/install.sh --no-mime

install-system:
	sudo bash scripts/install.sh --system --no-build

uninstall:
	PREFIX="$(PREFIX)" bash scripts/install.sh --uninstall

check:
	cargo fmt --all -- --check
	cargo clippy --all-targets -- -D warnings
	cargo test

preflight:
	bash scripts/preflight.sh
