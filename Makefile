CARGO ?= cargo
DOCKER ?= docker
E2E_IMAGE ?= noel-e2e
TS_PARITY_IMAGE ?= pi-ts-parity
RUST_CI_IMAGE ?= noel-rust-ci:1.100.1
TS_REFERENCE_REPO ?= https://github.com/earendil-works/pi.git
TS_REFERENCE_REF ?= main
TS_PARITY_TRACKING_REF ?= main
# Chord v2 (docs/chord-v2-port.md), what noel speaks: chord-v2-*.json come
# from upstream at this commit, and `make chord2-interop` runs against it.
CHORD2_REFERENCE_REF ?= 841dc6050b5f0014733ee40436f8ad7cf80c93fe
TS_PARITY_FIXTURES_DIR ?= tests/fixtures/ts-parity
PREFIX ?= $(HOME)/.local
BINDIR ?= $(PREFIX)/bin
SYSTEM_PREFIX ?= /usr/local
SYSTEM_BINDIR ?= $(SYSTEM_PREFIX)/bin
SUDO ?= sudo
INSTALL_BUILD_SCRIPT := scripts/install-build.sh
# The static noel-env daemons remote workspaces upload, installed beside noel.
ENV_DAEMONS_DIR ?= target/env-daemons
ENV_DAEMONS_SCRIPT := scripts/build-env-daemons.sh

RUN_ARGS ?=
DOGFOOD_ARGS ?= --continue --model faux/echo

.PHONY: help build release install install-system run dogfood dogfood-release fmt lint test check check-ci ci e2e e2e-render-inprocess dogfood-long dogfood-real dogfood-real-print test-smoke docker-build docker-e2e parity-check ts-parity-build ts-parity-fixtures chord2-fixtures codemode-fixtures ts-parity-chord ts-parity-env ts-parity-durable ts-parity-pi-env ts-parity-pi-env-ssh ts-parity-update ts-parity-drift ts-parity-agent chord2-interop app app-check ios ios-libs env-interop env-daemon env-daemons noel-static workspace-journey bridge-journey smoke-real smoke-real-openai smoke-real-anthropic smoke-real-gemini smoke-real-mistral smoke-real-openrouter smoke-real-profiles smoke-claude-opus-oauth clean model-catalog-snapshot

help:
	@printf '%s\n' \
		'Targets:' \
		'  build        Build the workspace' \
		'  release      Build the noel CLI release binary' \
		'  env-daemon   Build the noel-env daemon for upload (size-optimized profile)' \
		'  env-daemons  Build static noel-env-linux-x64 and -arm64 into $$(ENV_DAEMONS_DIR)' \
		'  noel-static  Build a static musl noel (x86_64; clang compiles ring'"'"'s C)' \
		'  workspace-journey Run the remote-workspace journey over ssh in a no-network container' \
		'  bridge-journey Run the remote-server journey (client --remote over ssh) in a no-network container' \
		'  install      Install the noel CLI release binary and its daemons to $$(PREFIX)/bin' \
		'  install-system Install the noel CLI release binary and its daemons to /usr/local/bin' \
		'  run          Run the noel CLI; pass RUN_ARGS="..." for CLI args' \
		'  dogfood     Run dev TUI with rebuild/restart watcher' \
		'  fmt          Check Rust formatting' \
		'  lint         Run clippy with warnings denied' \
		'  test         Run all Rust tests' \
		'  check        Run fmt, lint, and test' \
		'  check-ci     Run check with the pinned CI toolchain inside Docker' \
		'  ci           Run check and local tmux e2e' \
		'  e2e          Run tmux TTY e2e' \
		'  dogfood-release Run release-binary tmux dogfood smoke' \
		'  dogfood-long Run long release-binary TTY paint/scroll smoke' \
		'  dogfood-real Run optional real-provider TTY dogfood smoke' \
		'  dogfood-real-print Run optional real-provider print smoke' \
		'  test-smoke   Run local TTY smoke plus manual real-provider smoke' \
		'  smoke-real   Run opt-in generic real-provider print smoke' \
		'  smoke-real-profiles Run opt-in OpenAI/Anthropic/Gemini/Mistral/OpenRouter smokes' \
		'  docker-e2e   Build and run Dockerized tmux TTY e2e' \
		'  parity-check Run committed TS parity checks and drift detection' \
		'  ts-parity-fixtures  Generate TS reference fixtures inside Docker' \
		'  ts-parity-chord     Regenerate only the Chord goldens inside Docker' \
		'  ts-parity-env       Regenerate only the LocalEnv goldens inside Docker' \
		'  ts-parity-durable   Regenerate the Durable SDK goldens from the local pi checkout' \
		'  ts-parity-pi-env    Regenerate only the pi-env daemon goldens inside Docker' \
		'  ts-parity-pi-env-ssh Regenerate only the pi-env SSH deployment goldens inside Docker' \
		'  chord2-interop      Run noel against upstream Chord v2 (Bun, CHORD2_REFERENCE_DIR)' \
		'  app                 Build the desktop app (apps/desktop, GPUI)' \
		'  app-check           Lint the desktop app and smoke-test it against a server' \
		'  ios-libs            Build noel-ffi for iOS and its Swift bindings (any host)' \
		'  ios                 Build the iOS app for the simulator (macOS, Xcode, xcodegen)' \
		'  env-interop         Run upstream pi-env client tests against noel-env serve, and the noel-env client tests against upstream pi-env' \
		'  ts-parity-update    Refresh fixtures from moving TS reference inside Docker' \
		'  model-catalog-snapshot  Re-record the model catalog sources on purpose (pricing moves with the recording, not every build)' \
		'  ts-parity-drift     Check moving TS reference for fixture drift' \
		'  ts-parity-agent     Check drift and optionally dispatch NOEL_PARITY_AGENT_COMMAND' \
		'  smoke-claude-opus-oauth  Run manual Claude Opus OAuth smoke' \
		'  clean        Remove Cargo build output'

