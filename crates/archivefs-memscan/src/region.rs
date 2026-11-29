//! Memory regions and their per-field provenance.

/// Where a fact about a region came from. Nothing is trusted without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provenance {
    /// Observed from the running backend in this session.
    Measured,
    /// Read from the emulator's source code.
    Source,
    /// Supplied by a per-core profile whose check passed in this session.
    VerifiedProfile,
    /// Neither measured nor sourced. Must be checked before anything depends on it.
    Assumed,
    /// The backend does not report this field; the value is `Unknown`.
    NotReported,
}

/// A region attribute together with where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Attr<T> {
    pub value: T,
    pub provenance: Provenance,
}

impl<T> Attr<T> {
    pub const fn new(value: T, provenance: Provenance) -> Self {
        Self { value, provenance }
    }
}

/// Identifies a region within one backend session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegionId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryDomain {
    CpuBus,
    SystemRam,
    WorkRam,
    HighRam,
    VideoRam,
    Oam,
    CartRam,
    Io,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BankIdentity {
    /// The address always refers to the same memory.
    Fixed,
    /// A banked window. `selector_known` is true only when the backend (or a
    /// verified profile) says which bank was mapped when the bytes were read.
    Banked {
        selector_known: bool,
        bank: Option<u32>,
    },
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryKind {
    Ram,
    Rom,
    /// Memory-mapped I/O. Excluded from scans by default: its values are not game state.
    Mmio,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ByteOrder {
    Little,
    Big,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Writability {
    Yes,
    No,
    Unknown,
}

/// Whether a stage-1 result found in a region could ever be exported.
/// Phase 1 exports nothing; this records the blocker for later phases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Exportability {
    /// Nothing in the region's description blocks a later export.
    NotBlocked,
    /// The bank behind this address is not known.
    BankUnknown,
    /// The region is ROM or I/O, not RAM.
    NotRam,
    /// The region's kind is not known.
    KindUnknown,
}

/// One contiguous address range exposed by a backend.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Region {
    pub id: RegionId,
    /// First address, as the backend addresses it.
    pub start: u64,
    /// Length in bytes. Never zero for a region the engine accepts.
    pub len: u64,
    pub domain: Attr<MemoryDomain>,
    pub bank: Attr<BankIdentity>,
    pub kind: Attr<MemoryKind>,
    pub byte_order: Attr<ByteOrder>,
    pub writable: Attr<Writability>,
    /// The largest reply the backend gave inside this region, if observed.
    pub block_size: Option<u64>,
}

impl Region {
    /// A region of which only the address range is known.
    pub const fn unknown(id: RegionId, start: u64, len: u64) -> Self {
        Self {
            id,
            start,
            len,
            domain: Attr::new(MemoryDomain::Unknown, Provenance::NotReported),
            bank: Attr::new(BankIdentity::Unknown, Provenance::NotReported),
            kind: Attr::new(MemoryKind::Unknown, Provenance::NotReported),
            byte_order: Attr::new(ByteOrder::Unknown, Provenance::NotReported),
            writable: Attr::new(Writability::Unknown, Provenance::NotReported),
            block_size: None,
        }
    }

    /// One past the last address, or `None` if the range overflows `u64`.
    pub fn end(&self) -> Option<u64> {
        self.start.checked_add(self.len)
    }

    /// True when `[addr, addr + len)` lies entirely inside this region.
    pub fn contains_range(&self, addr: u64, len: u64) -> bool {
        match (self.end(), addr.checked_add(len)) {
            (Some(end), Some(range_end)) => addr >= self.start && range_end <= end,
            _ => false,
        }
    }

    /// Regions scanned when the caller does not choose: everything except I/O.
    pub fn is_scannable_by_default(&self) -> bool {
        self.kind.value != MemoryKind::Mmio
    }

    pub fn exportability(&self) -> Exportability {
        match self.bank.value {
            BankIdentity::Fixed
            | BankIdentity::Banked {
                selector_known: true,
                bank: Some(_),
            } => {}
            _ => return Exportability::BankUnknown,
        }
        match self.kind.value {
            MemoryKind::Ram => Exportability::NotBlocked,
            MemoryKind::Rom | MemoryKind::Mmio => Exportability::NotRam,
            MemoryKind::Unknown => Exportability::KindUnknown,
        }
    }
}
