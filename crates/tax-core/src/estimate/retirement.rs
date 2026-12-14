//! Retirement contributions. Only the IRA owner is here yet: the scenario
//! model names it. The contribution limits, the deduction phase-outs and
//! the saver's credit arrive with the engine.

/// Whose IRA.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum IraOwner {
    Taxpayer,
    Spouse,
}

impl IraOwner {
    pub const BOTH: [IraOwner; 2] = [IraOwner::Taxpayer, IraOwner::Spouse];

    pub fn as_str(self) -> &'static str {
        match self {
            IraOwner::Taxpayer => "taxpayer",
            IraOwner::Spouse => "spouse",
        }
    }
}
