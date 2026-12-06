MANIFEST := server/Cargo.toml
BIN      := odoo_ls_server_enhance

# Extra arguments for the server, e.g. make run ARGS="--parse --community-path /path/to/odoo"
ARGS ?=

# VS Code extension (separate repo, cloned next to this one)
EXT_DIR ?= ../odoo-vscode
EXT_OS   := $(shell uname -s | tr A-Z a-z)
EXT_ARCH := $(if $(filter arm64 aarch64,$(shell uname -m)),arm64,x64)
EXT_TARGET ?= $(EXT_OS)-$(EXT_ARCH)

.PHONY: help build build-debug run run-debug test clippy \
        ext-install ext-build ext-package ext-install-vsix

help:
	@echo "make build            release build  -> server/target/release/$(BIN)"
	@echo "make build-debug      debug build    -> server/target/debug/$(BIN)"
	@echo "make run              run release binary (ARGS=...)"
	@echo "make run-debug        run debug binary (ARGS=...)"
	@echo "make test             cargo test"
	@echo "make clippy           cargo clippy --all-targets"
	@echo "make ext-install      npm install in $(EXT_DIR)"
	@echo "make ext-build        bundle the extension client (esbuild)"
	@echo "make ext-package      release server + .vsix for $(EXT_TARGET) -> $(EXT_DIR)/*.vsix"
	@echo "make ext-install-vsix install the packaged .vsix into VS Code"

build:
	cargo build --release --manifest-path $(MANIFEST) --bin $(BIN)

build-debug:
	cargo build --manifest-path $(MANIFEST) --bin $(BIN)

run:
	cargo run --release --manifest-path $(MANIFEST) --bin $(BIN) -- $(ARGS)

run-debug:
	cargo run --manifest-path $(MANIFEST) --bin $(BIN) -- $(ARGS)

test:
	cargo test --manifest-path $(MANIFEST)

clippy:
	cargo clippy --manifest-path $(MANIFEST) --all-targets

ext-install:
	cd $(EXT_DIR) && npm install

ext-build:
	cd $(EXT_DIR) && npm run esbuild

# Same layout as noxfile.py: binary, typeshed, stubs and changelog sit in the extension root while vsce runs.
ext-package: build
	@echo "[2/4] Copying server, typeshed, stubs and changelog into $(EXT_DIR)"
	cp server/target/release/$(BIN) $(EXT_DIR)/$(BIN)
	rsync -a --delete server/typeshed/ $(EXT_DIR)/typeshed/
	rsync -a --delete server/additional_stubs/ $(EXT_DIR)/additional_stubs/
	cp changelog.md $(EXT_DIR)/changelog.md
	@echo "[3/4] Packaging .vsix for $(EXT_TARGET) (vsce is silent for a while, ~5400 typeshed files)"
	cd $(EXT_DIR) && npx --yes @vscode/vsce package --target $(EXT_TARGET); \
		status=$$?; \
		echo "[4/4] Cleaning up temporary files (vsce exit status: $$status)"; \
		rm -rf $(BIN) typeshed additional_stubs changelog.md; \
		exit $$status

ext-install-vsix:
	code --install-extension "$$(ls -t $(EXT_DIR)/*.vsix | head -1)" --force
