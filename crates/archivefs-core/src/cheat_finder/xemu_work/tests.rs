use std::io::{BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use archivefs_memscan::MemoryBackend;

use super::super::retroarch_stdin::session::Held;
use super::super::work_session::WorkSession;
use super::super::write::{Order, SessionState, Value, WriteKind, WriteRequest};
use super::super::write_op::WriteOutcome;
use super::super::xemu_backend::fake::{Machine, Monitor, ROBIN, World, load_xbe};
use super::{PROFILE_ID, TESTED_BUILDS, XemuWork};

const WAIT: Duration = Duration::from_secs(1);
/// Inside the Xbox write allowlist.
const GOLD: u32 = 0x0020_0000;
/// Where the pretend machine's game header is (as `World::new` loads it).
const HEADER: usize = 0x03a4_5000;

/// A pretend xemu GDB stub on a real Unix socket, behaving as measured:
/// connecting pauses the machine, `D` resumes it, closing without `D`
/// leaves it paused.
struct Stub {
    /// Writes are answered OK but not made (a misbehaving emulator).
    drop_writes: Arc<AtomicBool>,
    /// The graphics chip stands still (a frozen game).
    frozen: Arc<AtomicBool>,
    /// How many connections it has served.
    connections: Arc<AtomicUsize>,
    socket: PathBuf,
}

/// Where the pretend graphics chip starts: reads there count pictures.
const CHIP: usize = 0xFD00_0000;

fn serve(
    machine: Arc<Mutex<Machine>>,
    stream: UnixStream,
    drop_writes: &AtomicBool,
    frozen: &AtomicBool,
    pictures: &AtomicUsize,
) {
    machine.lock().unwrap().paused = true;
    let mut out = stream.try_clone().unwrap();
    let mut input = BufReader::new(stream);
    let mut byte = [0u8; 1];
    loop {
        // Skip acknowledgements up to the next packet.
        loop {
            if input.read(&mut byte).unwrap_or(0) == 0 {
                return;
            }
            if byte[0] == b'$' {
                break;
            }
        }
        let mut body = Vec::new();
        loop {
            if input.read(&mut byte).unwrap_or(0) == 0 {
                return;
            }
            if byte[0] == b'#' {
                break;
            }
            body.push(byte[0]);
        }
        let mut sum = [0u8; 2];
        if input.read_exact(&mut sum).is_err() {
            return;
        }
        let body = String::from_utf8(body).unwrap();
        let mut m = machine.lock().unwrap();
        let reply = if body.starts_with("qSupported") {
            "PacketSize=1000".to_string()
        } else if body == "Qqemu.PhyMemMode:1" {
            "OK".into()
        } else if body == "qqemu.PhyMemMode" {
            "1".into()
        } else if body == "D" || body == "D;1" {
            m.paused = false;
            "OK".into()
        } else if let Some(rest) = body.strip_prefix('m') {
            let (addr, len) = rest.split_once(',').unwrap();
            let addr = usize::from_str_radix(addr, 16).unwrap();
            let len = usize::from_str_radix(len, 16).unwrap();
            if addr >= CHIP {
                let n = match frozen.load(Ordering::SeqCst) {
                    true => 7,
                    false => pictures.fetch_add(1, Ordering::SeqCst),
                };
                vec![n as u8; len]
            } else {
                m.ram[addr..addr + len].to_vec()
            }
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
        } else if let Some(rest) = body.strip_prefix('M') {
            let (place, data) = rest.split_once(':').unwrap();
            let (addr, _) = place.split_once(',').unwrap();
            let addr = usize::from_str_radix(addr, 16).unwrap();
            if !drop_writes.load(Ordering::SeqCst) {
                for (n, pair) in data.as_bytes().chunks(2).enumerate() {
                    let text = std::str::from_utf8(pair).unwrap();
                    m.ram[addr + n] = u8::from_str_radix(text, 16).unwrap();
                }
            }
            "OK".into()
        } else {
            String::new()
        };
        drop(m);
        let sum = reply.bytes().fold(0u8, |s, b| s.wrapping_add(b));
        if out
            .write_all(format!("+${reply}#{sum:02x}").as_bytes())
            .is_err()
        {
            return;
        }
    }
}

impl Stub {
    fn start(world: &World) -> Self {
        let socket = world.folder.path().join("gdb.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let drop_writes = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(AtomicUsize::new(0));
        let frozen = Arc::new(AtomicBool::new(false));
        let pictures = AtomicUsize::new(0);
        let (machine, dropping, count, still) = (
            world.machine.clone(),
            drop_writes.clone(),
            connections.clone(),
            frozen.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                count.fetch_add(1, Ordering::SeqCst);
                serve(machine.clone(), stream, &dropping, &still, &pictures);
            }
        });
        Self {
            drop_writes,
            frozen,
            connections,
            socket,
        }
    }
}

