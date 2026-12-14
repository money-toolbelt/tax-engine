//! The rental **Schedule E worksheet assembler** — pure judgment, no I/O and
//! no provider payload shapes (the command layer parses provider JSON into the
//! typed rows here; this module decides what the rows *mean* on Schedule E).
//!
//! The one hard rule, from the north-star planning: **never a partial
//! worksheet**. Rents without expenses (or expenses without rents) overstates
//! or understates the rental result and corrupts the whole estimate, so
//! assembly either produces a COMPLETE candidate — every machine line summed
//! from a verified-complete feed, every remaining line explicitly declared
//! manual — or refuses with every reason named. The completeness contract:
//!
//! - **Machine lines** (this module): `rents`, `management`, `repairs`,
//!   `other` from the property manager's owner ledger; `mortgage_interest`,
//!   `property_tax`, `insurance` from the mortgage servicer's loan ledger.
//! - **Declared-manual lines** ([`DECLARED_MANUAL`]): `depreciation` (basis-
//!   driven: placed-in-service date and building basis, which no provider
//!   serves — the engine computes it from the worksheet's recorded `assets`,
//!   which the fill never touches), `maintenance` (recurring upkeep such as pest control, direct-
//!   billed to the owner outside every connected ledger), and `hoa`
//!   (association dues paid from the owner's own bank — the association
//!   portals are machine-readable, so `hoa` is the next machine-line
//!   candidate). The candidate carries each as zero and says so, so their
//!   absence is a stated fact, never a silent hole.
//! - machine lines + declared-manual lines = the whole worksheet. Anything
//!   the feeds can't verify refuses the *worksheet*, not the line.
//!
//! Two cross-checks make "verified-complete" mean something:
//!
//! - The owner-ledger rows must sum (per cash direction) to the provider's own
//!   period totals — which catches a truncated/paginated ledger read.
//! - The loan-ledger interest components must sum to the servicer's own YTD
//!   interest figure — which catches a loan ledger whose window silently
//!   dropped early months (the provider does not disclose its coverage span).
//!
//! Schedule E wants **gross rents received** (cash basis) with management fees
//! and repairs as expenses — NOT the owner's net disbursements. Owner draws
//! (`disbursement` rows) are therefore excluded entirely, and income rows that
//! are not rent (a security deposit, an owner contribution) are excluded with
//! a note rather than counted. An income row this module cannot recognize
//! refuses the worksheet (fail closed on income); an unrecognized *expense*
//! row lands in `other` with a note — it is still a real owner-ledger expense,
//! only its Schedule E line is uncertain, so the net stays exact either way.

use std::collections::BTreeMap;

use super::amount::{Amount, Rate};
use super::ownership::{part, Side};
use super::scenario::{OwnerPaid, ScheduleEProperty};

/// The worksheet lines that are ALWAYS hand-entered — declared, not machine
/// fed — completing the contract: machine lines + these = the whole worksheet.
pub const DECLARED_MANUAL: &[&str] = &["depreciation", "maintenance", "hoa"];

/// The machine-fed worksheet lines' names — by contract the exact complement
/// of [`DECLARED_MANUAL`]. The one owner of the names: [`machine_lines`]
/// pairs them with a worksheet's values, and a caller that needs only the
/// names (the year rollover) iterates this.
pub const MACHINE_LINES: [&str; 8] = [
    "rents",
    "mortgage_interest",
    "property_tax",
    "insurance",
    "mortgage_insurance",
    "management",
    "repairs",
    "other",
];

/// The machine-fed worksheet lines with their values — by contract the exact
/// complement of [`DECLARED_MANUAL`] over the worksheet's money lines (the
/// fill's partition test enforces it against the writer's keys). One list,
/// used by both the assembler's sign contract and the fill's kept-note
/// comparison, so graduating a line between the halves is a single edit here.
pub fn machine_lines(w: &ScheduleEProperty) -> [(&'static str, Amount); 8] {
    let values = [
        w.rents,
        w.mortgage_interest,
        w.property_tax,
        w.insurance,
        w.mortgage_insurance,
        w.management,
        w.repairs,
        w.other,
    ];
    std::array::from_fn(|i| (MACHINE_LINES[i], values[i]))
}

/// One owner-ledger row from the property manager, already typed and exact.
#[derive(Debug, Clone)]
pub struct OwnerRow {
    /// ISO date the row posted.
    pub date: String,
    pub kind: OwnerRowKind,
    pub description: String,
    /// The portal's property id — used only to refuse a multi-property ledger.
    pub property_id: String,
    /// The portal's property display name — becomes the worksheet label.
    pub property: String,
    pub amount: Amount,
}

/// The three owner-ledger cash directions the property manager distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerRowKind {
    /// Money into the owner ledger (rent, but also deposits/contributions).
    CashIn,
    /// Money out to vendors/manager — the property's operating expenses.
    CashOut,
    /// An owner draw — the owner's own money leaving the ledger. Not an
    /// expense: subtracting draws is exactly the net-vs-gross trap.
    Disbursement,
}

/// The property manager's own period totals, for the completeness cross-check.
#[derive(Debug, Clone, Copy)]
pub struct OwnerTotals {
    pub cash_in: Amount,
    pub cash_out: Amount,
}

/// One loan-ledger row from the mortgage servicer, already typed and exact.
#[derive(Debug, Clone)]
pub struct LoanRow {
    /// ISO date the row took effect.
    pub date: String,
    /// Whether the servicer classes this row as an escrow disbursement (tax /
    /// insurance paid out of escrow, or a refund back to the borrower).
    pub escrow_disbursement: bool,
    pub description: String,
    /// The row's interest component (a payment's interest slice; zero on
    /// non-payment rows).
    pub interest: Amount,
    /// The row's escrow component — negative on a disbursement out of escrow.
    pub escrow: Amount,
}

/// Everything the assembler needs, typed. The command layer builds this from
/// the two providers' DTOs; nothing here knows a JSON pointer.
#[derive(Debug, Clone)]
pub struct RentalInputs {
    pub owner_rows: Vec<OwnerRow>,
    pub owner_totals: OwnerTotals,
    pub loan_rows: Vec<LoanRow>,
    /// The servicer's own year-to-date interest figure — the authoritative
    /// `mortgage_interest` line, cross-checked against the ledger sum.
    pub ytd_interest_paid: Amount,
}

/// The COMPLETE candidate: the assembled worksheet entry in the scenario
/// reader's OWN type ([`ScheduleEProperty`] — so the writer can never drift
/// from the vocabulary `deny_unknown_fields` enforces on read-back), plus the
/// assembly's explanatory notes. `depreciation` is always zero by
/// construction (the [`DECLARED_MANUAL`] line); `other` collects real
/// expenses whose Schedule E line is uncertain (each named in `notes`);
/// mortgage-insurance premiums (deductible for a rental as an operating
/// expense — Pub 527 — but lender protection, not hazard insurance) have
/// their own `mortgage_insurance` line, so neither `insurance` nor `other`
/// silently absorbs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub worksheet: ScheduleEProperty,
    /// What the assembly excluded, deferred, or wants a human to look at —
    /// all but the depreciation note, which [`Self::notes_for`] adds.
    pub notes: Vec<String>,
    /// Whether a loan ledger fed this worksheet. False for a property whose
    /// group links no servicer (owned free and clear, or financed where no
    /// connected CLI reads the loan): its [`LOAN_LINES`] are then hand
    /// lines like the [`DECLARED_MANUAL`] ones ([`Self::hand_lines`]).
    pub loan_fed: bool,
}

/// The worksheet lines the mortgage servicer's ledger feeds — hand lines on
/// a worksheet no loan ledger feeds ([`Candidate::loan_fed`]).
pub const LOAN_LINES: [&str; 4] = [
    "mortgage_interest",
    "property_tax",
    "insurance",
    "mortgage_insurance",
];

