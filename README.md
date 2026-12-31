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

Status: phase 1 of the
[plan](https://github.com/money-toolbelt/tax-portal/blob/main/docs/plan.md)
brings the predecessor's estimate here. `estimate` and the filing-status
split run here and produce the predecessor's JSON, key order included,
apart from the fields tax-engine adds to `tax-estimate/v1` (below), on the
households under `crates/tax-core/tests/fixtures/households/`.

Not ported yet, from the predecessor's `estimate`: the record, history and
changes modes, `why`, the income and compare views, the sale comparison,
loss harvesting, the paycheck and forms previews, the dividend true-up, and
the rental projection's replay of the year's stored ledgers (an estimate
with stored rental ledgers reports `rental_projection.status` as
`not_ported` and takes the worksheet as entered). The gift ledger, the
529 education claims and the spending classifier are not ported either.
The predecessor's capture, pull and fill commands stay with the collector.

## The data root

tax-core does no I/O. The data root (the folder of scenario, facts and
capture files the data contract describes) reaches it as a
`drive::DataRoot`: a read-only view with `read`, `list` and
`display_path`. `drive::MemoryRoot` backs it with a map of
data-root-relative path to file contents. The collector can back it with
Drive, and the browser with the files it fetched.

"Today" is never read from a clock. Every entry point takes an `as_of`
date, and the predecessor's "today" is that date.

## tax-wasm

| Function | Returns |
|---|---|
| `estimate(files_json, tax_year, as_of)` | the year's estimate, `tax-estimate/v1`, as `tax estimate --json` printed it |
| `filing_status_split(files_json, tax_year, as_of)` | the joint-against-separate comparison, `tax-filing-status/v1`, as `tax estimate --json --split` printed it |
| `version()` | this build's version |
| `param_years()` | the tax years this build carries parameters for |
| `params(year)` | the year's cited parameter file |
| `rules()` | the rules catalog, `params/rules.json`: each rule's explanation and citations |

`files_json` is a JSON object of data-root-relative path to file contents,
for example `{"estimates/2026-scenario.json": "{…}"}`. A value may be the
file's text or its parsed JSON; `null` reads as a missing file. `as_of` is
an ISO date. Errors come back as a `JsError` whose message reads as the
predecessor's did, except that an invalid date names the `as_of` parameter
instead of the `--as-of` flag.

The map must hold every file the computation reads: a missing key, or
`null`, reads as a file that does not exist. A caller that could not fetch
a file must fail the call rather than leave it out, or the estimate reads
that provider as never captured. The readers also read other years: the
trades history reads each earlier year's trades capture back to the first
one missing (a year left out is a gap that cuts off every year before it,
and the lots opened then lose their basis), and the next year's; the
return-of-capital window reads the income captures of the years either
side. Fetch all of them.

Beyond the predecessor's output, `estimate` adds these codes to
`warnings`, and `filing_status_split` the first two to `caveats`:

- `capture_left_out`: a capture a reader left out (another login's, or
  one under another schema version), which the predecessor printed to
  stderr.
- `rental_projection_not_ported`: stored rental ledgers this build does
  not project.
- `amt_private_activity_not_checked`: income captures the AMT's
  private-activity check could not read.

The Schedule C codes are listed under "Small business (Schedule C)"
below.

### Fields added to `tax-estimate/v1`

The estimate prints the predecessor's DTO, plus these optional fields.
They are present only where the block that holds them is (`realized`,
when the year has a trades capture), and a reader of the predecessor's
output can ignore them. Every amount in them is a decimal string in US
dollars (`"1250.00"`), not the `{ "amount", "currency" }` object of the
predecessor's money fields: they are chart series, and the portal's
design asks for plain decimal strings, one per point.

- `realized.by_month`: twelve entries, January first, one for each month
  of the tax year, by the month each sale closed in. Each has `month`
  (`YYYY-MM`), `short_term`, `long_term` and `wash_disallowed` (the loss
  § 1091 disallowed on the month's sales). A month with no sale is zeros.
  A § 1256 contract's gain is split 60/40 as the year's figure splits it.
- `realized.breakdown`: one entry per book with a sale in the year
  (`book`, `label`), and in it a `symbols` array, one entry per symbol
  (`symbol`). The book and each symbol carry `short_term` and `long_term`
  (the Form 8949 sales by holding period) and `section_1256` (the § 1256
  sales, or `null`). Each of those has `proceeds`, `cost_basis`, `gain`, `wash_disallowed` and
  `loss_deferred` (loss disallowed on earlier sales and carried into these
  shares' basis, part of `cost_basis`); `section_1256` adds
  `short_term_gain` and `long_term_gain`, its 40% and 60%.

The months and the books add up exactly to `realized.short_term` and
`realized.long_term`. The predecessor prints neither field, so the parity
test below takes them out before it compares, and a test of its own checks
that they add up on every household with trades.

Two more optional fields are always present, in the `income` block. Its
amounts are `{ "amount", "currency" }` objects, like the predecessor's
money fields, since they are not chart series:

- `income.wages_by_source`: the box-1 wages and box-2 federal withholding,
  one line per earner (the top level, or each `filing_split` spouse when the
  top level is empty) and per kind of source. `source` is `payroll` (the
  `wages` and `federal_withholding_ytd` a pull fills) or `unlinked` (the
  hand-entered `unlinked_*` figures for an employer no pull reaches). Each
  line has `id` (dotted: `wages.payroll`, `wages.spouse_b.unlinked`),
  `earner` (`null`, `spouse_a` or `spouse_b`), `employer` and `entity_id`
  (from the entity in `entities.json` that links the provider the wage
  figure was pulled from, else `null`), `wages`, `federal_withholding`, the
  figure paths `wages_path` and `withholding_path` with their trails
  (`wages_trail`, `withholding_trail`, as in `provenance`), and `citation`,
  a list of `{ text, url }`. A line with neither figure is left out. The
  lines add up exactly to `income.wages` and
  `payments.federal_withholding_ytd`; the parity test takes the field out,
  and a test of its own checks the sums on every household.
- `income.social_security_wages`: the Social Security wages (W-2 boxes 3
  and 7, summed over every W-2) beside the lines, one entry per earner: the
  filer (`earner` `null`) when it has wages or a recorded figure, the spouse
  (`spouse`) when `spouse_social_security_wages` is recorded, or each
  `filing_split` spouse (`spouse_a`, `spouse_b`) when the top level is
  empty. Each has `social_security_wages` (`null` when the scenario does
  not record it), `recorded`, the figure `path` and its `trail`, and
  `citation`. Box 3 is not split across the wage lines, since the scenario
  records it per earner; what Schedule SE assumed for a missing figure is in
  `schedule_se`.

### Small business (Schedule C)

A scenario's `businesses[]` is a ledger per business. The engine computes
each one's Schedule C and Form 4562. The shape was settled in
[#24](https://github.com/money-toolbelt/tax-engine/issues/24).

Two optional figures feed Schedule SE: `social_security_wages`, the
filer's W-2 boxes 3 and 7, and `spouse_social_security_wages` on a joint
scenario. A `filing_split` block records each spouse's own. Without them,
box-1 `wages` stand in on a return with one earner, and zero on a joint
return, which gives the most tax.

Input, per business: `id` (optional; see below), `name`, `sstb`, `entity` (`sole_proprietor` or
`single_member_llc`; both file Schedule C), `owner` (`taxpayer` or
`spouse`), `began`, `gross_receipts`, `returns_allowances`,
`other_income`, `de_minimis_years`, `accounting_policy_since`, and
`costs[]`. `began` is the day the business first functions as a going
concern, usually when it first offers its goods or services: not the first
work toward it, nor the first purchase. Each cost has a `date`, `amount`,
`category` (one per Part II line, plus `equipment` and `organizational`),
an optional `business_use` percent and `description`. Equipment also has
`placed_in_service`, `item` (rows sharing one are one asset, such as
installments), `recovery` (`five_year` or `seven_year`), `listed`,
`section_179`, `bonus` (`false` elects out) and `acquired`.

`began` sets the timing of every deduction:

| Cost | Treatment |
| --- | --- |
| `equipment` | Form 4562, line 13: the de minimis safe harbor, then § 179, then bonus, then MACRS. Nothing starts before `began` |
| Before `began` | the § 195 pool: $5,000 less the pool over $50,000 in the year the business begins, the rest over 180 months. Until it begins, nothing is deducted and the pool carries forward |
| After `began`, in the year | a § 162 expense on its line (meals at 50%), times `business_use` |
| Another year | deducted in its own year, not this one |

Output:

- `income.schedule_c_net`: every business's line 31. It is Schedule 1
  line 3, and it is in 1040 line 8 and AGI.
- `business[]`: one entry per business. `id` is the scenario's `id`
  for the business when it has one (a lowercase letter, then lowercase
  letters, digits, `-` and `_`; unique in its list). Otherwise it is the business's position in
  `businesses[]`, which changes when the list is reordered. On a joint
  return built from a `filing_split`, spouse B's businesses follow spouse
  A's. An id that both spouses use gets the first free suffix of
  `-spouse_b`, `-spouse_b2` and so on added to B's. Each
  entry has `id`, `name`,
  `entity`, `owner`, `begin_date`, `status` (`begun` or `not_begun`), the
  receipts, `gross_income`, `lines` (Part II), `expenses`, `net_profit`,
  `startup` (the § 195 pool with `deduction` and `carried_forward`),
  `costs` (each with its `treatment`, `deductible`, `line` and `rule`),
  `assets` (each equipment item's § 179, bonus, MACRS, convention and
  deduction), `se_tax` and `se_tax_deduction` (the business's share of
  its owner's Schedule SE, by its share of the owner's profits), and
  `qbi_deduction` (the business's share of the § 199A deduction). All
  three are money, `"0.00"` when nothing is owed or deducted. Its `rules` list holds `{ id, topic,
  title, explanation, citation: [{ text, url? }], params, amount, figures
  }`: each rule the business applied, in catalog order, with the figure it
  produced and the scenario paths behind that figure. Those paths
  (`businesses.0.costs.3.amount`) are positional: they index the
  scenario's lists as they stand.
- `schedule_se`: one entry per person with a business (`owner`,
  `net_profit`, `net_earnings` at 92.35%, `self_employment_income`,
  `social_security_wages` and `social_security_wages_assumed` (the
  same name as the warning), `wage_base_left`,
  `social_security_tax`, `medicare_tax`, `tax`, `deduction`), the totals,
  and `additional_medicare` (Form 8959 Part II). The tax is in
  `total_tax`, and half of it is `adjustments.self_employment_tax`
  (Schedule 1 line 15), which also lowers the § 469, IRA and student-loan
  modified AGIs.
- `qbi`: the § 199A deduction (Form 8995 / 8995-A): taxable income
  before it, the threshold and phase-in range, and per business the
  qualified income (line 31 less its share of the § 164(f) deduction),
  W-2 wages (line 26), the unadjusted basis of its equipment, the income
  after other businesses' losses, the wage limit and its component. Then
  the sum, the cap of 20% of taxable income less net capital gain, whether
  the $400 minimum applied, the `deduction` (1040 line 13, off
  `taxable_income`), and a net loss carried forward. A business marked
  `sstb` (a specified service business) phases out above the threshold.
- `form_4562`: the year's § 179 limits (dollar limit, phase-down,
  business-income limit, carryover) and the mid-quarter test, across
  every business on the return.

Money here uses the predecessor's `{ "amount", "currency" }` objects. The
rules catalog is `crates/tax-core/params/rules.json`. Every citation links
to law.cornell.edu or irs.gov, except a court case. The § 179 limits are
the `section_179` block of each year's parameters.

Each assumption or gap is named in `warnings`:

| Code | Means |
| --- | --- |
| `business_not_begun` | start-up costs wait for the business to begin; nothing is deducted this year |
| `business_loss_assumed_deductible` | a loss is deducted against other income, assuming material participation, money at risk, a profit motive and a loss under § 461(l) |
| `qbi_loss_carryforward` | the businesses' qualified income nets to a loss, carried to next year but not read back in |
| `social_security_wages_assumed` | a person's Social Security wages are not recorded and the assumption could change the Schedule SE tax |
| `business_spouse_owner_not_joint` | a spouse's business on a return that is not joint |
| `business_costs_after_year` | ledger rows dated after the tax year, not deducted |
| `business_formation_costs_over_de_minimis` | organizational costs after the start total more than $5,000 |
| `business_equipment_not_in_service` | equipment with no placed-in-service date in the year deducts nothing |
| `section_179_needs_business_use` | § 179 elected on an item used 50% or less for business |
| `section_179_dollar_limit` | the § 179 dollar limit left part of an item's cost unelected |
| `section_179_carryover` | § 179 over the business-income limit carries forward |
| `bonus_election_inconsistent` | items of one class and year differ on the election out of bonus |
| `de_minimis_policy_missing` | the safe harbor is elected but the procedure was not in place by the start of the year |
| `de_minimis_date_unreadable` | a row's date cannot be read, so the de minimis safe harbor is not applied to its item |
| `listed_property_limits_not_modeled` | listed property's § 280F caps and recapture are not modeled |

Not computed yet: § 199A for rentals, REIT dividends and partnerships, a
§ 199A loss carried in from last year, the self-employed health insurance
and retirement deductions, Schedule SE's optional methods, cost of goods sold,
the home office, the standard mileage rate and the § 461(l) limit. The
parity test takes `income.schedule_c_net`, `business`, `form_4562`,
`schedule_se`, `qbi` and `adjustments.self_employment_tax` out before it
compares.

## Parity with the predecessor

Each household under `crates/tax-core/tests/fixtures/households/<name>/`
is invented. It holds:

- `root/`: the household's data root (scenario, facts, trade captures).
- `case.json`: the tax year, the `as_of` date and the modes to run
  (`estimate`, `split`).
- `expected/<mode>.json`: what the predecessor printed for it.

`cargo test -p tax-core --test parity` runs tax-core on each root and
compares its JSON with the expected output, key order included.
`PREDECESSOR` names the predecessor commit the expected outputs came from.

Deliberate differences: where the predecessor printed a note to stderr
about a capture it left out (a positions snapshot of another login, for
example), tax-core has no stderr. The estimate adds such a note to its
`warnings` with the code `capture_left_out`. And where the rental
projection reports `not_ported`, the estimate's `warnings` (the split's
`caveats`) carry `rental_projection_not_ported`, since its totals then
differ from the predecessor's. No household here has either. And where
shares or options arrive by a linked transfer and then split at the
receiving broker, tax-core restates the sending book's lots in the new
shares too; the predecessor does not, so their realized figures and open
lots can differ. No household here has such a transfer. Saved gains are
repriced from stored trades only when no book or lot-history year
carries a feed warning or left rows out, the replay closes every sale against a lot, and no
`sources` entry still describes the stamped figure; the predecessor
checks none of these, so it can quote a recalculation where tax-core
warns `trade_replay_unavailable` or keeps the figure. No household here
has such a capture.

Wealthfront's realized gains come from its two tax-lot exports
(`wfr lots closed` and `wfr lots open`, wealthfront-cli 0.4.0), which the
predecessor commit does not read. A sale names the lot it closes, and lots
of one purchase are never each other's wash replacement; the loss sales
that met such a lot still held are listed in
`realized.wash_sales.same_purchase` (`book`, `symbol`, `acquired`,
`sold`) and named by the warning `realized_same_purchase_lots`. The parity
test takes `same_purchase` out before it compares. No household here has a
Wealthfront capture.

An earlier year's Wealthfront capture taken on or before that year's last
day may lack the year's later sales, and nothing checks its carried lots
(Wealthfront's positions are balances only). The history walk stops there,
as a gap whose cause is `GapCause::TakenEarly`. `realized_missing_history`
names the year and the re-pull, a replay refuses with the same, and each
`realized.history` entry carries `missing_stale` beside
`missing_unreadable`. The parity test takes `missing_stale` out before it
compares.

Some of the predecessor's messages say "household" where they mean the tax
return or the people on it, and tax-engine words them for the return. The
parity test applies these changes to the predecessor's text before it
compares (`WORDING` in `crates/tax-core/tests/parity.rs`): "a part-year
Massachusetts household can add" is "a part-year Massachusetts resident can
add", and "household wages exceed" is "the return's wages exceed". A
warning's `code` is the stable part; its `message` is prose that can change,
so a consumer keys on the code.

To regenerate the expected outputs after a change in the predecessor:

```sh
scripts/regenerate-expected.sh               # every household
scripts/regenerate-expected.sh filing-split  # one household
```

The script builds the predecessor from its checkout (`TAX_CLI`, default
`~/Dev/tax-cli`) into `target/predecessor/`, copies each data root under
`target/parity/`, and runs `tax --json estimate --year <Y> --as-of <D>`
(plus `--split` for the `split` mode) there, with `TAX_TODAY` set to the
as-of date and a throwaway `HOME`, so no real configuration or data is
read. It refuses a predecessor checkout with uncommitted changes or
untracked files. Run on named households, it refuses a checkout other than
the one `PREDECESSOR` names; run on all of them, it records the checkout there once every
household has succeeded.
It strips the copy's path from the output, which leaves every path
data-root-relative, as tax-core prints it. A new household is a new folder
with `root/` and `case.json`; run the script to create its expected output,
read the output, and commit both.

`cargo run -p tax-core --example estimate_dir -- <root> <year> <as-of>`
prints tax-core's estimate for any folder laid out as a data root.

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
computation at a time. The stored-warnings listing
(`feed_warning::stored`) names such a positions file in
`Stored::unreadable` instead, and the emptied-account signal treats it as
a reading it cannot judge, without a note. The written specification of these formats is
still the predecessor's (`docs/data-contract.md` and `docs/estimation.md`
there) and moves here in a later change. The other-version rule and the
notes are new here and are not in that specification. How the portal
finds the data root on Drive is in tax-portal's `docs/data-root.md`.

A feed added to a capture (rhd's stock splits, `split-payment-list/v1`,
in its trades captures) reads as unreadable to a reader built before it,
which then treats that year's capture as a gap in the trades history.
Upgrade every reader, the portal's wasm build among them, before the
collector writes the new feed; rolling a reader back means taking those
captures again without it.

The same order holds for Wealthfront's tax-lot feeds
(`closed-tax-lot-list/v1` and `open-tax-lot-list/v1`, a `wfr` trades
capture): readers first, the portal's wasm build among them, then the
collector. A reader built before them has no `wfr` trades source and counts
those payloads unreadable.

The two feeds answer every year at once (`TradeCommand::whole_history`),
and their rows carry no `id`. The collector reads each once per pull, with
no month windows and no fold by `id`, and writes two things in the
envelope: the capture's `year`, which the reader scopes the rows by, and
`single_read`, the list of whole-history schemas it read once. A fold of
several reads cannot be seen in the rows, so the collector's word is the
test. The reader leaves a whole-history feed out when:

- the capture names no `year`: warned `realized_unscoped_capture`, which
  names the `tax pull --year <year> --only trades --provider wfr --force`
  that writes it;
- the capture records two or more windows and its `single_read` does not
  list the feed: warned `realized_repeated_feed`, whose remedy is a
  collector that reads each `whole_history` feed once and says so.

Neither is counted in `unreadable_sources`; a consumer gates on
`ProviderTrades::unreadable_total`. Warning codes are the stable part of a
warning, these among them: `realized_unscoped_capture`,
`realized_repeated_feed` and `realized_missing_history`.

Each year's capture keeps the trades dated in that year, so a lot bought in an
earlier year is read from that year's capture: a first pull of a later
year needs the earlier years' `wfr` captures too, and
`realized_missing_history` names the missing year until they are taken.
`realized.wash_sales.same_purchase` is an added key in `tax-estimate/v1`;
a consumer ignores it when it does not know it.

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
