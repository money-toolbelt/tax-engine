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

## The data contract

tax-core reads the data root's files by their schema names, unchanged from
the predecessor: `estimate-scenario/v1` (the year's scenario),
`tax-facts/v1`, `tax-entities/v1`, `tax-checklist-records/v1`, and the
capture schemas the readers name. The scenario, facts, registry and
checklist readers refuse a file that declares another schema version. The
trades, income and paystub readers name such a file as unreadable (torn)
rather than skip it, so a collector a version ahead never leaves a provider
out unnamed. The rental ledger and positions readers leave such a file out
and record why in the store's notes (`Store::take_notes`), which a
computation takes before and after its reads; a `Store` serves one
computation at a time. The written specification of these formats is
still the predecessor's (`docs/data-contract.md` and `docs/estimation.md`
there) and moves here in a later change. The other-version rule and the
notes are new here and are not in that specification. How the portal
finds the data root on Drive is in tax-portal's `docs/data-root.md`.

One reading differs from the predecessor's. The predecessor's positions
registry read one mortgage servicer's loan as a rental property's. Here a
loan is a rental property's mortgage only when an open entity linked to
its provider names the property (`property`, the key that also groups the
rental's Schedule E worksheet). An open `mortgage-servicer` entity without
one reads as a residence's, and the debt carries a note saying which key
to set. Within `tax-position/v1` reads, a debt row's `interest_treatment`
may be absent, and `interest_treatment_note` is an added field.

The notes (`Store::take_notes`, `interest_treatment_note`) are sentences
for a person to read. Their wording can change; do not match on it. A
structured kind for each is planned.

## Develop

```sh
make verify    # fmt, clippy, tests, and the wasm32 build
```

Fixtures are invented households. No real figures, documents or captured
provider responses go in this repository.

## License

Copyright (C) 2026 Caleb Piekstra. Licensed under the GNU Affero General
Public License, version 3 only (AGPL-3.0-only); see LICENSE.