build:
	$(CARGO) build --all

release:
	$(CARGO) build --release -p noel-cli

# The daemon is uploaded to remote machines, so its profile trades build time
# for size (profile.env-daemon in Cargo.toml).
env-daemon:
	$(CARGO) build --profile env-daemon -p noel-env-daemon

# What `noel --workspace ssh://…` uploads, named as noel looks for them beside
# itself: static musl noel-env-linux-x64, and noel-env-linux-arm64 when an
# aarch64 linker is there (ENV_DAEMON_ARM64_LINKER; skipped otherwise).
env-daemons:
	CARGO="$(CARGO)" ENV_DAEMONS_DIR="$(ENV_DAEMONS_DIR)" $(ENV_DAEMONS_SCRIPT)

# A static noel for x86-64 Linux: target/x86_64-unknown-linux-musl/release/noel.
# ring's C needs a compiler for musl; clang (NOEL_STATIC_CC) targets it.
NOEL_STATIC_CC ?= clang
noel-static:
	CC_x86_64_unknown_linux_musl="$(NOEL_STATIC_CC)" $(CARGO) build --release -p noel-cli --target x86_64-unknown-linux-musl

# Remote workspaces end to end: noel, sshd and the daemon in one Alpine
# container with no network (scripts/e2e-workspace-ssh.sh). Not part of e2e
# or check: it needs Docker and the musl target.
workspace-journey:
	CARGO="$(CARGO)" DOCKER="$(DOCKER)" MAKE="$(MAKE)" ENV_DAEMONS_DIR="$(ENV_DAEMONS_DIR)" scripts/e2e-workspace-ssh.sh

# A client reaching a server on another machine through `ssh <host> noel
# bridge`, end to end, with sshd and both users in one Alpine container with
# no network (scripts/e2e-bridge-ssh.sh). Needs Docker and the musl target.
bridge-journey:
	CARGO="$(CARGO)" DOCKER="$(DOCKER)" MAKE="$(MAKE)" scripts/e2e-bridge-ssh.sh

install:
	CARGO="$(CARGO)" $(INSTALL_BUILD_SCRIPT)
	CARGO="$(CARGO)" ENV_DAEMONS_DIR="$(ENV_DAEMONS_DIR)" $(ENV_DAEMONS_SCRIPT)
	install -d "$(BINDIR)"
	install -m 0755 target/release/noel "$(BINDIR)/noel"
	install -m 0755 $(ENV_DAEMONS_DIR)/noel-env-* "$(BINDIR)/"
	install -m 0644 crates/noel-cli/src/extension-hosts/noel-bun-host.ts "$(BINDIR)/noel-bun-host.ts"

