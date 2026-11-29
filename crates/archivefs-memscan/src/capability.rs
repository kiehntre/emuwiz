//! What a backend can do, as measured in this session.

/// The status of one capability. Only `Measured` may be relied on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CapabilityStatus {
    /// Observed working in this session.
    Measured,
    /// Not checked in this session. Treat as unavailable.
    Untested,
    /// Checked and refused, or deliberately not offered.
    Unsupported,
}

impl CapabilityStatus {
    pub const fn is_usable(self) -> bool {
        matches!(self, Self::Measured)
    }
}

/// Capabilities filled from a backend's probe, never from general knowledge
/// of an emulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Capabilities {
    pub scan: CapabilityStatus,
    pub pause: CapabilityStatus,
    pub frame_advance: CapabilityStatus,
    pub write: CapabilityStatus,
    pub freeze: CapabilityStatus,
    pub savestate: CapabilityStatus,
    pub export: CapabilityStatus,
    pub debugger: CapabilityStatus,
}

impl Capabilities {
    /// Nothing checked yet.
    pub const fn untested() -> Self {
        Self {
            scan: CapabilityStatus::Untested,
            pause: CapabilityStatus::Untested,
            frame_advance: CapabilityStatus::Untested,
            write: CapabilityStatus::Untested,
            freeze: CapabilityStatus::Untested,
            savestate: CapabilityStatus::Untested,
            export: CapabilityStatus::Untested,
            debugger: CapabilityStatus::Untested,
        }
    }
}
