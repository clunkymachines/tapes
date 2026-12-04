CARGO ?= cargo
TAPES_COMMANDS := init models devices doctor benchmark record status stop transcribe recover sessions help
ifeq ($(firstword $(MAKECMDGOALS)),run)
RUN_COMMAND := $(filter $(TAPES_COMMANDS),$(word 2,$(MAKECMDGOALS)))
ifneq ($(and $(RUN_COMMAND),$(word 3,$(MAKECMDGOALS))),)
$(error Pass command options and values as ARGS, for example make run init ARGS='--offline')
endif
endif
ARGS ?= $(if $(RUN_COMMAND),,--help)

-include .build/config.mk

CLI_TARGET_DIR := $(or $(CARGO_TARGET_DIR),target)
WORKER_TARGET_DIR := $(or $(CARGO_TARGET_DIR),spikes/inference/target)
TAPES := $(CLI_TARGET_DIR)/release/tapes
WORKER := $(WORKER_TARGET_DIR)/release/spike-inference

.PHONY: build run package

build:
	$(CLI_BUILD_ENV) $(CARGO) build --locked --release --target-dir "$(CLI_TARGET_DIR)" --bin tapes
	$(CARGO) build --locked --release --target-dir "$(WORKER_TARGET_DIR)" --manifest-path spikes/inference/Cargo.toml

package: build
	bash scripts/package-linux.sh "$(TAPES)" "$(WORKER)" dist

run:
	@if [ ! -x "$(TAPES)" ] || [ ! -x "$(WORKER)" ]; then $(MAKE) --no-print-directory build >&2; fi
	@TAPES_INFERENCE_WORKER="$${TAPES_INFERENCE_WORKER:-$(WORKER)}" exec "$(TAPES)" $(RUN_COMMAND) $(ARGS)

ifneq ($(RUN_COMMAND),)
.PHONY: $(RUN_COMMAND)
$(RUN_COMMAND): run
	@:
endif