impl Candidate {
    /// The lines the fill never writes after the first fill nor stamps:
    /// [`DECLARED_MANUAL`], plus [`LOAN_LINES`] when no loan ledger fed the
    /// worksheet.
    pub fn hand_lines(&self) -> Vec<&'static str> {
        let mut hand: Vec<&'static str> = DECLARED_MANUAL.to_vec();
        if !self.loan_fed {
            hand.extend(LOAN_LINES);
        }
        hand
    }

    /// Total expenses EXCLUDING the depreciation line — derived from the
    /// worksheet's own arithmetic (rents − net − depreciation), never
    /// re-listing the lines. The explicit depreciation subtraction keeps the
    /// name true for ANY worksheet value, not just today's zero-by-
    /// construction invariant (a future depreciation-from-basis assembler
    /// must not silently change what this reports).
    pub fn expenses(&self) -> Amount {
        self.worksheet.rents - self.worksheet.net() - self.worksheet.depreciation
    }

    /// The candidate's net before the depreciation line — the worksheet's own
    /// [`ScheduleEProperty::net`] with depreciation added back, so the name
    /// stays true for any depreciation value (see [`Self::expenses`]).
    pub fn net_before_depreciation(&self) -> Amount {
        self.worksheet.net() + self.worksheet.depreciation
    }

    /// Every note to show, for a worksheet that records `assets` depreciable
    /// assets: the assembly's [`Self::notes`] plus the depreciation line's
    /// own note, which depends on the STORED worksheet (with assets the
    /// engine computes the line; without them it is declared-manual) — so it
    /// is rendered here from the count, never kept in `notes` as prose.
    /// `index` is the worksheet's position in `schedule_e[]` (zero for the
    /// single-property fill), which the depreciation note's path names.
    pub fn notes_for(&self, assets: usize, index: usize) -> Vec<String> {
        let mut notes = self.notes.clone();
        notes.push(depreciation_note(assets, index));
        notes
    }
}

/// What the assembly says about the depreciation line, given how many
/// depreciable assets the worksheet at `index` records.
pub fn depreciation_note(assets: usize, index: usize) -> String {
    if assets == 0 {
        format!(
            "depreciation is declared-manual: record the building and each improvement under \
             the worksheet's `assets` (basis, land, placed_in_service — the basis through `tax \
             note figure schedule_e.{index}.assets.<n>.basis`) and `tax estimate` computes it \
             (27.5-yr straight line, mid-month, Pub 946 Table A-6); until then the worksheet \
             net EXCLUDES it"
        )
    } else {
        format!(
            "depreciation is computed by `tax estimate` from the worksheet's {assets} recorded \
             asset(s) (Pub 946 Table A-6); the fill never touches the assets or the \
             depreciation line, and the net shown here EXCLUDES it"
        )
    }
}

/// Cross-check tolerance: five cents. The checks exist to catch a *truncated*
/// feed — a dropped ledger row is dollars, usually hundreds — while the
/// provider computes its comparison totals in floats, so demanding cent
/// equality would let representation drift refuse a genuinely complete feed.
const CROSS_CHECK_TOLERANCE: Amount = Amount::from_cents(5);

/// Single rows at or above this look like capital improvements, which are
/// depreciated rather than expensed — $2,500 is the per-item de minimis
/// safe-harbor ceiling without an applicable financial statement
/// (Reg. § 1.263(a)-1(f), not indexed by tax year). The row still lands in its
/// expense line (the election usually makes that correct); the note asks the
/// human to confirm.
const CAPITALIZATION_FLAG: Amount = Amount::from_cents(250_000);

fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(needle)
}

/// Where an owner-ledger cash-in row belongs.
enum IncomeClass {
    Rent,
    /// Not income at all: a security deposit (a liability until kept) or an
    /// owner contribution (the owner's own capital). Excluded, with a note.
    NotIncome,
    /// Unrecognized — refuses the worksheet (fail closed on income: silently
    /// counting it overstates rents, silently dropping it understates them).
    Unknown,
}

fn classify_income(description: &str) -> IncomeClass {
    if contains_ci(description, "rent") {
        IncomeClass::Rent
    } else if contains_ci(description, "deposit") || contains_ci(description, "contribution") {
        IncomeClass::NotIncome
    } else {
        IncomeClass::Unknown
    }
}

/// Which Schedule E expense line an owner-ledger cash-out row belongs on.
/// Unmatched rows go to `other` — every cash-out is a real expense billed
/// against the owner, so the net stays exact; only the line is uncertain,
/// and the caller notes each such row for the human.
enum ExpenseClass {
    Management,
    Repairs,
    Other,
}

/// Keywords that mark a repair/maintenance vendor bill in the manager's
/// free-text descriptions (shapes like "<vendor> service call" or "replace a
/// smoke detector").
const REPAIR_KEYWORDS: &[&str] = &[
    "repair",
    "replace",
    "service",
    "mainten",
    "plumb",
    "electric",
    "hvac",
    "pest",
    "lawn",
    "landscap",
    "clean",
    "paint",
    "install",
    "caulk",
    "roof",
    "appliance",
];

fn classify_expense(description: &str) -> ExpenseClass {
    if contains_ci(description, "management fee") {
        ExpenseClass::Management
    } else if REPAIR_KEYWORDS.iter().any(|k| contains_ci(description, k)) {
        ExpenseClass::Repairs
    } else {
        ExpenseClass::Other
    }
}

/// Where a loan-ledger escrow disbursement belongs.
enum EscrowClass {
    /// Property tax paid to a taxing authority ("County Taxes").
    Tax,
    /// Hazard/homeowners insurance premium — the worksheet's `insurance` line.
    Insurance,
    /// Mortgage insurance (PMI/MI) — deductible for a rental as an operating
    /// expense (Pub 527), but it is lender protection, not property
    /// insurance, so it has its own `mortgage_insurance` line rather than
    /// pooling with `insurance`.
    MortgageInsurance,
    /// Money back to the borrower (an escrow refund) — not an expense.
    Refund,
    /// Unrecognized — refuses the worksheet: an escrow outflow might equally
    /// be a refund (not deductible) or a tax (deductible), and guessing
    /// either way corrupts the net.
    Unknown,
}

fn classify_escrow(description: &str) -> EscrowClass {
    if contains_ci(description, "refund") {
        EscrowClass::Refund
    } else if contains_ci(description, "tax") {
        EscrowClass::Tax
    } else if contains_ci(description, "mortgage insurance") {
        EscrowClass::MortgageInsurance
    } else if contains_ci(description, "insurance") {
        EscrowClass::Insurance
    } else {
        EscrowClass::Unknown
    }
}

/// Whether an owner-ledger cash-in row is rent — the rows [`assemble`]
/// sums into `rents`.
pub fn is_rent(description: &str) -> bool {
    matches!(classify_income(description), IncomeClass::Rent)
}

/// The worksheet line [`assemble`] puts an owner-ledger cash-out row on.
pub fn expense_line(description: &str) -> &'static str {
    match classify_expense(description) {
        ExpenseClass::Management => "management",
        ExpenseClass::Repairs => "repairs",
        ExpenseClass::Other => "other",
    }
}

/// The worksheet line [`assemble`] puts an escrow disbursement on; `None`
/// for a refund (no expense) or a description it cannot place.
pub fn escrow_line(description: &str) -> Option<&'static str> {
    match classify_escrow(description) {
        EscrowClass::Tax => Some("property_tax"),
        EscrowClass::Insurance => Some("insurance"),
        EscrowClass::MortgageInsurance => Some("mortgage_insurance"),
        EscrowClass::Refund | EscrowClass::Unknown => None,
    }
}

