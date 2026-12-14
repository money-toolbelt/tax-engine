//! tax-core: the tax estimate engine as pure computation.
//!
//! No filesystem, network, processes, clocks or threads: every input arrives
//! as data (the data contract's JSON files), and every output is a DTO. That
//! is what lets the same crate run natively in the collector and as
//! WebAssembly in the portal.

pub mod params;