install-system:
	CARGO="$(CARGO)" $(INSTALL_BUILD_SCRIPT)
	CARGO="$(CARGO)" ENV_DAEMONS_DIR="$(ENV_DAEMONS_DIR)" $(ENV_DAEMONS_SCRIPT)
	$(SUDO) install -d "$(SYSTEM_BINDIR)"
	$(SUDO) install -m 0755 target/release/noel "$(SYSTEM_BINDIR)/noel"
	$(SUDO) install -m 0755 $(ENV_DAEMONS_DIR)/noel-env-* "$(SYSTEM_BINDIR)/"
	$(SUDO) install -m 0644 crates/noel-cli/src/extension-hosts/noel-bun-host.ts "$(SYSTEM_BINDIR)/noel-bun-host.ts"

run:
	$(CARGO) run -p noel-cli -- $(RUN_ARGS)

dogfood:
	CARGO="$(CARGO)" scripts/dogfood-dev.sh $(DOGFOOD_ARGS)

fmt:
	$(CARGO) fmt --all -- --check

lint:
	$(CARGO) clippy --all-targets --all-features -- -D warnings

# NOEL_TEST_ISOLATION: no test may fall back to ~/.noel or refresh models.
test:
	NOEL_TEST_ISOLATION=1 $(CARGO) test --all

check: fmt lint test

check-ci:
	$(DOCKER) build -q -f Dockerfile.ci -t $(RUST_CI_IMAGE) .
	mkdir -p "$(HOME)/.cache/noel-ci-cargo"
	$(DOCKER) run --rm --user "$$(id -u):$$(id -g)" \
		-v "$(CURDIR):/src" -w /src \
		-v "$(HOME)/.cache/noel-ci-cargo:/cargo" -e CARGO_HOME=/cargo -e HOME=/tmp \
		-e CARGO_TARGET_DIR=/src/target/ci \
		$(RUST_CI_IMAGE) make check

ci: check e2e

e2e:
	scripts/e2e-tmux.sh

# One faux script rendered in process (a build of the last commit with the
# in-process TUI) and as a client, compared (docs/client-tui-plan.md).
e2e-render-inprocess:
	cargo build -p noel-cli
	NOEL_INPROCESS_BIN="$$(scripts/build-inprocess-reference.sh)" scripts/e2e-render.sh

dogfood-release: release
	scripts/dogfood-release.sh

dogfood-long: release
	scripts/dogfood-long-tty.sh

dogfood-real: release
	scripts/dogfood-real-tty.sh

dogfood-real-print: smoke-claude-opus-oauth

test-smoke: e2e smoke-real smoke-claude-opus-oauth

docker-build:
	$(DOCKER) build -f Dockerfile.e2e -t $(E2E_IMAGE) .

docker-e2e: docker-build
	$(DOCKER) run --rm $(E2E_IMAGE)

parity-check:
	$(CARGO) test -p noel-parity
	$(CARGO) test -p noel-ai --lib matches_ts
	$(CARGO) test -p noel-ai --lib catalog
	$(CARGO) test -p noel-config --lib model
	$(CARGO) test -p noel-cli --test model_parity
	$(CARGO) test -p noel-core --lib upstream_agent_tool_loop_fixture_documents_model_callable_tools
	$(CARGO) test -p noel-core --lib system_prompt_matches_ts_builder
	$(CARGO) test -p noel-cli --bin noel prompt_and_context_files_match_ts_discovery
	$(CARGO) test -p noel-core --lib tool_parity_tests
	$(CARGO) test -p noel-config --lib _ts
	$(CARGO) test -p noel-core --lib input_expansion_matches_ts_session
	$(CARGO) test -p noel-cli --test rpc_parity get_commands_matches_upstream
	$(CARGO) test -p noel-cli --test rpc_parity golden_
	$(CARGO) test -p noel-chord
	$(CARGO) test -p noel-env
	$(CARGO) test -p noel-env-daemon
	$(MAKE) ts-parity-drift

# Chord v2 fixtures, from a checkout of upstream at CHORD2_REFERENCE_REF
# (CHORD2_REFERENCE_DIR) with node_modules/@earendil-works/pi-schema and
# pi-telemetry linked to its packages: Bun runs its TypeScript sources.
chord2-fixtures:
	bun --conditions=source scripts/ts-parity/chord-v2-contracts-fixture.ts \
		"$(CHORD2_REFERENCE_DIR)" crates/noel-client/contracts/v2 $(TS_PARITY_FIXTURES_DIR)
	bun --conditions=source scripts/ts-parity/chord-v2-messages-fixture.ts \
		"$(CHORD2_REFERENCE_DIR)" $(TS_PARITY_FIXTURES_DIR)

