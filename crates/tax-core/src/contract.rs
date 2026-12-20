//! The **option contract identity** — one home for the canonical key every
//! surface matches option lots and trades on: `ROOT YYYY-MM-DD call|put
//! STRIKE`. The trades lifts build it (rhd legs, schw/alp OCC symbols), the
//! positions store keys held option lots with it, and the loss-harvest
//! screen reads a lot's expiry back out of it — all through [`ContractId`],
//! so the format is written and read in one place.

use std::fmt;

/// Call or put — the only two kinds a [`ContractId`] can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OptionKind {
    Call,
    Put,
}

impl OptionKind {
    /// Case-insensitive `call` / `put`; anything else is not a kind.
    fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "call" => Some(OptionKind::Call),
            "put" => Some(OptionKind::Put),
            _ => None,
        }
    }
}

impl fmt::Display for OptionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            OptionKind::Call => "call",
            OptionKind::Put => "put",
        })
    }
}

/// A validated option contract identity. Only [`ContractId::new`] and
/// [`ContractId::parse`] construct one, and both check the same rules, so
/// `parse(&id.to_string()) == Some(id)` holds for every value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractId {
    root: String,
    expiry: String,
    kind: OptionKind,
    strike: String,
}

impl ContractId {
    /// `None` unless the root is non-empty, the expiry is an ISO date, the
    /// kind is call/put and the strike is non-empty without whitespace.
    pub(crate) fn new(root: &str, expiry: &str, kind: &str, strike: &str) -> Option<Self> {
        let strike = normalize_strike(strike);
        let root_ok = !root.is_empty() && root.trim() == root;
        let strike_ok = !strike.is_empty() && !strike.contains(char::is_whitespace);
        (root_ok && strike_ok && is_iso_date(expiry)).then_some(())?;
        Some(ContractId {
            root: root.to_string(),
            expiry: expiry.to_string(),
            kind: OptionKind::parse(kind)?,
            strike,
        })
    }

    /// Read a canonical key back: `None` for anything that is not one — an
    /// equity symbol, a multi-leg strategy key, a key whose expiry is not an
    /// ISO date or whose type is not call/put.
    pub fn parse(key: &str) -> Option<Self> {
        let mut parts = key.rsplitn(4, ' ');
        let (strike, kind, expiry, root) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        // The key is lowercase; an uppercase kind is not a canonical key.
        if kind != kind.to_ascii_lowercase() {
            return None;
        }
        ContractId::new(root, expiry, kind, strike)
    }

    /// The expiry date, `YYYY-MM-DD`.
    pub fn expiry(&self) -> &str {
        &self.expiry
    }

    /// A call (`true`) or a put.
    pub(crate) fn is_call(&self) -> bool {
        self.kind == OptionKind::Call
    }

    /// The strike in cents, a fraction of a cent dropped; `None` when the
    /// strike is not a decimal number.
    pub(crate) fn strike_cents(&self) -> Option<i64> {
        let (whole, fraction) = self.strike.split_once('.').unwrap_or((&self.strike, ""));
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(whole) || !(fraction.is_empty() || digits(fraction)) {
            return None;
        }
        let cents: String = fraction.chars().chain("00".chars()).take(2).collect();
        whole
            .parse::<i64>()
            .ok()?
            .checked_mul(100)?
            .checked_add(cents.parse::<i64>().ok()?)
    }

    /// The underlying's root (`XYZ`, or an adjusted contract's `XYZ1`).
    pub(crate) fn root(&self) -> &str {
        &self.root
    }

    pub(crate) fn kind(&self) -> OptionKind {
        self.kind
    }

    /// The normalized strike text (`570.00`, `7.505`).
    pub(crate) fn strike(&self) -> &str {
        &self.strike
    }

