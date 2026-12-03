use super::*;

fn facts(list: &[(IdentityKind, &str)]) -> impl Fn(IdentityKind) -> Option<String> {
    let list: Vec<(IdentityKind, String)> = list.iter().map(|(k, v)| (*k, v.to_string())).collect();
    move |kind| {
        list.iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, v)| v.clone())
    }
}

#[test]
fn each_platform_keys_by_its_own_facts_and_revision() {
    let k = |system, f: &[(IdentityKind, &str)]| from_facts(system, &facts(f)).map(|k| k.canonical);
    assert_eq!(
        k("ps1", &[(IdentityKind::Ps1Serial, "SLUS-00594")]).unwrap(),
        "disc:ps1|SLUS-00594"
    );
    assert_eq!(
        k(
            "ps2",
            &[
                (IdentityKind::Ps2Serial, "SCUS-97472"),
                (IdentityKind::Pcsx2ExecutableCrc, "a1b2c3d4")
            ]
        )
        .unwrap(),
        "disc:ps2|SCUS-97472|crc=A1B2C3D4"
    );
    assert_eq!(
        k("ps2", &[(IdentityKind::Ps2Serial, "SCUS-97472")]).unwrap(),
        "disc:ps2|SCUS-97472"
    );
    assert_eq!(
        k("psp", &[(IdentityKind::PspDiscId, "NPUJ00001")]).unwrap(),
        "disc:psp|NPUJ00001"
    );
    assert_eq!(
        k(
            "dreamcast",
            &[(IdentityKind::DreamcastProductCode, "T-1234N")]
        )
        .unwrap(),
        "disc:dreamcast|T-1234N"
    );
    let gc = [
        (IdentityKind::DolphinGameId, "GSDE52"),
        (IdentityKind::DolphinDiscNumber, "0"),
        (IdentityKind::DolphinRevision, "1"),
    ];
    assert_eq!(
        k("gamecube", &gc).unwrap(),
        "disc:gamecube|GSDE52|disc=0|rev=1"
    );
    // A GameCube key needs its disc number and revision: never guessed.
    assert_eq!(k("gamecube", &gc[..2]), None);
    // Another platform's fact never keys this one.
    assert_eq!(k("ps1", &[(IdentityKind::Ps2Serial, "SLUS-20001")]), None);
    assert_eq!(
        k("nintendo_64", &[(IdentityKind::Ps1Serial, "SLUS-00594")]),
        None
    );
}

#[test]
fn odd_values_are_refused_not_keyed() {
    for bad in ["", "   ", "A|B", "SLUS 00594", "SLUS\n1", &"X".repeat(33)] {
        assert_eq!(
            from_facts("ps1", &facts(&[(IdentityKind::Ps1Serial, bad)])),
            None,
            "{bad:?}"
        );
    }
}

#[test]
fn the_key_is_the_sha256_of_the_canonical_text() {
    let k = DiscKey {
        canonical: "disc:ps1|SLUS-00594".into(),
        how: String::new(),
    };
    let want: [u8; 32] = Sha256::digest(b"disc:ps1|SLUS-00594").into();
    assert_eq!(k.sha256(), want);
}

#[test]
fn unreadable_discs_and_other_machines_are_refused() {
    let d = tempfile::tempdir().unwrap();
    let iso = d.path().join("game.iso");
    std::fs::write(&iso, vec![0u8; 64 * 1024]).unwrap();
    assert!(identify(&iso, "ps1").is_err());
    assert!(
        identify(&iso, "nintendo_64")
            .unwrap_err()
            .contains("not a disc machine")
    );
    let chd = d.path().join("game.chd");
    std::fs::write(&chd, b"not a CHD").unwrap();
    assert!(identify(&chd, "ps2").unwrap_err().contains("CHD header"));
    assert_eq!(platform_hint("dreamcast"), Some("dreamcast"));
    assert_eq!(platform_hint("nds"), None);
}
