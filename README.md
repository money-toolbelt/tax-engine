# tax-engine

A personal tax estimate engine in Rust, built to run in two places: natively
in [tax-collector](https://github.com/money-toolbelt/tax-collector), and in
the browser as WebAssembly in
[tax-portal](https://github.com/money-toolbelt/tax-portal).

| Crate | What it is |
|---|---|
| `tax-core` | Pure computation over the data contract. It has no filesystem, network, process, clock or thread use, so it builds for `wasm32-unknown-unknown`. |
| `tax-wasm` | wasm-bindgen bindings. JSON goes in and the same DTOs come out. |

The tax-law parameters are in `crates/tax-core/params/`, one file per tax
year (`tax-params/v1`). Every value block cites its source and is marked
`confirmed` or `pending`.

Status: being built. Phase 1 of the
[plan](https://github.com/money-toolbelt/tax-portal/blob/main/docs/plan.md)
brings the federal and state estimate here.

## Develop

```sh
make verify    # fmt, clippy, tests, and the wasm32 build
```

Fixtures are invented households. No real figures, documents or captured
provider responses go in this repository.

## License

Copyright (C) 2026 Caleb Piekstra. Licensed under the GNU Affero General
Public License, version 3 only (AGPL-3.0-only); see LICENSE.