/// Assemble the complete candidate worksheet, or refuse with every reason.
///
/// Pure: rows in, worksheet out. The refusal vector is the complete list of
/// what blocked assembly (not just the first), because each item is a
/// separate fix for the human.
pub fn assemble(inputs: &RentalInputs) -> Result<Candidate, Vec<String>> {
    let mut refusals: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    // --- the owner ledger (property manager): rents + operating expenses.
    let mut property_ids: Vec<&str> = Vec::new();
    let mut property = String::new();
    let mut rents = Amount::ZERO;
    let mut management = Amount::ZERO;
    let mut repairs = Amount::ZERO;
    let mut other = Amount::ZERO;
    let mut cash_in_sum = Amount::ZERO;
    let mut cash_out_sum = Amount::ZERO;
    let mut draws = 0usize;

    for row in &inputs.owner_rows {
        if !row.property_id.is_empty() && !property_ids.contains(&row.property_id.as_str()) {
            property_ids.push(&row.property_id);
        }
        if property.is_empty() && !row.property.is_empty() {
            property = row.property.clone();
        }
        match row.kind {
            OwnerRowKind::CashIn => {
                cash_in_sum += row.amount;
                match classify_income(&row.description) {
                    IncomeClass::Rent => rents += row.amount,
                    IncomeClass::NotIncome => notes.push(format!(
                        "excluded from rents (not income): {} `{}` {}",
                        row.date,
                        row.description,
                        row.amount.money()
                    )),
                    IncomeClass::Unknown => refusals.push(format!(
                        "unrecognized owner-ledger income row: {} `{}` {} — cannot tell rent \
                         from a non-income receipt, and guessing corrupts gross rents",
                        row.date,
                        row.description,
                        row.amount.money()
                    )),
                }
            }
            OwnerRowKind::CashOut => {
                cash_out_sum += row.amount;
                match classify_expense(&row.description) {
                    ExpenseClass::Management => management += row.amount,
                    ExpenseClass::Repairs => {
                        repairs += row.amount;
                        if row.amount >= CAPITALIZATION_FLAG {
                            notes.push(capitalization_note(row));
                        }
                    }
                    ExpenseClass::Other => {
                        other += row.amount;
                        notes.push(format!(
                            "uncategorized expense in `other`: {} `{}` {}",
                            row.date,
                            row.description,
                            row.amount.money()
                        ));
                        if row.amount >= CAPITALIZATION_FLAG {
                            notes.push(capitalization_note(row));
                        }
                    }
                }
            }
            OwnerRowKind::Disbursement => draws += 1,
        }
    }
    if draws > 0 {
        notes.push(format!(
            "{draws} owner draw(s) excluded — Schedule E wants gross rents received with \
             expenses itemized, never the owner's net disbursements"
        ));
    }
    if property_ids.len() > 1 {
        refusals.push(format!(
            "the owner ledger spans {} properties — with no property keys in the registry \
             the fill models one rental (the mortgage can't be attributed across properties); \
             key each property's entities (`tax entities update <id> --property <key>`) to \
             fill one worksheet per property",
            property_ids.len()
        ));
    }

    // Completeness cross-check: our row sums must match the provider's own
    // period totals, or the ledger read was truncated.
    for (label, ours, theirs) in [
        ("cash-in", cash_in_sum, inputs.owner_totals.cash_in),
        ("cash-out", cash_out_sum, inputs.owner_totals.cash_out),
    ] {
        if (ours - theirs).abs() > CROSS_CHECK_TOLERANCE {
            refusals.push(format!(
                "owner-ledger {label} rows sum to {} but the provider's period total is {} — \
                 the ledger read looks truncated, so the worksheet would be incomplete",
                ours.money(),
                theirs.money()
            ));
        }
    }

    // --- the loan ledger (mortgage servicer): interest + escrowed tax/insurance.
    let mut ledger_interest = Amount::ZERO;
    let mut property_tax = Amount::ZERO;
    let mut insurance = Amount::ZERO;
    let mut mortgage_insurance = Amount::ZERO;
    for row in &inputs.loan_rows {
        ledger_interest += row.interest;
        if !row.escrow_disbursement {
            continue;
        }
        // Disbursements post with a negative escrow component; the expense is
        // its magnitude, and a correcting (positive) entry nets out naturally.
        let outflow = -row.escrow;
        match classify_escrow(&row.description) {
            EscrowClass::Tax => property_tax += outflow,
            EscrowClass::Insurance => insurance += outflow,
            EscrowClass::MortgageInsurance => mortgage_insurance += outflow,
            EscrowClass::Refund => notes.push(format!(
                "escrow refund excluded (not an expense): {} `{}` {}",
                row.date,
                row.description,
                row.escrow.money()
            )),
            EscrowClass::Unknown => refusals.push(format!(
                "unrecognized escrow disbursement: {} `{}` {} — cannot tell a deductible \
                 tax/insurance payment from a refund, and guessing corrupts the expenses",
                row.date,
                row.description,
                row.escrow.money()
            )),
        }
    }

    // Completeness cross-check: the ledger's interest components must sum to
    // the servicer's own YTD figure, or the ledger window silently dropped
    // months — which would also under-sum the escrowed tax/insurance lines.
    if (ledger_interest - inputs.ytd_interest_paid).abs() > CROSS_CHECK_TOLERANCE {
        refusals.push(format!(
            "loan-ledger interest sums to {} but the servicer reports {} YTD — the ledger \
             window looks incomplete, so the escrow-fed lines can't be trusted either",
            ledger_interest.money(),
            inputs.ytd_interest_paid.money()
        ));
    }

    // Nothing at all to fill is a refusal, not an all-zero write.
    if refusals.is_empty()
        && rents.is_zero()
        && cash_out_sum.is_zero()
        && inputs.ytd_interest_paid.is_zero()
        && property_tax.is_zero()
        && insurance.is_zero()
        && mortgage_insurance.is_zero()
    {
        refusals.push(
            "no rental activity in the year yet — nothing to fill (an all-zero worksheet \
             says nothing)"
                .into(),
        );
    }

    // The candidate worksheet, built before the sign check so the check runs
    // over the same one list ([`machine_lines`]) the kept-note compares.
    let worksheet = ScheduleEProperty {
        property,
        // The single-property fill writes no key; a keyed fill sets it
        // ([`assemble_property`]).
        key: String::new(),
        rents,
        // The servicer's own YTD figure (the ledger sum just verified it).
        mortgage_interest: inputs.ytd_interest_paid,
        property_tax,
        insurance,
        mortgage_insurance,
        management,
        repairs,
        // Zero by construction — the DECLARED_MANUAL lines.
        maintenance: Amount::ZERO,
        hoa: Amount::ZERO,
        depreciation: Amount::ZERO,
        other,
        // The owner's out-of-ledger adders are theirs alone — the feeds never
        // see them, and a refresh leaves the stored block untouched.
        owner_paid: OwnerPaid::default(),
        // Depreciable assets are recorded facts, never fed.
        assets: Vec::new(),
    };

    // Every worksheet line carries a non-negative sign contract (a negative
    // line would flip into income); a feed that nets a line negative is a
    // shape this assembler doesn't understand.
    for (line, value) in machine_lines(&worksheet) {
        if value.is_negative() {
            refusals.push(format!(
                "the {line} line summed negative ({}) — a negative worksheet line would \
                 flip into income, so the feed is refused",
                value.money()
            ));
        }
    }

    if !refusals.is_empty() {
        return Err(refusals);
    }

    notes.push(
        "maintenance (recurring upkeep such as pest control, direct-billed to the owner) \
         and hoa (association dues paid from the owner's own bank) are declared-manual: \
         neither connected ledger sees them; until set the worksheet net EXCLUDES them"
            .into(),
    );

    Ok(Candidate {
        worksheet,
        notes,
        loan_fed: true,
    })
}

fn capitalization_note(row: &OwnerRow) -> String {
    format!(
        "possible capital improvement (≥ {} — the § 1.263(a)-1(f) de minimis ceiling): {} \
         `{}` {} — if it must be capitalized, record it as its own depreciable asset under \
         the worksheet's `assets` (placed in service on its own date)",
        CAPITALIZATION_FLAG.money(),
        row.date,
        row.description,
        row.amount.money()
    )
}

// ------------------------------------------------- several properties

/// Lowercase letter-and-digit runs — the tokens a property key and an
/// address are compared in (`12 Oak St.` → `12`, `oak`, `st`).
fn key_tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// A property key in its one comparable form: the lowercase letter-and-digit
/// tokens of what was typed, space-joined — so `12 Oak St.` and `12 oak st`
/// are one key. Every identity comparison of property keys (registry
/// groups, worksheet slots, stamp tags, § 469 activities) goes through
/// this; [`property_matches`] is the one key-to-ADDRESS matcher, over the
/// same tokens.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PropertyKey(String);

impl PropertyKey {
    pub fn new(raw: &str) -> Self {
        PropertyKey(key_tokens(raw).join(" "))
    }

    /// No letters or digits — not a key at all.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The comparable form itself.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether two spellings are the same (non-empty) key.
    pub fn same(a: &str, b: &str) -> bool {
        let a = PropertyKey::new(a);
        !a.is_empty() && a == PropertyKey::new(b)
    }
}

/// Whether the property key `key` names the owner-ledger property with
/// portal id `property_id` and display name `display`: the key IS the id
/// (case-insensitive), or every token of the key is a whole token of the
/// display name (`oak` and `12 oak` name `12 Oak St`; `oa` names nothing).
pub fn property_matches(key: &str, property_id: &str, display: &str) -> bool {
    let key = key.trim();
    if key.is_empty() {
        return false;
    }
    if !property_id.trim().is_empty() && key.eq_ignore_ascii_case(property_id.trim()) {
        return true;
    }
    let wanted = key_tokens(key);
    let have = key_tokens(display);
    !wanted.is_empty() && wanted.iter().all(|t| have.contains(t))
}

