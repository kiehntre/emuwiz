use super::fake::Fake;
use super::*;

#[test]
fn the_running_game_is_named_by_the_emulator() {
    let mut pine = Pine::new(Fake::new());
    assert_eq!(pine.status().unwrap(), Status::Running);
    let game = pine.game().unwrap();
    assert_eq!(game.emulator, "PCSX2 v2.8.2");
    assert_eq!(game.title, "Shadow of the Colossus");
    assert_eq!(game.serial, "SCUS-97472");
    assert_eq!(game.crc, "C19A374E");
    assert_eq!(game.version, "1.00");
}

#[test]
fn no_game_running_is_a_refusal() {
    let mut fake = Fake::new();
    fake.running = false;
    let mut pine = Pine::new(fake);
    assert_eq!(pine.status().unwrap(), Status::Shutdown);
    assert!(matches!(pine.game(), Err(BackendError::Refused(_))));
}

#[test]
fn memory_reads_come_back_in_memory_order_at_any_alignment() {
    let mut fake = Fake::new();
    for (i, byte) in fake.ram.iter_mut().enumerate() {
        *byte = (i % 251) as u8;
    }
    let want = fake.ram.clone();
    let mut pine = Pine::new(fake);
    for (address, len) in [
        (0u32, 1u32),
        (3, 2),
        (5, 11),
        (0x10_0000, 0x4000),
        (EE_RAM - 3, 3),
    ] {
        let got = pine.read(address, len).unwrap();
        assert_eq!(
            got,
            &want[address as usize..(address + len) as usize],
            "{address:#x}+{len}"
        );
    }
}

#[test]
fn all_of_memory_reads_in_bounded_messages() {
    let mut fake = Fake::new();
    fake.ram[0] = 7;
    fake.ram[EE_RAM as usize - 1] = 9;
    let mut pine = Pine::new(fake);
    let all = pine.read(0, EE_RAM).unwrap();
    assert_eq!(all.len(), EE_RAM as usize);
    assert_eq!((all[0], all[all.len() - 1]), (7, 9));
    let fake = pine.stream;
    assert_eq!(
        fake.sent.len(),
        (EE_RAM as usize / 8).div_ceil(READS_PER_MESSAGE)
    );
    assert!(fake.sent.iter().all(|m| m.len() + 4 <= MAX_REQUEST));
}

/// PCSX2 answers a read past the end with zeros, so the bound is ours.
#[test]
fn nothing_outside_main_memory_is_ever_sent() {
    let mut pine = Pine::new(Fake::new());
    for (address, len) in [
        (EE_RAM, 1u32),
        (EE_RAM - 1, 2),
        (0x7000_0000, 1),
        (0x8000_0000, 4),
        (u32::MAX, 2),
        (0, 0),
        (0, EE_RAM + 1),
    ] {
        assert!(
            matches!(pine.read(address, len), Err(BackendError::Refused(_))),
            "{address:#x}+{len}"
        );
    }
    for address in [EE_RAM, EE_RAM - 1, 0x7000_0000, u32::MAX] {
        assert!(matches!(
            pine.write(address, &[1, 2]),
            Err(BackendError::Refused(_))
        ));
    }
    assert!(pine.write(0, &[]).is_err());
    assert!(pine.write(0, &[0; 9]).is_err());
    assert!(
        !pine.is_broken(),
        "a refusal of ours does not break the link"
    );
    assert!(pine.stream.sent.is_empty());
}

#[test]
fn a_write_is_one_message_and_is_read_back() {
    let mut pine = Pine::new(Fake::new());
    assert!(pine.write(0x13_3918, &[0x34, 0x12]).unwrap());
    assert!(pine.write(EE_RAM - 4, &[1, 2, 3, 4]).unwrap());
    let fake = &pine.stream;
    assert_eq!(&fake.ram[0x13_3918..0x13_391A], &[0x34, 0x12]);
    assert_eq!(fake.sent.len(), 2, "write and read-back travel together");
    // Only byte writes and byte reads, all at the two addresses asked for.
    let first = &fake.sent[0];
    assert_eq!(
        first,
        &[
            WRITE8, 0x18, 0x39, 0x13, 0, 0x34, WRITE8, 0x19, 0x39, 0x13, 0, 0x12, 0, 0x18, 0x39,
            0x13, 0, 0, 0x19, 0x39, 0x13, 0
        ]
    );
}

#[test]
fn a_reply_of_the_wrong_length_breaks_the_link_for_good() {
    let mut fake = Fake::new();
    fake.lie = 1;
    let mut pine = Pine::new(fake);
    assert!(matches!(pine.read(0, 8), Err(BackendError::Protocol(_))));
    assert!(pine.is_broken());
    pine.stream.lie = 0;
    assert!(matches!(pine.read(0, 8), Err(BackendError::Transport(_))));
    assert_eq!(pine.stream.sent.len(), 1, "nothing more is sent");
}

#[test]
fn a_cut_off_reply_is_a_timeout_and_breaks_the_link() {
    let mut fake = Fake::new();
    fake.cut = 3;
    let mut pine = Pine::new(fake);
    assert!(matches!(pine.read(0, 8), Err(BackendError::Timeout)));
    assert!(pine.is_broken());
    assert!(pine.status().is_err());
}

#[test]
fn a_crc_that_is_not_eight_hex_digits_is_not_believed() {
    let mut fake = Fake::new();
    fake.crc = "c19a37";
    let mut pine = Pine::new(fake);
    assert!(matches!(pine.game(), Err(BackendError::Protocol(_))));
    assert!(pine.is_broken());
}
