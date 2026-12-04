//! Result stages. Recorded separately and never merged.

/// How far a finding has been proven. Phase 1 reaches `AddressDiscovered`
/// only. A stage-1 result is never called a cheat, and nothing is portable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResultStage {
    /// A scan left this address. It is not known to control anything.
    AddressDiscovered,
    /// An approved write was made in a scratch state and read back.
    LiveWriteTested,
    /// The user saw the intended effect on screen.
    BehaviourVerified,
    /// The exported native cheat was installed and observed working.
    NativeExportVerified,
}

impl ResultStage {
    /// Wording for people. Deliberately never says "cheat" before stage 4.
    pub const fn label(self) -> &'static str {
        match self {
            Self::AddressDiscovered => "Address found (not tested)",
            Self::LiveWriteTested => "Change tested in a scratch copy",
            Self::BehaviourVerified => "Effect confirmed on screen",
            Self::NativeExportVerified => "Saved as a working emulator cheat",
        }
    }
}
