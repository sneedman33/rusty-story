PYTHON ?= python3
PROTOC ?= protoc
DLL ?= extracted/VintagestoryLib.dll
OUT ?= docs/protocol

.PHONY: schema check capture validate descriptor clean rust-test rust-build assets

schema:
	$(PYTHON) tools/schema-gen/generate_schema.py \
		--dll $(DLL) \
		--proto $(OUT)/vintage_story_1.22.7.proto \
		--ids $(OUT)/packet-ids.md \
		--json $(OUT)/schema-1.22.7.json

check: rust-test
	$(PYTHON) tools/schema-gen/generate_schema.py \
		--dll $(DLL) \
		--proto $(OUT)/vintage_story_1.22.7.proto \
		--ids $(OUT)/packet-ids.md \
		--json $(OUT)/schema-1.22.7.json \
		--check
	$(PYTHON) tools/probe/validate_capture.py --capture fixtures/1.22.7-handshake
	$(PYTHON) tools/probe/validate_capture.py --capture fixtures/1.22.7-join
	$(PYTHON) tools/probe/validate_capture.py --capture fixtures/1.22.7-playing

descriptor:
	$(PROTOC) --proto_path=$(OUT) \
		--descriptor_set_out=$(OUT)/vintage_story_1.22.7.desc \
		$(OUT)/vintage_story_1.22.7.proto

capture:
	$(PYTHON) tools/probe/capture_handshake.py --port 42420 --out fixtures/1.22.7-handshake

validate:
	$(PYTHON) tools/probe/validate_capture.py --capture fixtures/1.22.7-join

rust-test: assets
	cargo test

rust-build:
	cargo build --release

assets:
	cargo run -p vs-assets --bin vsxtool -- extract \
		--capture fixtures/1.22.7-playing --out data/serverassets.frame

clean:
	find . -name __pycache__ -type d -prune -exec rm -rf {} +
