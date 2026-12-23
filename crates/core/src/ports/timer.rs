use crate::domain::errors::{OperationFailure, Result};
use crate::domain::models::Capability;
use crate::domain::paths::RawPath;
use crate::domain::timer::TimerUnits;

crate::string_enum!(UnitState {
    Written => "written",
    Removed => "removed",
    Absent => "absent",
    KeptForeign => "kept-foreign",
});

#[derive(Clone, Debug, PartialEq)]
pub struct TimerUnit {
    pub name: String,
    pub path: RawPath,
    pub state: UnitState,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TimerOutcome {
    pub capability: Capability,
    pub units: Vec<TimerUnit>,
    pub enabled: bool,
    pub refused: bool,
    pub failure: Option<OperationFailure>,
}

pub trait UserTimerPort: Send + Sync {
    fn install(&self, units: &TimerUnits) -> Result<TimerOutcome>;
    fn uninstall(&self) -> Result<TimerOutcome>;
}
