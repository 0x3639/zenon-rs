//! The slot of a producer (`consensus.ProducerEvent`).

use std::time::SystemTime;

use zenon_common::types::Address;

/// One momentum-production slot of an election tick (`consensus.ProducerEvent`):
/// the pillar named `name`, producing from address `producer`, is expected to produce
/// exactly one momentum in the `BlockTime`-second window `[start_time, end_time)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProducerEvent {
    pub start_time: SystemTime,
    pub end_time: SystemTime,
    pub producer: Address,
    pub name: String,
}
