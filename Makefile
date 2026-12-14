.PHONY: verify fmt-check clippy test wasm

verify: fmt-check clippy test wasm

fmt-check:
	cargo fmt --all -- --check

clippy:
	cargo clippy --all-targets --locked -- -D warnings

test:
	cargo test --all --locked

# tax-core must stay free of I/O: it builds for the browser target.
wasm:
	cargo build -p tax-core -p tax-wasm --target wasm32-unknown-unknown --locked