# Codemode's declaration and tool-search goldens, recorded with Bun from a pi
# checkout at the TS reference (CODEMODE_REFERENCE_DIR).
CODEMODE_REFERENCE_DIR ?= ../earendil-works/pi
codemode-fixtures:
	bun scripts/ts-parity/codemode-declarations-fixture.ts "$(CODEMODE_REFERENCE_DIR)" $(TS_PARITY_FIXTURES_DIR)
	bun scripts/ts-parity/tool-search-fixture.ts "$(CODEMODE_REFERENCE_DIR)" $(TS_PARITY_FIXTURES_DIR)

ts-parity-build:
	$(DOCKER) build -f Dockerfile.ts-parity \
		--build-arg TS_REFERENCE_REPO="$(TS_REFERENCE_REPO)" \
		--build-arg TS_REFERENCE_REF="$(TS_REFERENCE_REF)" \
		--build-arg CHORD2_REFERENCE_REF="$(CHORD2_REFERENCE_REF)" \
		-t $(TS_PARITY_IMAGE) .

ts-parity-fixtures: ts-parity-build
	mkdir -p "$(TS_PARITY_FIXTURES_DIR)"
	$(DOCKER) run --rm -v "$(CURDIR)/$(TS_PARITY_FIXTURES_DIR):/fixtures" $(TS_PARITY_IMAGE)

ts-parity-chord: ts-parity-build
	mkdir -p "$(TS_PARITY_FIXTURES_DIR)"
	$(DOCKER) run --rm -v "$(CURDIR)/$(TS_PARITY_FIXTURES_DIR):/fixtures" $(TS_PARITY_IMAGE) \
		sh -c 'npx tsx /ts-parity/chord-delta-fixture.ts /fixtures \
			&& bun --conditions=source /ts-parity/chord-v2-contracts-fixture.ts /chord2-reference /noel-contracts /fixtures \
			&& bun --conditions=source /ts-parity/chord-v2-messages-fixture.ts /chord2-reference /fixtures'

# Durable's env conformance cases against NodeExecutionEnv, from upstream's
# checkout, for noel-env's LocalEnv.
ts-parity-env: ts-parity-build
	mkdir -p "$(TS_PARITY_FIXTURES_DIR)"
	$(DOCKER) run --rm -v "$(CURDIR)/$(TS_PARITY_FIXTURES_DIR):/fixtures" $(TS_PARITY_IMAGE) \
		npx tsx /ts-parity/local-env-fixture.ts /fixtures

# Durable SDK goldens (docs/durable-sdk-2026-11.md): upstream's own
# example scenarios (13-chat, 17-print, 19-inbox, 33-turn-limit), on the
# faux provider, for noel-durable. Runs from the local pi checkout at
# DURABLE_REFERENCE_DIR with Bun (the codemode-fixtures pattern); in the
# fixture image it is /ts-reference.
DURABLE_REFERENCE_DIR ?= ../pi
unexport DURABLE_REFERENCE_DIR
ts-parity-durable:
	mkdir -p "$(TS_PARITY_FIXTURES_DIR)"
	bun --conditions=source scripts/ts-parity/durable-fixture.ts "$(TS_PARITY_FIXTURES_DIR)"

# Upstream pi-env's client driving its own daemon (both from upstream's
# checkout) through a tap, for noel-env serve's goldens. Runs as the caller, so
# the fixture is the caller's.
ts-parity-pi-env: ts-parity-build
	mkdir -p "$(TS_PARITY_FIXTURES_DIR)"
	$(DOCKER) run --rm --user "$$(id -u):$$(id -g)" -e HOME=/tmp \
		-v "$(CURDIR)/$(TS_PARITY_FIXTURES_DIR):/fixtures" $(TS_PARITY_IMAGE) \
		node --conditions=source /ts-parity/pi-env-fixture.ts /fixtures

# Upstream pi-env's SSH deployment (ssh.ts) through a stand-in for ssh
# (fake-ssh.sh), for noel-env's SSH goldens. No network.
ts-parity-pi-env-ssh: ts-parity-build
	mkdir -p "$(TS_PARITY_FIXTURES_DIR)"
	$(DOCKER) run --rm --network none --user "$$(id -u):$$(id -g)" -e HOME=/tmp \
		-v "$(CURDIR)/$(TS_PARITY_FIXTURES_DIR):/fixtures" $(TS_PARITY_IMAGE) \
		node --conditions=source /ts-parity/pi-env-ssh-fixture.ts /fixtures