fn rig(build: &str) -> (World, Stub, XemuWork<Monitor>) {
    let world = World::new();
    let stub = Stub::start(&world);
    let mut backend = world.backend(ROBIN);
    backend.probe().unwrap();
    let work = XemuWork::new(backend, stub.socket.clone(), build.into());
    (world, stub, work)
}

fn bound() -> (World, Stub, XemuWork<Monitor>) {
    let (world, stub, mut work) = rig(TESTED_BUILDS[0]);
    work.write_binding("session-1", PROFILE_ID).unwrap();
    (world, stub, work)
}

fn set(address: u32, value: Value) -> WriteRequest {
    WriteRequest {
        session: "session-1".into(),
        address,
        value,
        kind: WriteKind::SetOnce,
    }
}

fn once(work: &mut XemuWork<Monitor>, request: &WriteRequest) -> WriteOutcome {
    work.write_once(
        request,
        SessionState::Active,
        Some(Order::Little),
        &[],
        true,
        WAIT,
    )
}

fn u32le(value: u32) -> Value {
    Value::U32 {
        value,
        order: Order::Little,
    }
}

fn ram(world: &World, at: u32, len: usize) -> Vec<u8> {
    let at = at as usize;
    world.machine.lock().unwrap().ram[at..at + len].to_vec()
}