    /// The contract a whole-number forward split of `n` for 1 makes of this
    /// one: on `root`, the strike divided by `n` and rounded to the nearest
    /// thousandth, as the OCC adjusts a standard contract. `None` when the
    /// strike has more precision than a thousandth or `n` is not above 1.
    pub(crate) fn split_forward(&self, root: &str, n: i64) -> Option<ContractId> {
        if n < 2 {
            return None;
        }
        let (int, frac) = self.strike.split_once('.').unwrap_or((&self.strike, ""));
        if frac.len() > 3 {
            return None;
        }
        let thousandths: i64 = format!("{int}{frac:0<3}").parse().ok()?;
        let adjusted = (thousandths + n / 2) / n;
        let strike = format!("{}.{:03}", adjusted / 1000, adjusted % 1000);
        ContractId::new(root, &self.expiry, &self.kind.to_string(), &strike)
    }
}

fn is_iso_date(s: &str) -> bool {
    s.len() == 10
        && s.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

impl fmt::Display for ContractId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {} {}",
            self.root, self.expiry, self.kind, self.strike
        )
    }
}

/// The canonical cross-brokerage option contract identity — the ONE builder
/// every lift calls, so the same contract keys BYTE-IDENTICALLY at every
/// broker (the invariant wash-sale matching and pair keys rest on):
/// `ROOT YYYY-MM-DD call|put STRIKE`, with the type lowercased and the
/// strike normalized (trailing fraction zeros trimmed, at least two decimal
/// places — "570", "570.0000" and OCC thousandths 00570000 all key as
/// "570.00").
pub fn contract_key(root: &str, expiry: &str, opt_type: &str, strike: &str) -> String {
    match ContractId::new(root, expiry, opt_type, strike) {
        Some(id) => id.to_string(),
        // A leg missing a piece (`?`) still keys consistently for its own
        // provider, in the same layout — it just never parses back as a
        // contract, so no expiry is read out of it.
        None => format!(
            "{root} {expiry} {} {}",
            opt_type.to_ascii_lowercase(),
            normalize_strike(strike)
        ),
    }
}

/// Canonical strike text: digits[.digits] with trailing fraction zeros
/// trimmed and at least two decimals; anything unparseable passes through
/// verbatim (it still keys consistently for that provider, just not across).
fn normalize_strike(raw: &str) -> String {
    let (int, frac) = match raw.split_once('.') {
        Some((i, f)) => (i, f),
        None => (raw, ""),
    };
    if int.is_empty()
        || !int.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
    {
        return raw.to_string();
    }
    let trimmed = frac.trim_end_matches('0');
    let frac = if trimmed.len() < 2 {
        format!("{trimmed:0<2}")
    } else {
        trimmed.to_string()
    };
    format!("{int}.{frac}")
}

