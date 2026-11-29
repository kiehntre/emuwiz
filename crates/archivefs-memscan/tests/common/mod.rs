#![allow(dead_code)]

use archivefs_memscan::testing::FakeBackend;
use archivefs_memscan::*;

pub fn id(name: &str) -> ContentIdentity {
    ContentIdentity {
        content_name: name.into(),
        content_crc32: Some(0x1234_5678),
    }
}

pub fn ram(id: u32, start: u64, len: u64, order: ByteOrder) -> Region {
    let mut r = Region::unknown(RegionId(id), start, len);
    r.kind = Attr::new(MemoryKind::Ram, Provenance::Measured);
    r.bank = Attr::new(BankIdentity::Fixed, Provenance::Measured);
    r.byte_order = Attr::new(order, Provenance::Measured);
    r
}

/// A 64 KiB little-endian RAM fake with zeroed memory.
pub fn fake64k() -> FakeBackend {
    FakeBackend::new(id("game"))
        .with_region(ram(0, 0, 0x10000, ByteOrder::Little), vec![0; 0x10000])
}

pub fn snap(b: &mut dyn MemoryBackend) -> Snapshot {
    let identity = b.identity().unwrap();
    take_snapshot(
        b,
        &identity,
        None,
        &SnapshotOptions::default(),
        &NoProgress,
        &Cancellation::new(),
    )
    .unwrap()
}

pub fn addrs(set: &CandidateSet) -> Vec<u64> {
    set.iter().map(|c| c.address).collect()
}

pub fn limits() -> CandidateLimits {
    CandidateLimits::default()
}

pub fn none() -> Cancellation {
    Cancellation::new()
}