#[test]
fn a_change_is_written_read_back_and_the_machine_is_left_as_it_was() {
    let (world, _stub, mut work) = bound();
    world.machine.lock().unwrap().ram[GOLD as usize] = 45;
    // Running before: running after (the monitor resumed it).
    match once(&mut work, &set(GOLD, u32le(9999))) {
        WriteOutcome::Written(ok) => {
            assert_eq!(ok.before, [45, 0, 0, 0]);
            assert!(!ok.paused);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(ram(&world, GOLD, 4), 9999u32.to_le_bytes());
    assert!(!world.machine.lock().unwrap().paused);
    // Paused before: still paused after (the debugger never detached).
    work.memory().pause().unwrap();
    match once(&mut work, &set(GOLD, Value::U8(7))) {
        WriteOutcome::Written(ok) => assert!(ok.paused),
        other => panic!("{other:?}"),
    }
    assert!(world.machine.lock().unwrap().paused);
    assert_eq!(ram(&world, GOLD, 1), [7]);
}

#[test]
fn nothing_is_written_before_binding_or_on_a_build_not_yet_checked() {
    let (world, stub, mut work) = rig(TESTED_BUILDS[0]);
    assert!(matches!(
        once(&mut work, &set(GOLD, Value::U8(1))),
        WriteOutcome::Refused(_)
    ));
    let (world2, stub2, mut unchecked) = rig("0123");
    let refused = unchecked
        .write_binding("session-1", PROFILE_ID)
        .unwrap_err();
    assert!(refused.contains("not been checked"), "{refused}");
    assert!(matches!(
        once(&mut unchecked, &set(GOLD, Value::U8(1))),
        WriteOutcome::Refused(_)
    ));
    // Another profile never binds.
    let (_w, _s, mut other) = rig(TESTED_BUILDS[0]);
    assert!(
        other
            .write_binding("session-1", "playstation-2-pcsx2")
            .is_err()
    );
    for (w, s) in [(&world, &stub), (&world2, &stub2)] {
        assert_eq!(ram(w, GOLD, 1), [0]);
        assert_eq!(s.connections.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn only_the_games_memory_little_endian_and_at_most_32_bits_is_changed() {
    let (world, stub, mut work) = bound();
    for (address, value) in [
        (0x0000_0010, Value::U8(1)),
        (0x0010_0000 - 1, u32le(1)),
        (0x03F0_0000 - 2, u32le(1)),
        (0x03F0_0000, Value::U8(1)),
        (
            GOLD,
            Value::U16 {
                value: 1,
                order: Order::Big,
            },
        ),
    ] {
        assert!(
            matches!(
                once(&mut work, &set(address, value)),
                WriteOutcome::Refused(_)
            ),
            "{address:#x}"
        );
    }
    assert_eq!(stub.connections.load(Ordering::SeqCst), 0);
    assert_eq!(ram(&world, 0x10, 1), [0]);
}

#[test]
fn another_game_in_the_machine_writes_nothing_and_closes_writing() {
    let (world, _stub, mut work) = bound();
    load_xbe(
        &mut world.machine.lock().unwrap().ram,
        HEADER,
        0xFFFE_0000,
        "Dashboard",
    );
    match once(&mut work, &set(GOLD, Value::U8(5))) {
        WriteOutcome::NotVerified { reason, .. } => {
            assert!(reason.contains("Dashboard"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(ram(&world, GOLD, 1), [0]);
    // The machine was running and is running again.
    assert!(!world.machine.lock().unwrap().paused);
    // Writing stays off, even with the right game back.
    load_xbe(
        &mut world.machine.lock().unwrap().ram,
        HEADER,
        ROBIN,
        "Robin Hood:DotC",
    );
    assert!(matches!(
        once(&mut work, &set(GOLD, Value::U8(5))),
        WriteOutcome::Refused(_)
    ));
}

#[test]
fn a_change_that_does_not_read_back_is_a_serious_failure_and_stops_holding() {
    let (world, stub, mut work) = bound();
    assert!(matches!(
        once(&mut work, &set(GOLD, Value::U8(3))),
        WriteOutcome::Written(_)
    ));
    work.hold(GOLD + 8, Value::U8(99)).unwrap();
    stub.drop_writes.store(true, Ordering::SeqCst);
    match once(&mut work, &set(GOLD, Value::U8(4))) {
        WriteOutcome::Failed { evidence, .. } => {
            assert_eq!(evidence.profile_id, PROFILE_ID);
            assert!(
                evidence.replies.contains("read back"),
                "{}",
                evidence.replies
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(work.held().is_empty());
    assert!(!world.machine.lock().unwrap().paused);
    stub.drop_writes.store(false, Ordering::SeqCst);
    assert!(matches!(
        once(&mut work, &set(GOLD, Value::U8(4))),
        WriteOutcome::Refused(_)
    ));
}

#[test]
fn a_value_is_held_only_after_one_change_arrived_and_the_tick_writes_it() {
    let (world, _stub, mut work) = bound();
    assert!(work.needs_first_write());
    assert!(work.hold(GOLD, Value::U8(99)).is_err());
    assert!(matches!(
        once(&mut work, &set(GOLD, Value::U8(1))),
        WriteOutcome::Written(_)
    ));
    assert!(!work.needs_first_write());
    work.hold(GOLD, Value::U8(99)).unwrap();
    // The game spends it; the tick puts it back.
    world.machine.lock().unwrap().ram[GOLD as usize] = 12;
    let ticked = work.freeze_tick(WAIT, Some(Order::Little));
    assert_eq!(ticked.len(), 1);
    assert!(matches!(ticked[0].1, WriteOutcome::Written(_)));
    assert_eq!(ram(&world, GOLD, 1), [99]);
    // A held value is written only by the tick.
    let mut tick = set(GOLD, Value::U8(1));
    tick.kind = WriteKind::FreezeTick;
    assert!(matches!(once(&mut work, &tick), WriteOutcome::Refused(_)));
    // Overlaps and more than four are refused.
    assert!(work.hold(GOLD, Value::U8(1)).is_err());
    for n in 1..4 {
        work.hold(GOLD + 16 * n, Value::U8(1)).unwrap();
    }
    assert!(work.hold(GOLD + 0x100, Value::U8(1)).is_err());
    assert_eq!(
        work.release(GOLD),
        Some(Held {
            address: GOLD,
            value: Value::U8(99)
        })
    );
    assert_eq!(work.release_all(), 3);
}

#[test]
fn the_self_check_verifies_a_new_build_and_puts_its_byte_back() {
    let (world, stub, mut work) = rig("a-build-not-measured");
    assert!(!work.verified());
    world.machine.lock().unwrap().ram[0x0010_0000] = 0x5A;
    work.self_check().unwrap();
    assert!(work.verified());
    assert_eq!(ram(&world, 0x0010_0000, 1), [0x5A]);
    assert!(!world.machine.lock().unwrap().paused);
    // Drawing seen before (2 looks) and after (2), and the two changes.
    assert_eq!(stub.connections.load(Ordering::SeqCst), 6);
    work.write_binding("session-1", PROFILE_ID).unwrap();

    // A build whose writes do not arrive stays unverified.
    let (world, stub, mut work) = rig("another-build");
    stub.drop_writes.store(true, Ordering::SeqCst);
    assert!(work.self_check().is_err());
    assert!(!work.verified());
    assert!(!world.machine.lock().unwrap().paused);
}

/// Found live 2026-12-05: a custom xemu build froze the game whenever its
/// memory was read, and the first check passed it all the same.
#[test]
fn a_build_whose_game_stops_drawing_never_passes_the_check() {
    let (world, stub, mut work) = rig("a-build-that-freezes");
    stub.frozen.store(true, Ordering::SeqCst);
    let why = work.self_check().unwrap_err();
    assert!(why.contains("drawing no new pictures"), "{why}");
    assert!(!work.verified());
    assert!(!world.machine.lock().unwrap().paused);
    assert!(work.write_binding("session-1", PROFILE_ID).is_err());
}

#[test]
fn the_custom_build_that_froze_games_is_not_trusted_by_the_list() {
    let froze = "f3dfd4edd0237ef3ed478b98ef259e5fc41067e498dd5c22338c53f4283e8ec8";
    assert!(!TESTED_BUILDS.contains(&froze));
    let (_world, _stub, work) = rig(froze);
    assert!(!work.verified());
}

#[test]
fn save_points_are_refused_in_plain_words() {
    let (_world, _stub, mut work) = bound();
    assert!(work.save_state(WAIT).is_err());
    assert!(work.load_state(&[], false, WAIT).is_err());
    assert!(!work.holds_still_by_capture());
    assert_eq!(work.running_identity().as_deref(), Some(TESTED_BUILDS[0]));
}