/// Normalize a Schwab OCC-style option symbol (`ROOT  YYMMDDC00000000`,
/// root space-padded, strike in thousandths) into the SAME canonical contract
/// identity the rhd option lift builds (`ROOT YYYY-MM-DD call|put STRIKE`),
/// returning the expiry alongside. This is what makes wash-sale matching and
/// contract pairing work ACROSS brokerages — the same contract at two
/// brokers must key alike — and it gives option lots an expiry for the
/// unresolved-options rail. A symbol that is not OCC-shaped (every equity)
/// passes through verbatim with no expiry. Generic over the OCC tail, so
/// both padded (schw) and unpadded (alp) forms parse; `Some(expiry)` is the
/// CONTRACT for "this is an option" — the alp lift's 100-share multiplier
/// rides on it, so a change here is a money change there. Century note: OCC years are
/// two-digit; listed options never date beyond a few years out, so 20xx is
/// the only live reading.
pub fn normalize_occ_symbol(symbol: &str) -> (String, Option<String>) {
    let s = symbol.trim_end();
    let fallback = (s.to_string(), None);
    // The offsets below are byte offsets into UNTRUSTED provider text — a
    // non-ASCII byte would make `split_at` panic mid-capture instead of
    // falling back like every other non-OCC shape does.
    if s.len() < 16 || !s.is_ascii() {
        return fallback;
    }
    let (head, tail) = s.split_at(s.len() - 15);
    let (date6, rest) = tail.split_at(6);
    let (cp, strike8) = rest.split_at(1);
    if !date6.chars().all(|c| c.is_ascii_digit())
        || !(cp == "C" || cp == "P")
        || !strike8.chars().all(|c| c.is_ascii_digit())
    {
        return fallback;
    }
    let root = head.trim_end();
    if root.is_empty() || !root.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ') {
        return fallback;
    }
    let expiry = format!("20{}-{}-{}", &date6[..2], &date6[2..4], &date6[4..6]);
    let thousandths: u64 = strike8.parse().unwrap_or(0);
    let strike = if thousandths.is_multiple_of(10) {
        format!("{}.{:02}", thousandths / 1000, (thousandths % 1000) / 10)
    } else {
        format!("{}.{:03}", thousandths / 1000, thousandths % 1000)
    };
    let opt_type = if cp == "C" { "call" } else { "put" };
    (contract_key(root, &expiry, opt_type, &strike), Some(expiry))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4-for-1 split makes a 570 call a 142.50 one; a strike that does
    /// not divide evenly rounds to the nearest thousandth.
    #[test]
    fn a_forward_split_divides_the_strike() {
        let id = ContractId::parse("XYZ 2026-09-18 call 570.00").unwrap();
        let split = id.split_forward("XYZ", 4).unwrap();
        assert_eq!(split.to_string(), "XYZ 2026-09-18 call 142.50");
        assert_eq!(split.expiry(), "2026-09-18");
        let odd = ContractId::parse("XYZ 2026-09-18 put 10.00").unwrap();
        assert_eq!(
            odd.split_forward("XYZN", 3).unwrap().to_string(),
            "XYZN 2026-09-18 put 3.333"
        );
        assert!(id.split_forward("XYZ", 1).is_none());
    }

    #[test]
    fn a_parsed_key_gives_its_kind_and_strike_in_cents() {
        let id = ContractId::parse("SAMPL 2026-03-20 call 55.00").unwrap();
        assert!(id.is_call());
        assert_eq!(id.strike_cents(), Some(5_500));
        let id = ContractId::parse("SAMPL 2026-03-20 put 2.125").unwrap();
        assert!(!id.is_call());
        assert_eq!(id.strike_cents(), Some(212));
        assert_eq!(
            ContractId::parse("SAMPL 2026-03-20 put 7")
                .unwrap()
                .strike_cents(),
            Some(700)
        );
    }

    #[test]
    fn the_key_round_trips_through_parse() {
        let key = contract_key("SAMPL", "2026-11-20", "CALL", "8.0000");
        assert_eq!(key, "SAMPL 2026-11-20 call 8.00");
        let id = ContractId::parse(&key).unwrap();
        assert_eq!(id.expiry(), "2026-11-20");
        assert_eq!(id.to_string(), key);
        // The OCC path yields the same identity.
        assert_eq!(normalize_occ_symbol("SAMPL 261120C00008000").0, key);
    }

    /// Every constructible id round-trips; every invalid input is refused at
    /// construction rather than producing an id that cannot parse back.
    #[test]
    fn every_constructed_id_round_trips() {
        for root in ["SAMPL", "BRK.B", "X"] {
            for expiry in ["2026-11-20", "2027-01-15"] {
                for kind in ["call", "PUT", "Call"] {
                    for strike in ["8", "8.0000", "570.5", "7.505", "00012"] {
                        let id = ContractId::new(root, expiry, kind, strike).unwrap();
                        assert_eq!(ContractId::parse(&id.to_string()), Some(id.clone()));
                    }
                }
            }
        }
        assert!(ContractId::new("SAMPL", "2026-11-20", "straddle", "8").is_none());
        assert!(ContractId::new("SAMPL", "soon", "call", "8").is_none());
        assert!(ContractId::new("", "2026-11-20", "call", "8").is_none());
        assert!(ContractId::new("SAMPL", "2026-11-20", "call", "8 1").is_none());
        // The builder still keys an unclassifiable leg, in the same layout.
        assert_eq!(contract_key("SAMPL", "?", "?", "?"), "SAMPL ? ? ?");
    }

    #[test]
    fn parse_rejects_everything_that_is_not_a_contract_key() {
        for s in [
            "SAMPL",
            "SAMPL option",
            "SAMPL [SAMPL 2026-11-20 call 8.00 x1]",
            "SAMPL soon call 8.00",
            "SAMPL 2026-11-20 straddle 8.00",
            "SAMPL 2026/11/20 put 8.00",
        ] {
            assert!(ContractId::parse(s).is_none(), "{s}");
        }
    }
}