/// One property group as the fill sees it: its key, and the loan ledger
/// keyed to it (rows and the servicer's YTD interest), if any.
#[derive(Debug, Clone)]
pub struct PropertyFeed {
    pub key: String,
    pub loan: Option<(Vec<LoanRow>, Amount)>,
}

/// One property's share of the ledgers, ready for [`assemble_property`].
#[derive(Debug, Clone)]
pub struct PropertyInputs {
    pub key: String,
    pub inputs: RentalInputs,
    pub loan_fed: bool,
}

/// One property's year of ledger rows as the fill read them — kept for the
/// MA part-year fill and the rental projection: the property key (`None`
/// for the single-property fill, whose ledgers describe the scenario's one
/// worksheet), the rows, whether a loan ledger fed it (when not, its loan
/// lines are hand lines — undated), and the taxpayer fraction its worksheet
/// was divided by into the spouse blocks (`None` when it was not routed
/// there).
#[derive(Debug, Clone)]
pub struct PropertyLedger {
    pub key: Option<String>,
    pub inputs: RentalInputs,
    pub loan_fed: bool,
    pub fraction: Option<Rate>,
}

/// A worksheet's lines, each divided to `side`'s part of a taxpayer
/// `fraction` ([`part`]: the two sides sum to the whole, to the cent) —
/// what the fill lands in a spouse block.
pub fn side_worksheet(w: &ScheduleEProperty, fraction: Rate, side: Side) -> ScheduleEProperty {
    let p = |v: Amount| part(v, fraction, side);
    ScheduleEProperty {
        rents: p(w.rents),
        mortgage_interest: p(w.mortgage_interest),
        property_tax: p(w.property_tax),
        insurance: p(w.insurance),
        mortgage_insurance: p(w.mortgage_insurance),
        management: p(w.management),
        repairs: p(w.repairs),
        maintenance: p(w.maintenance),
        hoa: p(w.hoa),
        depreciation: p(w.depreciation),
        other: p(w.other),
        ..w.clone()
    }
}

/// What routing decided for one property group.
#[derive(Debug, Clone)]
pub enum Routed {
    /// Owner-ledger rows route here: assemble it.
    Ready(PropertyInputs),
    /// Nothing routes here — no owner rows, no loan activity. Its worksheet
    /// (if any) is left as it is.
    Idle,
    /// It cannot be assembled; the reasons name the fix.
    Refused(Vec<String>),
}

/// The routing of a multi-property owner ledger: one entry per group, in
/// the order given, plus notes about rows routed nowhere on purpose.
#[derive(Debug, Clone)]
pub struct Routing {
    pub properties: Vec<(String, Routed)>,
    pub notes: Vec<String>,
}

