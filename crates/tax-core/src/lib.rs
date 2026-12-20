//! tax-core: the tax estimate engine as pure computation.
//!
//! No filesystem, network, processes, clocks or threads: every input arrives
//! as data (the data contract's JSON files, through [`drive::DataRoot`]), and
//! every output is a DTO. That is what lets the same crate run natively in
//! the collector and as WebAssembly in the portal.
//!
//! The module tree keeps the predecessor's names (`estimate`, `store`,
//! `provenance`, …), so a change there ports here file by file.

pub mod accounts;
pub mod books;
pub mod brokerage;
pub mod capture_store;
pub mod cash;
pub mod commands;
pub mod contract;
pub mod core;
pub mod dates;
pub mod decisions;
pub mod drive;
pub mod due_dates;
pub mod error;
pub mod estimate;
pub mod export;
pub mod facts;
pub mod feed_warning;
pub mod figure_path;
pub mod income;
pub mod ira_positions;
pub mod money;
pub mod output;
pub mod params;
pub mod paystubs;
pub mod positions;
pub mod projections;
pub mod provenance;
pub mod rental;
pub mod stamps;
pub mod store;
pub mod trades;
