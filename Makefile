.DEFAULT_GOAL := release
.PHONY: release install

release:
	cargo build --release --locked --target-dir target

install:
	@set -eu; \
	if [ "$$(uname -s)" != Linux ] || [ ! -r /etc/os-release ]; then \
		echo "Promptato installation requires Ubuntu Linux." >&2; exit 1; \
	fi; \
	. /etc/os-release; \
	if [ "$${ID:-}" != ubuntu ]; then \
		echo "Promptato installation requires Ubuntu Linux." >&2; exit 1; \
	fi
	$(MAKE) release
	@set -eu; \
	bin_dir="$$HOME/.local/bin"; \
	app_dir="$${XDG_DATA_HOME:-$$HOME/.local/share}/applications"; \
	install -d "$$bin_dir" "$$app_dir"; \
	binary=$$(mktemp "$$bin_dir/.promptato.XXXXXX"); \
	trap 'rm -f "$$binary" "$${launcher:-}"' EXIT; \
	launcher=$$(mktemp "$$app_dir/.promptato.XXXXXX"); \
	install -m 755 target/release/promptato "$$binary"; \
	desktop_quote() { \
		printf '"%s"' "$$(printf '%s' "$$1" | sed -e 's/\\/\\\\\\\\/g' -e 's/["`$$]/\\\\&/g' -e 's/%/%%/g')"; \
	}; \
	exec_line=$$(desktop_quote "$$bin_dir/promptato"); \
	codex=$$(command -v codex || true); \
	case "$$codex" in /*) exec_line="/usr/bin/env $$(desktop_quote "PROMPTATO_CODEX_BIN=$$codex") $$exec_line";; esac; \
	printf '%s\n' '[Desktop Entry]' 'Type=Application' 'Name=Promptato' \
		"Exec=$$exec_line" 'Icon=applications-development' 'Terminal=false' \
		'Categories=Development;' > "$$launcher"; \
	chmod 644 "$$launcher"; \
	mv -f "$$binary" "$$bin_dir/promptato"; \
	mv -f "$$launcher" "$$app_dir/com.github.jlerche.promptato.desktop"; \
	printf 'Installed Promptato in %s\n' "$$bin_dir/promptato"