/// Route a property manager's owner ledger — one ledger spanning every
/// property it manages — to the property groups by key, and pair each
/// group with its loan ledger. Whole-ledger problems refuse everything
/// (`Err`): the provider's period totals must match the rows (the same
/// truncation check [`assemble`] runs, over the whole portfolio, since the
/// provider's totals are portfolio totals); every row naming a property
/// must match exactly one key; a key must not match two properties. An
/// owner draw with no property is dropped (it is no Schedule E line); any
/// other row with no property refuses.
pub fn route(
    owner_rows: &[OwnerRow],
    owner_totals: OwnerTotals,
    groups: &[PropertyFeed],
) -> Result<Routing, Vec<String>> {
    let mut problems: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let sum = |kind: OwnerRowKind| -> Amount {
        owner_rows
            .iter()
            .filter(|r| r.kind == kind)
            .map(|r| r.amount)
            .sum()
    };
    for (label, ours, theirs) in [
        ("cash-in", sum(OwnerRowKind::CashIn), owner_totals.cash_in),
        (
            "cash-out",
            sum(OwnerRowKind::CashOut),
            owner_totals.cash_out,
        ),
    ] {
        if (ours - theirs).abs() > CROSS_CHECK_TOLERANCE {
            problems.push(format!(
                "owner-ledger {label} rows sum to {} but the provider's period total is {} — \
                 the ledger read looks truncated, so the worksheets would be incomplete",
                ours.money(),
                theirs.money()
            ));
        }
    }

    // The ledger's properties, in first-seen order: (id, display, rows).
    let mut seen: Vec<(String, String, Vec<&OwnerRow>)> = Vec::new();
    let mut unplaced: Vec<&OwnerRow> = Vec::new();
    let mut dropped_draws = 0usize;
    for row in owner_rows {
        if row.property_id.trim().is_empty() && row.property.trim().is_empty() {
            if row.kind == OwnerRowKind::Disbursement {
                dropped_draws += 1;
            } else {
                unplaced.push(row);
            }
            continue;
        }
        let ident = |r: &OwnerRow| {
            if r.property_id.trim().is_empty() {
                r.property.trim().to_lowercase()
            } else {
                r.property_id.trim().to_string()
            }
        };
        match seen.iter_mut().find(|(id, _, _)| *id == ident(row)) {
            Some((_, _, rows)) => rows.push(row),
            None => seen.push((ident(row), row.property.clone(), vec![row])),
        }
    }
    if dropped_draws > 0 {
        notes.push(format!(
            "{dropped_draws} owner draw(s) carry no property — not a Schedule E line, so \
             routed to no worksheet"
        ));
    }
    for row in &unplaced {
        problems.push(format!(
            "owner-ledger row {} `{}` {} carries no property, so it cannot be routed to a \
             worksheet",
            row.date,
            row.description,
            row.amount.money()
        ));
    }

    // Each ledger property → the one group whose key names it.
    let mut per_group: Vec<Vec<OwnerRow>> = vec![Vec::new(); groups.len()];
    let mut claims: Vec<Vec<&str>> = vec![Vec::new(); groups.len()];
    for (id, display, rows) in &seen {
        let hits: Vec<usize> = groups
            .iter()
            .enumerate()
            .filter(|(_, g)| property_matches(&g.key, id, display))
            .map(|(i, _)| i)
            .collect();
        match hits.as_slice() {
            [i] => {
                per_group[*i].extend(rows.iter().map(|r| (*r).clone()));
                claims[*i].push(display.as_str());
            }
            [] => problems.push(format!(
                "the owner ledger carries property `{display}` (portal id `{id}`, {} row(s)) \
                 that no registered property key names — key it with `tax entities update \
                 <id> --property {id}` on an entity of that property's group",
                rows.len()
            )),
            _ => problems.push(format!(
                "property `{display}` (portal id `{id}`) matches more than one property key \
                 ({}) — make the keys distinct (the portal id names exactly one property)",
                hits.iter()
                    .map(|i| format!("`{}`", groups[*i].key))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
    for (g, names) in groups.iter().zip(&claims) {
        if names.len() > 1 {
            problems.push(format!(
                "property key `{}` names {} properties of the owner ledger ({}) — use the \
                 property's portal id as its key",
                g.key,
                names.len(),
                names.join(", ")
            ));
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    let properties = groups
        .iter()
        .zip(per_group)
        .map(|(g, rows)| {
            let loan_active = g
                .loan
                .as_ref()
                .is_some_and(|(rows, ytd)| !rows.is_empty() || !ytd.is_zero());
            let routed = if rows.is_empty() && !loan_active {
                Routed::Idle
            } else if rows.is_empty() {
                Routed::Refused(vec![format!(
                    "no owner-ledger row routes to property `{}`, but its loan ledger has \
                     activity — the rents source is missing, and a loan-only worksheet would \
                     understate its income; check the key matches the manager's property",
                    g.key
                )])
            } else {
                let totals = |kind: OwnerRowKind| -> Amount {
                    rows.iter()
                        .filter(|r| r.kind == kind)
                        .map(|r| r.amount)
                        .sum()
                };
                let owner_totals = OwnerTotals {
                    cash_in: totals(OwnerRowKind::CashIn),
                    cash_out: totals(OwnerRowKind::CashOut),
                };
                let (loan_rows, ytd_interest_paid) = g.loan.clone().unwrap_or_default();
                Routed::Ready(PropertyInputs {
                    key: g.key.clone(),
                    inputs: RentalInputs {
                        owner_rows: rows,
                        owner_totals,
                        loan_rows,
                        ytd_interest_paid,
                    },
                    loan_fed: g.loan.is_some(),
                })
            };
            (g.key.clone(), routed)
        })
        .collect();
    Ok(Routing { properties, notes })
}

/// Assemble one routed property ([`route`]) into its candidate: the
/// single-property [`assemble`] over its share of the ledgers (the
/// portfolio cross-check already ran in [`route`]), keyed, and — with no
/// loan ledger — the loan lines declared hand lines with a note.
pub fn assemble_property(p: &PropertyInputs) -> Result<Candidate, Vec<String>> {
    let mut c = assemble(&p.inputs)?;
    c.worksheet.key = p.key.clone();
    c.loan_fed = p.loan_fed;
    if !p.loan_fed {
        c.notes.push(format!(
            "no loan ledger is keyed to property `{}`: {} are hand lines on this worksheet \
             (owned free and clear, or a loan no connected servicer CLI reads) — enter them \
             from the 1098 and the tax and insurance bills; the fill writes them as zero once \
             and never touches them again",
            p.key,
            LOAN_LINES.join(", ")
        ));
    }
    Ok(c)
}

// ------------------------------------------------- refreshing a stored worksheet

/// The fill's per-line stamps: the value the machine LAST WROTE to each
/// machine line (`pulled.schedule_e.lines` in the scenario). A stored line
/// that still equals its stamp is provably the machine's own and may be
/// refreshed; one that differs was edited by the owner since and is kept.
/// A `BTreeMap` so the stamps serialize in one stable order.
pub type LineStamps = BTreeMap<String, Amount>;

/// Who owns a stored worksheet line, for the refresh decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineProvenance {
    /// A machine line whose stored value equals what the fill last wrote —
    /// the machine's own figure, refreshed to the fresh candidate.
    Machine,
    /// A [`DECLARED_MANUAL`] line — the fill never touches it.
    Manual,
    /// A machine line the owner changed since the fill last wrote it — kept,
    /// and the drift is narrated with both values.
    OwnerEdited,
    /// A machine line with no record of a machine write (a worksheet that
    /// predates the per-line stamps, or was hand-built) — kept by default;
    /// [`Handover::AdoptMachineLines`] hands it to the machine once.
    Unstamped,
}

impl LineProvenance {
    /// The DTO vocabulary (`tax pull --json` → `schedule_e_fill.lines[].provenance`).
    pub fn as_str(self) -> &'static str {
        match self {
            LineProvenance::Machine => "machine",
            LineProvenance::Manual => "manual",
            LineProvenance::OwnerEdited => "owner-edited",
            LineProvenance::Unstamped => "unstamped",
        }
    }
}

/// What the refresh does to ONE stored worksheet line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineDecision {
    pub line: &'static str,
    pub provenance: LineProvenance,
    /// The stored value before this pull.
    pub stored: Amount,
    /// The fresh candidate's value (zero by construction on a manual line).
    pub candidate: Amount,
    /// The value the line holds after this pull.
    pub after: Amount,
    /// Whether this pull (re)stamps the line as the machine's — every line
    /// the machine now owns, so the next pull can tell its own figure apart
    /// from an owner edit.
    pub stamped: bool,
}

impl LineDecision {
    /// Did the line's value move?
    pub fn changed(&self) -> bool {
        self.stored != self.after
    }
}

/// How far a pull may reach into a STORED worksheet's machine lines. Named
/// rather than a bare bool because the two are not symmetric: the default
/// only ever refreshes lines provably the machine's, while the handover
/// overwrites owner-edited and unstamped machine lines too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handover {
    /// The default every pull runs under: a machine line refreshes only when
    /// its stored value equals the fill's own last write; anything else is
    /// kept.
    OwnStampOnly,
    /// The explicit one-shot handover (`tax pull --refresh-worksheet`): every
    /// machine line takes the candidate's value and is stamped as the
    /// machine's own, whatever its provenance was. The declared-manual lines
    /// stay the owner's even then.
    AdoptMachineLines,
}

/// Decide, line by line, how a fresh candidate lands on a STORED worksheet
/// (the pure half of the fill's own-stamp refresh — the same discipline every
/// flat figure lands under: the machine refreshes its own earlier write and
/// never clobbers a hand entry). `stamps` are the values the fill last wrote
/// (`None` when the worksheet carries no line stamps at all); `handover`
/// says whether this pull adopts every machine line regardless of its
/// provenance (see [`Handover`]).
#[cfg(test)]
pub fn reconcile(
    stored: &ScheduleEProperty,
    stamps: Option<&LineStamps>,
    candidate: &ScheduleEProperty,
    handover: Handover,
) -> Vec<LineDecision> {
    reconcile_with(stored, stamps, candidate, handover, DECLARED_MANUAL)
}

/// [`reconcile`] over a worksheet whose hand lines are `hand` — the
/// [`DECLARED_MANUAL`] set, plus [`LOAN_LINES`] on a worksheet no loan
/// ledger feeds ([`Candidate::hand_lines`]).
pub fn reconcile_with(
    stored: &ScheduleEProperty,
    stamps: Option<&LineStamps>,
    candidate: &ScheduleEProperty,
    handover: Handover,
    hand: &[&str],
) -> Vec<LineDecision> {
    let adopt = handover == Handover::AdoptMachineLines;
    let fresh_lines = candidate.lines();
    let fresh_of = |line: &str| {
        fresh_lines
            .iter()
            .find(|(k, _)| *k == line)
            .map(|(_, v)| *v)
            .unwrap_or(Amount::ZERO)
    };
    stored
        .lines()
        .into_iter()
        .map(|(line, stored_value)| {
            let candidate_value = fresh_of(line);
            if hand.contains(&line) {
                return LineDecision {
                    line,
                    provenance: LineProvenance::Manual,
                    stored: stored_value,
                    candidate: candidate_value,
                    after: stored_value,
                    stamped: false,
                };
            }
            let provenance = match stamps.and_then(|s| s.get(line)) {
                None => LineProvenance::Unstamped,
                Some(last) if *last == stored_value => LineProvenance::Machine,
                Some(_) => LineProvenance::OwnerEdited,
            };
            let owned = adopt || provenance == LineProvenance::Machine;
            LineDecision {
                line,
                provenance,
                stored: stored_value,
                candidate: candidate_value,
                after: if owned { candidate_value } else { stored_value },
                stamped: owned,
            }
        })
        .collect()
}

/// The decisions for a FIRST fill — a candidate landing where no worksheet
/// exists: every machine line is the machine's own from the start (written
/// at the candidate value and stamped), every declared-manual line is
/// written as the candidate's zero and stays the owner's. The same
/// [`LineDecision`] shape as [`reconcile`], so the report reads identically
/// whether a worksheet was created or refreshed; `stored` is zero (there was
/// nothing), and the caller renders `from` as absent.
#[cfg(test)]
pub fn first_fill(candidate: &ScheduleEProperty) -> Vec<LineDecision> {
    first_fill_with(candidate, DECLARED_MANUAL)
}

/// [`first_fill`] over a worksheet whose hand lines are `hand` (see
/// [`reconcile_with`]).
pub fn first_fill_with(candidate: &ScheduleEProperty, hand: &[&str]) -> Vec<LineDecision> {
    candidate
        .lines()
        .into_iter()
        .map(|(line, value)| {
            let manual = hand.contains(&line);
            LineDecision {
                line,
                provenance: if manual {
                    LineProvenance::Manual
                } else {
                    LineProvenance::Machine
                },
                stored: Amount::ZERO,
                candidate: value,
                after: value,
                stamped: !manual,
            }
        })
        .collect()
}

#[cfg(test)]
mod reconcile_tests {
    use super::*;

    fn worksheet(rents: i64, repairs: i64, maintenance: i64) -> ScheduleEProperty {
        ScheduleEProperty {
            property: "Sample St 100".into(),
            rents: Amount::from_dollars(rents),
            repairs: Amount::from_dollars(repairs),
            maintenance: Amount::from_dollars(maintenance),
            ..ScheduleEProperty::default()
        }
    }

    fn decision<'a>(decisions: &'a [LineDecision], line: &str) -> &'a LineDecision {
        decisions.iter().find(|d| d.line == line).expect(line)
    }

    fn stamps_for(w: &ScheduleEProperty) -> LineStamps {
        machine_lines(w)
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect()
    }

    /// Case 1 — MACHINE: a stored line still equal to its stamp is the
    /// machine's own, so it refreshes to the candidate and is re-stamped.
    #[test]
    fn a_line_equal_to_its_stamp_is_the_machines_and_refreshes() {
        let stored = worksheet(4000, 460, 0);
        let stamps = stamps_for(&stored);
        let fresh = worksheet(4000, 820, 0);
        let d = reconcile(&stored, Some(&stamps), &fresh, Handover::OwnStampOnly);
        let repairs = decision(&d, "repairs");
        assert_eq!(repairs.provenance, LineProvenance::Machine);
        assert_eq!(repairs.after, Amount::from_dollars(820));
        assert!(repairs.changed() && repairs.stamped);
        // An unchanged machine line is still the machine's — re-stamped,
        // not changed.
        let rents = decision(&d, "rents");
        assert_eq!(rents.provenance, LineProvenance::Machine);
        assert!(!rents.changed() && rents.stamped);
    }

    /// Case 2 — OWNER-EDITED: a stored line that drifted from its stamp was
    /// edited by the owner since; it is kept, unstamped, with the candidate
    /// visible beside it.
    #[test]
    fn a_line_that_drifted_from_its_stamp_is_owner_edited_and_kept() {
        let machine_wrote = worksheet(4000, 460, 0);
        let stamps = stamps_for(&machine_wrote);
        let stored = worksheet(4100, 460, 0); // the owner bumped rents
        let fresh = worksheet(4200, 820, 0);
        let d = reconcile(&stored, Some(&stamps), &fresh, Handover::OwnStampOnly);
        let rents = decision(&d, "rents");
        assert_eq!(rents.provenance, LineProvenance::OwnerEdited);
        assert_eq!(rents.after, Amount::from_dollars(4100));
        assert_eq!(rents.candidate, Amount::from_dollars(4200));
        assert!(!rents.changed() && !rents.stamped);
        // The other machine line is untouched by the owner's edit: refreshed.
        assert_eq!(decision(&d, "repairs").provenance, LineProvenance::Machine);
        assert_eq!(decision(&d, "repairs").after, Amount::from_dollars(820));
    }

    /// Case 3 — MANUAL: a declared-manual line is never touched, even under
    /// the explicit adopt, and never stamped.
    #[test]
    fn a_declared_manual_line_is_never_touched_even_when_adopting() {
        let stored = worksheet(4000, 460, 350);
        let stamps = stamps_for(&stored);
        let fresh = worksheet(4000, 820, 0);
        for handover in [Handover::OwnStampOnly, Handover::AdoptMachineLines] {
            let d = reconcile(&stored, Some(&stamps), &fresh, handover);
            let m = decision(&d, "maintenance");
            assert_eq!(m.provenance, LineProvenance::Manual);
            assert_eq!(m.after, Amount::from_dollars(350));
            assert!(!m.changed() && !m.stamped);
            for line in DECLARED_MANUAL {
                assert_eq!(decision(&d, line).provenance, LineProvenance::Manual);
            }
        }
    }

    /// Case 4 — UNSTAMPED: a worksheet with no line stamps (pre-existing or
    /// hand-built) is the owner's: kept as-is by default, every machine line
    /// handed to the machine only under the explicit adopt.
    #[test]
    fn an_unstamped_worksheet_is_kept_unless_explicitly_adopted() {
        let stored = worksheet(4000, 460, 350);
        let fresh = worksheet(4200, 820, 0);
        let kept = reconcile(&stored, None, &fresh, Handover::OwnStampOnly);
        assert!(kept
            .iter()
            .filter(|d| !DECLARED_MANUAL.contains(&d.line))
            .all(|d| d.provenance == LineProvenance::Unstamped && !d.changed() && !d.stamped));
        // A stamps map that lacks one line leaves THAT line unstamped.
        let mut partial = stamps_for(&stored);
        partial.remove("repairs");
        let d = reconcile(&stored, Some(&partial), &fresh, Handover::OwnStampOnly);
        assert_eq!(
            decision(&d, "repairs").provenance,
            LineProvenance::Unstamped
        );
        assert_eq!(decision(&d, "rents").provenance, LineProvenance::Machine);

        // The one-shot handover: every machine line takes the candidate and
        // is stamped; the manual line survives.
        let adopted = reconcile(&stored, None, &fresh, Handover::AdoptMachineLines);
        assert_eq!(
            decision(&adopted, "rents").after,
            Amount::from_dollars(4200)
        );
        assert_eq!(
            decision(&adopted, "repairs").after,
            Amount::from_dollars(820)
        );
        assert!(adopted
            .iter()
            .filter(|d| !DECLARED_MANUAL.contains(&d.line))
            .all(|d| d.stamped && d.provenance == LineProvenance::Unstamped));
        assert_eq!(
            decision(&adopted, "maintenance").after,
            Amount::from_dollars(350)
        );
        // Adopt also overrides an owner edit — deliberately, it is the
        // explicit "the machine lines are the machine's" reset.
        let stamps = stamps_for(&worksheet(3000, 460, 0));
        let d = reconcile(&stored, Some(&stamps), &fresh, Handover::AdoptMachineLines);
        assert_eq!(
            decision(&d, "rents").provenance,
            LineProvenance::OwnerEdited
        );
        assert_eq!(decision(&d, "rents").after, Amount::from_dollars(4200));
        assert!(decision(&d, "rents").stamped);
    }

    /// A first fill: every machine line is the machine's from the start
    /// (stamped at the candidate value), every declared-manual line the
    /// owner's — the core names the case, not the command layer.
    #[test]
    fn a_first_fill_owns_every_machine_line_from_the_start() {
        let fresh = worksheet(4200, 820, 0);
        let d = first_fill(&fresh);
        assert_eq!(d.len(), fresh.lines().len());
        for x in &d {
            let manual = DECLARED_MANUAL.contains(&x.line);
            let expected = if manual {
                LineProvenance::Manual
            } else {
                LineProvenance::Machine
            };
            assert_eq!(x.provenance, expected, "{}", x.line);
            assert_eq!(x.stamped, !manual, "{}", x.line);
            assert_eq!(x.stored, Amount::ZERO);
            assert_eq!(x.after, x.candidate);
        }
        assert_eq!(decision(&d, "rents").after, Amount::from_dollars(4200));
        // The stamped set is exactly the machine lines, in order.
        let stamped: Vec<&str> = d.iter().filter(|x| x.stamped).map(|x| x.line).collect();
        let machine: Vec<&str> = machine_lines(&fresh).iter().map(|(k, _)| *k).collect();
        assert_eq!(stamped, machine);
    }

    /// Every worksheet line gets exactly one decision, in worksheet order —
    /// the DTO lists the whole picture, machine and manual alike.
    #[test]
    fn every_line_is_decided_exactly_once() {
        let stored = worksheet(1, 2, 3);
        let d = reconcile(&stored, None, &stored, Handover::OwnStampOnly);
        let lines: Vec<&str> = d.iter().map(|x| x.line).collect();
        let expected: Vec<&str> = stored.lines().iter().map(|(k, _)| *k).collect();
        assert_eq!(lines, expected);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(kind: OwnerRowKind, description: &str, dollars: i64) -> OwnerRow {
        OwnerRow {
            date: "2026-03-01".into(),
            kind,
            description: description.into(),
            property_id: "1".into(),
            property: "Sample St 100".into(),
            amount: Amount::from_dollars(dollars),
        }
    }

    fn loan(escrow_disbursement: bool, description: &str, interest: i64, escrow: i64) -> LoanRow {
        LoanRow {
            date: "2026-03-05".into(),
            escrow_disbursement,
            description: description.into(),
            interest: Amount::from_dollars(interest),
            escrow: Amount::from_dollars(escrow),
        }
    }

    /// A fully synthetic, internally consistent feed (both cross-checks pass).
    fn inputs() -> RentalInputs {
        RentalInputs {
            owner_rows: vec![
                owner(OwnerRowKind::CashIn, "Rent Income - March", 2000),
                owner(OwnerRowKind::CashIn, "Rent Income - April", 2000),
                owner(OwnerRowKind::CashOut, "Management Fees for 03/2026", 200),
                owner(OwnerRowKind::CashOut, "Replace smoke detectors", 150),
                owner(OwnerRowKind::CashOut, "Renewal Fee", 100),
                owner(
                    OwnerRowKind::Disbursement,
                    "Owner payment for 03/2026",
                    1700,
                ),
            ],
            owner_totals: OwnerTotals {
                cash_in: Amount::from_dollars(4000),
                cash_out: Amount::from_dollars(450),
            },
            loan_rows: vec![
                loan(false, "Payment", 800, 300),
                loan(false, "Payment", 800, 300),
                loan(true, "County Taxes", 0, -1200),
                loan(true, "Homeowners Insurance Premium", 0, -400),
                loan(true, "Mortgage Insurance Disbursement", 0, -100),
                loan(true, "Escrow Refund", 0, -50),
            ],
            ytd_interest_paid: Amount::from_dollars(1600),
        }
    }

    #[test]
    fn assembles_the_complete_worksheet_with_gross_rents_not_net_draws() {
        let c = assemble(&inputs()).expect("a consistent feed assembles");
        assert_eq!(c.worksheet.property, "Sample St 100");
        // GROSS rents (4000), never rents minus the 1700 owner draw.
        assert_eq!(c.worksheet.rents, Amount::from_dollars(4000));
        assert_eq!(c.worksheet.mortgage_interest, Amount::from_dollars(1600));
        assert_eq!(c.worksheet.property_tax, Amount::from_dollars(1200));
        // Hazard insurance only — MI (lender protection) has its own line,
        // never pooled into `insurance` or `other`.
        assert_eq!(c.worksheet.insurance, Amount::from_dollars(400));
        assert_eq!(c.worksheet.mortgage_insurance, Amount::from_dollars(100));
        assert_eq!(c.worksheet.management, Amount::from_dollars(200));
        assert_eq!(c.worksheet.repairs, Amount::from_dollars(150));
        // other = the uncategorized Renewal Fee (100) alone.
        assert_eq!(c.worksheet.other, Amount::from_dollars(100));
        assert_eq!(c.worksheet.depreciation, Amount::ZERO);
        assert_eq!(c.net_before_depreciation(), Amount::from_dollars(250));
        // The exclusions and the declared-manual line are all narrated.
        let joined = c.notes_for(0, 0).join("\n");
        assert!(joined.contains("owner draw(s) excluded"), "{joined}");
        assert!(joined.contains("Escrow Refund"), "{joined}");
        assert!(joined.contains("Renewal Fee"), "{joined}");
        assert!(
            joined.contains("depreciation is declared-manual"),
            "{joined}"
        );
    }

    #[test]
    fn an_unrecognized_income_row_refuses_the_worksheet() {
        // Fail closed on income: an unknown cash-in might not be rent, and
        // either guess corrupts gross rents.
        let mut i = inputs();
        i.owner_rows
            .push(owner(OwnerRowKind::CashIn, "Mystery credit", 500));
        i.owner_totals.cash_in = Amount::from_dollars(4500);
        let refusals = assemble(&i).expect_err("must refuse");
        assert!(
            refusals.iter().any(|r| r.contains("Mystery credit")),
            "{refusals:?}"
        );
        // A deposit/contribution is recognized as NOT income: excluded with a
        // note, no refusal, and rents unchanged.
        let mut i = inputs();
        i.owner_rows
            .push(owner(OwnerRowKind::CashIn, "Security Deposit", 2000));
        i.owner_totals.cash_in = Amount::from_dollars(6000);
        let c = assemble(&i).expect("a recognized non-income row is excluded");
        assert_eq!(c.worksheet.rents, Amount::from_dollars(4000));
        assert!(c.notes.iter().any(|n| n.contains("Security Deposit")));
    }

    #[test]
    fn an_unrecognized_escrow_disbursement_refuses_the_worksheet() {
        let mut i = inputs();
        i.loan_rows.push(loan(true, "Special Assessment", 0, -300));
        let refusals = assemble(&i).expect_err("must refuse");
        assert!(
            refusals.iter().any(|r| r.contains("Special Assessment")),
            "{refusals:?}"
        );
    }

    #[test]
    fn a_truncated_owner_ledger_is_refused_by_the_totals_cross_check() {
        // Drop a rent row while the provider's own period total still counts
        // it — exactly what a paginated/truncated read looks like.
        let mut i = inputs();
        i.owner_rows.remove(0);
        let refusals = assemble(&i).expect_err("must refuse");
        assert!(
            refusals
                .iter()
                .any(|r| r.contains("truncated") && r.contains("cash-in")),
            "{refusals:?}"
        );
    }

    #[test]
    fn a_truncated_loan_ledger_is_refused_by_the_ytd_interest_cross_check() {
        // The servicer says 2400 YTD but the ledger rows only carry 1600 —
        // the window dropped a month, so escrow-fed lines can't be trusted.
        let mut i = inputs();
        i.ytd_interest_paid = Amount::from_dollars(2400);
        let refusals = assemble(&i).expect_err("must refuse");
        assert!(refusals.iter().any(|r| r.contains("YTD")), "{refusals:?}");
        // Within the five-cent tolerance (float-drift, not truncation) passes.
        let mut i = inputs();
        i.ytd_interest_paid = Amount::from_cents(160_003);
        assert!(assemble(&i).is_ok());
    }

    #[test]
    fn a_multi_property_ledger_is_refused() {
        let mut i = inputs();
        let mut second = owner(OwnerRowKind::CashIn, "Rent Income", 1000);
        second.property_id = "2".into();
        i.owner_rows.push(second);
        i.owner_totals.cash_in = Amount::from_dollars(5000);
        let refusals = assemble(&i).expect_err("must refuse");
        assert!(
            refusals.iter().any(|r| r.contains("2 properties")),
            "{refusals:?}"
        );
    }

    #[test]
    fn a_year_with_no_activity_refuses_rather_than_writing_zeros() {
        let i = RentalInputs {
            owner_rows: Vec::new(),
            owner_totals: OwnerTotals {
                cash_in: Amount::ZERO,
                cash_out: Amount::ZERO,
            },
            loan_rows: Vec::new(),
            ytd_interest_paid: Amount::ZERO,
        };
        let refusals = assemble(&i).expect_err("must refuse");
        assert!(
            refusals.iter().any(|r| r.contains("nothing to fill")),
            "{refusals:?}"
        );
    }

    #[test]
    fn a_large_repair_gets_the_capitalization_note_but_still_assembles() {
        let mut i = inputs();
        i.owner_rows
            .push(owner(OwnerRowKind::CashOut, "Replace roof", 9000));
        i.owner_totals.cash_out = Amount::from_dollars(9450);
        let c = assemble(&i).expect("assembles — the note asks, the line still fills");
        assert_eq!(c.worksheet.repairs, Amount::from_dollars(9150));
        assert!(c
            .notes
            .iter()
            .any(|n| n.contains("capital improvement") && n.contains("Replace roof")));
    }

    #[test]
    fn the_candidate_accessors_stay_true_under_a_nonzero_depreciation() {
        // Today's assembler always sets depreciation to zero, but the
        // accessors' NAMES must hold for any worksheet (a future
        // depreciation-from-basis assembler must not silently change what
        // they report): expenses() excludes depreciation, and
        // net_before_depreciation() adds it back out of the worksheet net.
        let mut c = assemble(&inputs()).expect("assembles");
        let (expenses, net_before) = (c.expenses(), c.net_before_depreciation());
        c.worksheet.depreciation = Amount::from_dollars(3000);
        assert_eq!(c.expenses(), expenses);
        assert_eq!(c.net_before_depreciation(), net_before);
        // The worksheet's own net DOES move — depreciation is a real line.
        assert_eq!(c.worksheet.net(), net_before - Amount::from_dollars(3000));
    }

    #[test]
    fn refusals_accumulate_rather_than_stopping_at_the_first() {
        let mut i = inputs();
        i.owner_rows
            .push(owner(OwnerRowKind::CashIn, "Mystery credit", 500));
        i.loan_rows.push(loan(true, "Special Assessment", 0, -300));
        let refusals = assemble(&i).expect_err("must refuse");
        // The unknown income row, the unknown escrow row, AND the now-broken
        // cash-in cross-check are all named.
        assert!(refusals.len() >= 3, "{refusals:?}");
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;

    fn row(id: &str, display: &str, kind: OwnerRowKind, desc: &str, dollars: i64) -> OwnerRow {
        OwnerRow {
            date: "2026-03-01".into(),
            kind,
            description: desc.into(),
            property_id: id.into(),
            property: display.into(),
            amount: Amount::from_dollars(dollars),
        }
    }

    /// A synthetic two-property owner ledger: `Sample St 100` (id 1) and
    /// `Example Ave 7` (id 2), each with rent and an expense, plus draws.
    fn ledger() -> (Vec<OwnerRow>, OwnerTotals) {
        let rows = vec![
            row(
                "1",
                "Sample St 100",
                OwnerRowKind::CashIn,
                "Rent Income",
                2000,
            ),
            row(
                "1",
                "Sample St 100",
                OwnerRowKind::CashOut,
                "Management Fees",
                200,
            ),
            row(
                "2",
                "Example Ave 7",
                OwnerRowKind::CashIn,
                "Rent Income",
                1500,
            ),
            row(
                "2",
                "Example Ave 7",
                OwnerRowKind::CashOut,
                "Paint touch-up",
                250,
            ),
            row(
                "2",
                "Example Ave 7",
                OwnerRowKind::Disbursement,
                "Owner payment",
                1250,
            ),
        ];
        let totals = OwnerTotals {
            cash_in: Amount::from_dollars(3500),
            cash_out: Amount::from_dollars(450),
        };
        (rows, totals)
    }

    fn loan_rows() -> (Vec<LoanRow>, Amount) {
        (
            vec![LoanRow {
                date: "2026-03-05".into(),
                escrow_disbursement: false,
                description: "Payment".into(),
                interest: Amount::from_dollars(800),
                escrow: Amount::ZERO,
            }],
            Amount::from_dollars(800),
        )
    }

    fn feed(key: &str, loan: bool) -> PropertyFeed {
        PropertyFeed {
            key: key.into(),
            loan: loan.then(loan_rows),
        }
    }

    fn ready(r: &Routed) -> &PropertyInputs {
        match r {
            Routed::Ready(p) => p,
            other => panic!("not ready: {other:?}"),
        }
    }

    #[test]
    fn a_key_names_a_property_by_portal_id_or_whole_address_tokens() {
        assert!(property_matches("1", "1", "Sample St 100"));
        assert!(property_matches(" 1 ", "1", "Sample St 100"));
        assert!(property_matches("sample", "1", "Sample St 100"));
        assert!(property_matches("100 sample", "1", "Sample St 100"));
        assert!(property_matches("Sample St. 100", "1", "Sample St 100"));
        // Tokens are whole: a fragment names nothing.
        assert!(!property_matches("samp", "1", "Sample St 100"));
        assert!(!property_matches("2", "1", "Sample St 100"));
        assert!(!property_matches("", "1", "Sample St 100"));
    }

    #[test]
    fn rows_route_to_their_property_and_the_loan_to_its_group() {
        let (rows, totals) = ledger();
        let r = route(
            &rows,
            totals,
            &[feed("1", true), feed("example ave", false)],
        )
        .unwrap();
        assert_eq!(r.properties.len(), 2);
        let a = ready(&r.properties[0].1);
        assert_eq!(a.inputs.owner_rows.len(), 2);
        assert!(a.loan_fed);
        assert_eq!(a.inputs.ytd_interest_paid, Amount::from_dollars(800));
        let b = ready(&r.properties[1].1);
        assert_eq!(b.inputs.owner_rows.len(), 3);
        assert!(!b.loan_fed);
        assert!(b.inputs.loan_rows.is_empty());
        // Each property's own totals are its rows' sums.
        assert_eq!(b.inputs.owner_totals.cash_in, Amount::from_dollars(1500));

        // Assembled: the loan-free worksheet carries its key, no interest,
        // the loan lines among its hand lines, and a note naming them.
        let c = assemble_property(b).unwrap();
        assert_eq!(c.worksheet.key, "example ave");
        assert_eq!(c.worksheet.property, "Example Ave 7");
        assert_eq!(c.worksheet.rents, Amount::from_dollars(1500));
        assert_eq!(c.worksheet.repairs, Amount::from_dollars(250));
        assert_eq!(c.worksheet.mortgage_interest, Amount::ZERO);
        assert!(!c.loan_fed);
        assert!(c.hand_lines().contains(&"property_tax"));
        assert!(c
            .notes
            .iter()
            .any(|n| n.contains("no loan ledger is keyed")));
        assert!(c
            .notes_for(0, 1)
            .iter()
            .any(|n| n.contains("schedule_e.1.assets")));
        let a = assemble_property(a).unwrap();
        assert_eq!(a.worksheet.mortgage_interest, Amount::from_dollars(800));
        assert_eq!(a.hand_lines(), DECLARED_MANUAL.to_vec());
    }

    #[test]
    fn routing_refuses_rather_than_guess() {
        let (rows, totals) = ledger();
        // A ledger property no key names.
        let err = route(&rows, totals, &[feed("1", true)]).unwrap_err();
        assert!(
            err.iter()
                .any(|e| e.contains("Example Ave 7") && e.contains("--property 2")),
            "{err:?}"
        );
        // A property two keys name.
        let err = route(
            &rows,
            totals,
            &[feed("2", false), feed("example", false), feed("1", true)],
        )
        .unwrap_err();
        assert!(
            err.iter().any(|e| e.contains("more than one property key")),
            "{err:?}"
        );
        // A key naming two properties (`st`? no — a shared token).
        let mut both = rows.clone();
        both[2].property = "Example St 7".into();
        both[3].property = "Example St 7".into();
        both[4].property = "Example St 7".into();
        let err = route(&both, totals, &[feed("st", false)]).unwrap_err();
        assert!(
            err.iter().any(|e| e.contains("names 2 properties")),
            "{err:?}"
        );
        // The portfolio totals still guard against a truncated read.
        let short = OwnerTotals {
            cash_in: Amount::from_dollars(9999),
            ..totals
        };
        let err = route(&rows, short, &[feed("1", true), feed("2", false)]).unwrap_err();
        assert!(err.iter().any(|e| e.contains("truncated")), "{err:?}");
        // A non-draw row with no property cannot be routed.
        let mut orphan = rows.clone();
        orphan.push(row("", "", OwnerRowKind::CashIn, "Rent Income", 100));
        let t = OwnerTotals {
            cash_in: Amount::from_dollars(3600),
            ..totals
        };
        let err = route(&orphan, t, &[feed("1", true), feed("2", false)]).unwrap_err();
        assert!(
            err.iter().any(|e| e.contains("carries no property")),
            "{err:?}"
        );
    }

    #[test]
    fn a_draw_without_a_property_is_dropped_and_an_idle_group_is_left_alone() {
        let (mut rows, totals) = ledger();
        rows.push(row(
            "",
            "",
            OwnerRowKind::Disbursement,
            "Owner payment",
            500,
        ));
        let r = route(
            &rows,
            totals,
            &[feed("1", false), feed("2", false), feed("3", false)],
        )
        .unwrap();
        assert!(r.notes.iter().any(|n| n.contains("1 owner draw(s)")));
        assert!(matches!(r.properties[2].1, Routed::Idle));
        // A loan with activity but no rents routed to its property: refused —
        // a loan-only worksheet would understate income.
        let r = route(
            &rows,
            totals,
            &[feed("1", false), feed("2", false), feed("3", true)],
        )
        .unwrap();
        assert!(matches!(&r.properties[2].1, Routed::Refused(n) if n[0].contains("rents source")));
    }

    #[test]
    fn hand_lines_are_never_refreshed_or_stamped() {
        let stored = ScheduleEProperty {
            rents: Amount::from_dollars(1000),
            property_tax: Amount::from_dollars(900),
            ..ScheduleEProperty::default()
        };
        let fresh = ScheduleEProperty {
            rents: Amount::from_dollars(1200),
            ..ScheduleEProperty::default()
        };
        let mut hand: Vec<&str> = DECLARED_MANUAL.to_vec();
        hand.extend(LOAN_LINES);
        let d = reconcile_with(&stored, None, &fresh, Handover::AdoptMachineLines, &hand);
        let tax = d.iter().find(|x| x.line == "property_tax").unwrap();
        assert_eq!(tax.provenance, LineProvenance::Manual);
        assert_eq!(tax.after, Amount::from_dollars(900));
        assert!(!tax.stamped);
        let rents = d.iter().find(|x| x.line == "rents").unwrap();
        assert_eq!(rents.after, Amount::from_dollars(1200));
        let first = first_fill_with(&fresh, &hand);
        assert!(
            !first
                .iter()
                .find(|x| x.line == "mortgage_interest")
                .unwrap()
                .stamped
        );
    }
}