ts-parity-update:
	$(MAKE) ts-parity-fixtures TS_REFERENCE_REF="$(TS_PARITY_TRACKING_REF)"

# The model catalog's sources (tests/fixtures/ts-parity/model-catalog-sources):
# the eight listings generate-models fetches, recorded so the catalog is a
# function of the reference commit and of the recording's date. Re-record on
# purpose, when the catalog's data should move (a cadence, not every build);
# the recording's date is what a diff in model-catalog.json then means.
# Runs in the image, where the sources are reachable, with the preload off.
MODEL_CATALOG_SOURCES_DIR ?= $(TS_PARITY_FIXTURES_DIR)/model-catalog-sources
model-catalog-snapshot: ts-parity-build
	$(DOCKER) run --rm \
		--user "$(shell id -u):$(shell id -g)" \
		-v "$(CURDIR)/scripts/ts-parity:/ts-parity:ro" \
		-v "$(CURDIR)/tests/fixtures/ts-parity:/fixtures" \
		$(TS_PARITY_IMAGE) \
		node /ts-parity/model-catalog-sources.mjs record /fixtures/model-catalog-sources
	$(DOCKER) run --rm \
		-v "$(CURDIR)/tests/fixtures/ts-parity/model-catalog-sources:/model-catalog-sources:ro" \
		$(TS_PARITY_IMAGE) \
		node /ts-parity/model-catalog-sources.mjs check /model-catalog-sources

# Upstream's client and server hosts (in the ts-parity image) against
# noel-chord's examples, over WebSockets on Unix sockets.
# The desktop app is its own workspace (its GPUI dependencies stay out of
# check); it builds into target/desktop.
app:
	cd apps/desktop && CARGO_TARGET_DIR="$(CURDIR)/target/desktop" $(CARGO) build --release
	@echo "noel-app: target/desktop/release/noel-app (put it beside noel, or on the PATH)"

app-bundle: app
	$(CARGO) build -p noel-cli
	scripts/app-bundle.sh

app-window-smoke: app-bundle
	scripts/app-window-smoke.sh

app-check:
	cd apps/desktop && $(CARGO) fmt -- --check
	cd apps/desktop && CARGO_TARGET_DIR="$(CURDIR)/target/desktop" $(CARGO) clippy -- -D warnings
	CARGO="$(CARGO)" scripts/app-smoke.sh

ios-libs:
	CARGO="$(CARGO)" scripts/ios-build.sh libs

ios:
	CARGO="$(CARGO)" scripts/ios-build.sh app

ios-gpui:
	scripts/ios-gpui-build.sh

chord2-interop:
	CARGO="$(CARGO)" CHORD2_REFERENCE_DIR="$(CHORD2_REFERENCE_DIR)" scripts/chord2-interop.sh

# Upstream pi-env's client tests (in the ts-parity image) against noel-env
# serve, which they start directly; upstream's daemon runs them first. Then
# noel's client tests against upstream's pi-env, after noel-env serve.
env-interop: ts-parity-build
	CARGO="$(CARGO)" DOCKER="$(DOCKER)" TS_PARITY_IMAGE="$(TS_PARITY_IMAGE)" scripts/env-interop.sh

ts-parity-drift:
	scripts/ts-parity-drift.sh

ts-parity-agent:
	scripts/ts-parity-drift.sh

smoke-real:
	CARGO="$(CARGO)" scripts/smoke-real-provider.sh

smoke-real-openai:
	CARGO="$(CARGO)" scripts/smoke-real-provider.sh openai

smoke-real-anthropic:
	CARGO="$(CARGO)" scripts/smoke-real-provider.sh anthropic

smoke-real-gemini:
	CARGO="$(CARGO)" scripts/smoke-real-provider.sh gemini

smoke-real-mistral:
	CARGO="$(CARGO)" scripts/smoke-real-provider.sh mistral

smoke-real-openrouter:
	CARGO="$(CARGO)" scripts/smoke-real-provider.sh openrouter

smoke-real-profiles: smoke-real-openai smoke-real-anthropic smoke-real-gemini smoke-real-mistral smoke-real-openrouter

smoke-claude-opus-oauth:
	CARGO="$(CARGO)" scripts/smoke-claude-opus-oauth.sh

clean:
	$(CARGO) clean
