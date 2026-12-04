use super::*;
#[test]
fn exact_object_change_and_links_are_refused() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("save.srm");
    fs::write(&path, b"one").unwrap();
    let first = object(&path).unwrap().0;
    current(&first).unwrap();
    fs::write(&path, b"two").unwrap();
    assert!(current(&first).is_err());
    let link = t.path().join("alias");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(object(&link).is_err());
}
#[test]
fn sealed_origin_store_survives_restart_and_refuses_tampering() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("origins");
    let store = store::Store::open(&path, true).unwrap();
    assert!(store.receipts().unwrap().is_empty());
    drop(store);
    let store = store::Store::open(&path, false).unwrap();
    assert!(store.receipts().unwrap().is_empty());
    fs::write(path.join("forged.json"), b"{}").unwrap();
    assert!(store.receipts().is_err());
}

fn context(t: &Path) -> Context {
    fs::write(t.join("rom.gb"), b"ROM!").unwrap();
    fs::write(t.join("retroarch.cfg"), b"test=true\n").unwrap();
    let saves = t.join("saves");
    fs::create_dir_all(&saves).unwrap();
    let m = fs::metadata(&saves).unwrap();
    let s = Stamp::from_metadata(&m);
    Context {
        cartridge: object(&t.join("rom.gb")).unwrap().0,
        cartridge_identity: crate::game_identity::IdentityEvidence {
            kind: crate::game_identity::IdentityKind::LooseRomSha256,
            status: crate::game_identity::IdentityStatus::Verified,
            value: Some(object(&t.join("rom.gb")).unwrap().0.sha256),
            confidence: crate::game_identity::IdentityConfidence::StructuredMetadata,
            provenance: crate::game_identity::IdentityProvenance {
                archive_path: t.join("rom.gb"),
                member_path: None,
                member_index: None,
                method: "synthetic boundary fixture".into(),
            },
            diagnostic: "synthetic verified bytes".into(),
        },
        executable: object(&t.join("host")).unwrap().0,
        core: object(&t.join("core.so")).unwrap().0,
        scope: Scope {
            selected_executable: t.join("host"),
            selected_core: t.join("core.so"),
            configuration: object(&t.join("retroarch.cfg")).unwrap().0,
            saves,
            saves_identity: DirectoryIdentity {
                device: s.device,
                inode: s.inode,
            },
            profile: "Native/User".into(),
        },
    }
}
fn build_host(t: &Path) {
    use std::process::Command;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sram_provenance");
    assert!(
        Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .arg(t.join("core.so"))
            .arg(source.join("test_core.c"))
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("cc")
            .arg("-o")
            .arg(t.join("host"))
            .arg(source.join("test_host.c"))
            .args(["-ldl", "-pthread"])
            .status()
            .unwrap()
            .success()
    );
}
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn observe(
    t: &Path,
    ctx: Context,
    mode: &str,
    eligible: std::collections::BTreeMap<PathBuf, SramOrigin>,
) -> protocol::Transcript {
    observe_named(t, ctx, mode, eligible, "arbitrary-name.srm")
}
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn observe_named(
    t: &Path,
    ctx: Context,
    mode: &str,
    eligible: std::collections::BTreeMap<PathBuf, SramOrigin>,
    name: &str,
) -> protocol::Transcript {
    let config = ctx.scope.configuration.clone();
    observe_config(t, ctx, mode, eligible, name, &config, &config.stamp)
}
/// The host opens `opened`; the observer watches it, and the reader expects
/// `expected` (the stamp proved at launch).
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn observe_config(
    t: &Path,
    ctx: Context,
    mode: &str,
    eligible: std::collections::BTreeMap<PathBuf, SramOrigin>,
    name: &str,
    opened: &Object,
    expected: &Stamp,
) -> protocol::Transcript {
    let config_stamp = expected.clone();
    use std::{
        os::{
            fd::AsRawFd,
            unix::{net::UnixStream, process::CommandExt},
        },
        process::Command,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU32},
        },
        time::{Duration, Instant},
    };
    let lib = t.join("observer.so");
    fs::write(
        &lib,
        include_bytes!(concat!(env!("OUT_DIR"), "/sram-observer.so")),
    )
    .unwrap();
    let (parent, child) = UnixStream::pair().unwrap();
    let fd = child.as_raw_fd();
    let mut cookie = 0u64;
    let mut len = 8;
    assert_eq!(
        unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_COOKIE,
                (&mut cookie as *mut u64).cast(),
                &mut len,
            )
        },
        0
    );
    let pid = Arc::new(AtomicU32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (reader_pid, reader_stop) = (pid.clone(), stop.clone());
    let read_ctx = ctx.clone();
    let reader = std::thread::spawn(move || {
        protocol::read(
            parent,
            read_ctx,
            &config_stamp,
            eligible,
            reader_pid,
            reader_stop,
        )
    });
    let mut command = Command::new(&ctx.executable.path);
    command
        .args([
            ctx.core.path.as_os_str(),
            ctx.cartridge.path.as_os_str(),
            ctx.scope.saves.join(name).as_os_str(),
            opened.path.as_os_str(),
            std::ffi::OsStr::new(mode),
        ])
        .env("LD_PRELOAD", &lib)
        .env("EMUWIZ_SRAM_OBSERVER_FD", fd.to_string())
        .env("EMUWIZ_SRAM_COOKIE", cookie.to_string())
        .env("EMUWIZ_SRAM_CORE", &ctx.core.path)
        .env("EMUWIZ_SRAM_CONFIG", &opened.path)
        .env("EMUWIZ_SRAM_ROOT", &ctx.scope.saves);
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut process = command.spawn().unwrap();
    pid.store(process.id(), Ordering::Release);
    drop(child);
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(status) = process.try_wait().unwrap() {
            assert!(status.success(), "host exit {status}, mode {mode}");
            break;
        }
        if Instant::now() > deadline {
            process.kill().unwrap();
            process.wait().unwrap();
            stop.store(true, Ordering::Release);
            panic!("Observer blocked native host in {mode}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    reader.join().unwrap()
}
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn actual_native_witness_and_refusals() {
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    for mode in ["normal", "blocking", "errno"] {
        let transcript = observe(t.path(), ctx.clone(), mode, Default::default());
        assert!(transcript.complete(), "{mode}: {:?}", transcript.reason);
        assert_eq!(transcript.artifacts.len(), 1);
        let artifact = transcript.artifacts.into_values().next().unwrap();
        current(&artifact).unwrap();
    }
    for mode in [
        "shadow",
        "partial",
        "state",
        "mixed",
        "interrupted",
        "historical",
    ] {
        let transcript = observe(t.path(), ctx.clone(), mode, Default::default());
        assert!(
            !transcript.complete() || transcript.artifacts.is_empty(),
            "incorrect provenance in {mode}"
        );
    }
}
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn two_native_witnesses_survive_sealed_refresh_and_one_stale_artifact_is_refused() {
    use crate::persistent_state_inventory::*;
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let mut receipts = Vec::new();
    for (session, filename) in [("first", "first.srm"), ("second", "second.srm")] {
        let transcript = observe_named(
            t.path(),
            ctx.clone(),
            "normal",
            Default::default(),
            filename,
        );
        assert!(transcript.complete(), "{:?}", transcript.reason);
        let artifact = transcript.artifacts.into_values().next().unwrap();
        receipts.push(Receipt {
            version: 1,
            session: session.into(),
            context: ctx.clone(),
            origins: vec![SramOrigin {
                state: OriginState::Associated,
                session: session.into(),
                context: ctx.clone(),
                artifact,
                explanation: "isolated native witness".into(),
                made_with_cheats: false,
            }],
            reason: None,
        });
    }
    let store = store::Store::open(&t.path().join("origins"), true).unwrap();
    for receipt in &receipts {
        store
            .publish(&format!("{}.json", receipt.session), receipt)
            .unwrap();
    }
    drop(store);
    let store = store::Store::open(&t.path().join("origins"), false).unwrap();
    let roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::NativeSave),
    )];
    let mut inventory = inventory_persistent_state(&roots);
    inventory::project(&mut inventory, store.receipts().unwrap(), Some(&ctx.scope));
    assert_eq!(inventory.records.len(), 2);
    assert!(inventory.records.iter().all(|r| {
        r.sram_origin.as_ref().is_some_and(|origin| {
            origin.state == OriginState::Associated
                && origin.context == ctx
                && origin.artifact.path == r.path
                && Some(&origin.artifact.sha256) == r.sha256.as_ref()
        })
    }));

    fs::write(ctx.scope.saves.join("second.srm"), b"changed save bytes").unwrap();
    let mut stale = inventory_persistent_state(&roots);
    inventory::project(&mut stale, store.receipts().unwrap(), Some(&ctx.scope));
    assert_eq!(
        stale
            .records
            .iter()
            .find(|r| r.path.ends_with("first.srm"))
            .unwrap()
            .sram_origin
            .as_ref()
            .unwrap()
            .state,
        OriginState::Associated
    );
    assert_eq!(
        stale
            .records
            .iter()
            .find(|r| r.path.ends_with("second.srm"))
            .unwrap()
            .sram_origin
            .as_ref()
            .unwrap()
            .state,
        OriginState::NeedsReview
    );
}
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn association_persists_and_changed_or_conflicting_evidence_needs_review() {
    use crate::persistent_state_inventory::*;
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let transcript = observe(t.path(), ctx.clone(), "normal", Default::default());
    assert!(transcript.complete(), "{:?}", transcript.reason);
    let artifact = transcript.artifacts.into_values().next().unwrap();
    let origin = SramOrigin {
        state: OriginState::Associated,
        session: "first".into(),
        context: ctx.clone(),
        artifact: artifact.clone(),
        explanation: "witness".into(),
        made_with_cheats: false,
    };
    let receipt = Receipt {
        version: 1,
        session: "first".into(),
        context: ctx.clone(),
        origins: vec![origin.clone()],
        reason: None,
    };
    let store_path = t.path().join("origins");
    let store = store::Store::open(&store_path, true).unwrap();
    store.publish("first.json", &receipt).unwrap();
    drop(store);
    let store = store::Store::open(&store_path, false).unwrap();
    let roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::NativeSave),
    )];
    let mut inventory = inventory_persistent_state(&roots);
    inventory::project(&mut inventory, store.receipts().unwrap(), Some(&ctx.scope));
    assert_eq!(
        inventory.records[0].sram_origin.as_ref().unwrap().state,
        OriginState::Associated
    );
    assert!(inventory.records[0].game_identity.is_empty());
    let second = observe_named(
        t.path(),
        ctx.clone(),
        "normal",
        Default::default(),
        "save-witness.srm",
    );
    assert!(second.complete());
    let second_artifact = second.artifacts.into_values().next().unwrap();
    let mut second_receipt = receipt.clone();
    second_receipt.session = "second".into();
    second_receipt.origins[0].session = "second".into();
    second_receipt.origins[0].artifact = second_artifact.clone();
    store.publish("second.json", &second_receipt).unwrap();
    protocol::check_probe_refusals(&ctx, &origin);
    protocol::check_unrecorded_reads(&ctx, &origin);
    let mut probed = std::collections::BTreeMap::new();
    probed.insert(artifact.path.clone(), origin.clone());
    let probe = observe(t.path(), ctx.clone(), "probe", probed);
    assert!(probe.complete(), "{:?}", probe.reason);
    // That write refreshed file stamps; only its exact new artifact may be read.
    let mut probe_origin = origin.clone();
    probe_origin.artifact = probe.artifacts.into_values().next().unwrap();
    let mut partial = std::collections::BTreeMap::new();
    partial.insert(probe_origin.artifact.path.clone(), probe_origin.clone());
    assert!(!observe(t.path(), ctx.clone(), "probe-only", partial).complete());
    // The two read-gate exercises intentionally changed artifact stamps; use
    // a fresh complete write for subsequent persistence/projection assertions.
    let fresh = observe(t.path(), ctx.clone(), "normal", Default::default());
    assert!(fresh.complete());
    let artifact = fresh.artifacts.into_values().next().unwrap();
    let mut origin = origin.clone();
    origin.artifact = artifact.clone();
    let mut receipt = receipt.clone();
    receipt.origins = vec![origin.clone()];
    let sibling = ctx.scope.saves.join("save-history.srm");
    fs::write(&sibling, fs::read(&artifact.path).unwrap()).unwrap();
    let generic_roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        None,
    )];
    let mut generic = inventory_persistent_state(&generic_roots);
    assert!(
        generic
            .records
            .iter()
            .all(|r| r.state_type == PersistentStateType::Unknown)
    );
    let old_portability = generic
        .records
        .iter()
        .find(|r| r.path == second_artifact.path)
        .unwrap()
        .portability_class;
    assert!(generic.records.iter().all(|r| r.path != artifact.path));
    inventory::project(
        &mut generic,
        vec![receipt.clone(), second_receipt.clone()],
        Some(&ctx.scope),
    );
    let attested = generic
        .records
        .iter()
        .find(|r| r.path == artifact.path)
        .unwrap();
    assert_eq!(attested.state_type, PersistentStateType::NativeSave);
    assert_eq!(attested.portability_class, PortabilityClass::DoNotTouch);
    let classified = generic
        .records
        .iter()
        .find(|r| r.path == second_artifact.path)
        .unwrap();
    assert_eq!(classified.state_type, PersistentStateType::NativeSave);
    assert_eq!(classified.portability_class, old_portability);
    assert!(classified.game_identity.is_empty());
    assert!(attested.game_identity.is_empty());
    assert_eq!(
        attested.sram_origin.as_ref().unwrap().state,
        OriginState::Associated
    );
    let historical = generic.records.iter().find(|r| r.path == sibling).unwrap();
    assert_eq!(historical.state_type, PersistentStateType::Unknown);
    assert!(historical.sram_origin.is_none());
    let known_state_roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::SaveState),
    )];
    let mut states = inventory_persistent_state(&known_state_roots);
    inventory::project(&mut states, vec![receipt.clone()], Some(&ctx.scope));
    assert!(
        states
            .records
            .iter()
            .all(|r| r.state_type == PersistentStateType::SaveState && r.sram_origin.is_none())
    );
    let overlap_roots = [generic_roots[0].clone(), known_state_roots[0].clone()];
    let mut overlap = inventory_persistent_state(&overlap_roots);
    inventory::project(
        &mut overlap,
        vec![receipt.clone(), second_receipt.clone()],
        Some(&ctx.scope),
    );
    assert!(overlap.records.iter().all(|r| {
        r.sram_origin
            .as_ref()
            .is_none_or(|o| o.state == OriginState::NeedsReview)
    }));
    assert!(
        overlap
            .records
            .iter()
            .filter(|r| r.path == second_artifact.path)
            .all(|r| r.state_type != PersistentStateType::NativeSave)
    );
    let mut identity_root = roots[0].clone();
    let mut foreign = ctx.cartridge_identity.clone();
    foreign.value = Some("different cartridge identity".into());
    identity_root.identity_evidence = vec![foreign];
    let mut ownership = inventory_persistent_state(&[identity_root]);
    inventory::project(
        &mut ownership,
        vec![receipt.clone(), second_receipt.clone()],
        Some(&ctx.scope),
    );
    assert!(ownership.records.iter().all(|r| {
        r.sram_origin
            .as_ref()
            .is_none_or(|o| o.state == OriginState::NeedsReview)
    }));
    let mut conflicting = second_receipt.clone();
    conflicting.context.cartridge.sha256 = "conflicting cartridge".into();
    conflicting.origins[0].context = conflicting.context.clone();
    let mut uncertain = inventory_persistent_state(&generic_roots);
    inventory::project(
        &mut uncertain,
        vec![second_receipt.clone(), conflicting],
        Some(&ctx.scope),
    );
    let uncertain = uncertain
        .records
        .iter()
        .find(|r| r.path == second_artifact.path)
        .unwrap();
    assert_eq!(uncertain.state_type, PersistentStateType::Unknown);
    assert_eq!(
        uncertain.sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
    let mut eligible = std::collections::BTreeMap::new();
    eligible.insert(artifact.path.clone(), origin.clone());
    assert!(observe(t.path(), ctx.clone(), "historical", eligible).complete());
    let mut conflict = receipt.clone();
    conflict.context.cartridge.sha256 = "another cartridge".into();
    conflict.origins[0].context = conflict.context.clone();
    let mut inventory = inventory_persistent_state(&roots);
    inventory::project(
        &mut inventory,
        vec![receipt.clone(), conflict],
        Some(&ctx.scope),
    );
    assert_eq!(
        inventory.records[0].sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
    let mut changed_scope = ctx.scope.clone();
    changed_scope.selected_executable = t.path().join("another installation");
    let mut selected = inventory_persistent_state(&roots);
    inventory::project(&mut selected, vec![receipt.clone()], Some(&changed_scope));
    assert_eq!(
        selected.records[0].sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
    let moved = ctx.scope.saves.join("same bytes elsewhere.srm");
    fs::rename(&artifact.path, &moved).unwrap();
    let mut missing = inventory_persistent_state(&roots);
    inventory::project(&mut missing, vec![receipt.clone()], Some(&ctx.scope));
    assert!(missing.records.iter().all(|r| r.sram_origin.is_none()));
    assert!(
        missing
            .warnings
            .iter()
            .any(|w| w.contains("missing, moved, unreadable"))
    );
    fs::rename(&moved, &artifact.path).unwrap();
    fs::write(&artifact.path, b"edited save").unwrap();
    fs::write(&second_artifact.path, b"changed witnessed save").unwrap();
    let mut stale = inventory_persistent_state(&generic_roots);
    inventory::project(&mut stale, vec![second_receipt.clone()], Some(&ctx.scope));
    let stale = stale
        .records
        .iter()
        .find(|r| r.path == second_artifact.path)
        .unwrap();
    assert_eq!(stale.state_type, PersistentStateType::Unknown);
    assert_eq!(
        stale.sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
    let mut inventory = inventory_persistent_state(&roots);
    inventory::project(&mut inventory, vec![receipt], Some(&ctx.scope));
    assert_eq!(
        inventory.records[0].sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn loaded_mapping_and_cartridge_bytes_cannot_be_substituted() {
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let mut wrong = ctx.clone();
    wrong.core.stamp.inode += 1;
    assert!(!observe(t.path(), wrong, "normal", Default::default()).complete());
    let mut wrong = ctx;
    wrong.cartridge.sha256 = "different verified cartridge bytes".into();
    assert!(!observe(t.path(), wrong, "normal", Default::default()).complete());
}
#[test]
fn receipt_store_never_follows_replaced_metadata_parents() {
    let t = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), t.path().join("linked")).unwrap();
    assert!(store::Store::open(&t.path().join("linked/origins"), true).is_err());
    assert!(!outside.path().join("origins").exists());
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn caller_relative_loader_lookup_is_unchanged_with_observer() {
    use std::process::Command;
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    fs::write(
        root.join("a.c"),
        r#"#define _GNU_SOURCE
#include <dlfcn.h>
int probe_symbol(void){return 11;}
int next_probe(void){int(*p)(void)=dlsym(RTLD_NEXT,"probe_symbol");return p?p():-1;}
"#,
    )
    .unwrap();
    fs::write(root.join("b.c"), "int probe_symbol(void){return 22;}\n").unwrap();
    fs::write(
        root.join("scope.c"),
        r#"#define _GNU_SOURCE
#include <dlfcn.h>
int local_only(void){return 42;}
int default_probe(void){int(*p)(void)=dlsym(RTLD_DEFAULT,"local_only");return p?p():-1;}
"#,
    )
    .unwrap();
    fs::write(root.join("main.c"),r#"#define _GNU_SOURCE
#include <dlfcn.h>
int next_probe(void);
int main(int argc,char**argv){void*h=dlopen(argv[1],RTLD_NOW|RTLD_LOCAL);if(!h)return 3;int(*p)(void)=dlsym(h,"default_probe");return next_probe()==22&&p&&p()==42?0:4;}
"#).unwrap();
    for name in ["a", "b", "scope"] {
        assert!(
            Command::new("cc")
                .args(["-shared", "-fPIC", "-o"])
                .arg(root.join(format!("lib{name}.so")))
                .arg(root.join(format!("{name}.c")))
                .arg("-ldl")
                .status()
                .unwrap()
                .success()
        );
    }
    assert!(
        Command::new("cc")
            .arg(root.join("main.c"))
            .arg("-o")
            .arg(root.join("loader"))
            .arg(format!("-L{}", root.display()))
            .args([
                "-Wl,--no-as-needed",
                "-la",
                "-lb",
                "-ldl",
                "-Wl,-rpath,$ORIGIN"
            ])
            .status()
            .unwrap()
            .success()
    );
    let observer = root.join("observer.so");
    fs::write(
        &observer,
        include_bytes!(concat!(env!("OUT_DIR"), "/sram-observer.so")),
    )
    .unwrap();
    for preload in [false, true] {
        let mut command = Command::new(root.join("loader"));
        command.arg(root.join("libscope.so"));
        if preload {
            command.env("LD_PRELOAD", &observer);
        }
        assert!(
            command.status().unwrap().success(),
            "caller scope changed with preload={preload}"
        );
    }
}

/// A Play with cheats launch folder and its composed settings, built the way
/// the cheat runtime composes them.
fn cheat_launch(t: &Path, real: &str, generated_saves: &Path) -> (Scope, CheatRunAttestation) {
    fs::write(t.join("retroarch.cfg"), real).unwrap();
    let saves = t.join("saves");
    fs::create_dir_all(&saves).unwrap();
    let s = Stamp::from_metadata(&fs::metadata(&saves).unwrap());
    let scope = Scope {
        selected_executable: t.join("host"),
        selected_core: t.join("core.so"),
        configuration: object(&t.join("retroarch.cfg")).unwrap().0,
        saves: saves.clone(),
        saves_identity: DirectoryIdentity {
            device: s.device,
            inode: s.inode,
        },
        profile: "Native/User".into(),
    };
    let approved = crate::launch::retroarch_resource_projection::approved_retroarch_launch_root();
    fs::create_dir_all(&approved).unwrap();
    let launch_root = tempfile::Builder::new()
        .prefix("chronos-attest-test-")
        .tempdir_in(&approved)
        .unwrap()
        .keep();
    let config = launch_root.join("retroarch.cfg");
    let (text, _) = crate::launch::cheat_runtime_retroarch::compose_base_config(
        Some(real),
        &format!(
            "config_save_on_exit = \"false\"\nsavefile_directory = \"{}\"\n",
            generated_saves.display()
        ),
    );
    fs::write(&config, text).unwrap();
    let attestation = CheatRunAttestation {
        composed_config: config,
        launch_root,
        game_sha256: "abc".into(),
        pre_cheat_snapshots: Vec::new(),
    };
    (scope, attestation)
}

#[test]
fn only_emuwiz_composed_cheat_settings_saving_to_the_real_folder_are_attested() {
    let t = tempfile::tempdir().unwrap();
    let real = "video_driver = \"gl\"\nsavefile_directory = \"/elsewhere\"\n";
    let saves = t.path().join("saves");
    let (scope, a) = cheat_launch(t.path(), real, &saves);
    let held = |p: &Path| object(p).unwrap().0;
    let attested = |a: &CheatRunAttestation| {
        capture::attested_config(
            &a.composed_config.clone(),
            &held(&a.composed_config),
            &scope,
            a,
        )
    };
    attested(&a).unwrap();
    // Another file than the attested one.
    let other = a.launch_root.join("other.cfg");
    fs::copy(&a.composed_config, &other).unwrap();
    assert!(capture::attested_config(&other, &held(&other), &scope, &a).is_err());
    // Saves somewhere else than the real save folder.
    let (scope2, b) = cheat_launch(t.path(), real, &t.path().join("scratch-saves"));
    assert!(
        capture::attested_config(
            &b.composed_config.clone(),
            &held(&b.composed_config),
            &scope2,
            &b
        )
        .is_err()
    );
    // A copied setting that is not in the real settings.
    let mut text = fs::read_to_string(&a.composed_config).unwrap();
    text.insert_str(0, "input_driver = \"forged\"\n");
    fs::write(&a.composed_config, &text).unwrap();
    assert!(attested(&a).is_err());
    // Not composed by EmuWiz, or pulling in another file.
    fs::write(&a.composed_config, "video_driver = \"gl\"\n").unwrap();
    assert!(attested(&a).is_err());
    let (_, c) = cheat_launch(t.path(), real, &saves);
    let mut text = fs::read_to_string(&c.composed_config).unwrap();
    text.push_str("#include \"/tmp/x.cfg\"\n");
    fs::write(&c.composed_config, &text).unwrap();
    assert!(
        capture::attested_config(
            &c.composed_config.clone(),
            &held(&c.composed_config),
            &scope,
            &c
        )
        .is_err()
    );
    // Keeping saves beside the game.
    let (_, d) = cheat_launch(t.path(), real, &saves);
    let mut text = fs::read_to_string(&d.composed_config).unwrap();
    text.push_str("savefiles_in_content_dir = \"true\"\n");
    fs::write(&d.composed_config, &text).unwrap();
    assert!(
        capture::attested_config(
            &d.composed_config.clone(),
            &held(&d.composed_config),
            &scope,
            &d
        )
        .is_err()
    );
    // A launch folder outside EmuWiz's launch roots.
    let mut e = a.clone();
    e.launch_root = t.path().to_path_buf();
    e.composed_config = t.path().join("retroarch.cfg");
    assert!(
        capture::attested_config(
            &e.composed_config.clone(),
            &held(&e.composed_config),
            &scope,
            &e
        )
        .is_err()
    );
    for x in [a, b, c, d] {
        let _ = fs::remove_dir_all(x.launch_root);
    }
}

#[test]
fn a_cheat_run_is_recorded_only_while_its_named_backups_verify() {
    use crate::save_snapshots::*;
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("snapshots");
    let save = t.path().join("game.srm");
    fs::write(&save, b"before cheats").unwrap();
    let sorted = t.path().join("Gambatte").join("game.srm");
    fs::create_dir_all(sorted.parent().unwrap()).unwrap();
    fs::write(&sorted, b"before cheats, per-core folder").unwrap();
    let make_from = |path: &Path, id: &str, game: &str| {
        create_snapshot(&SaveSnapshotRequest {
            location: SaveLocation {
                path: path.to_path_buf(),
                emulator: Some("RetroArch".into()),
                profile: None,
                artifact_type: SaveArtifactType::Sram,
                provenance: SaveProvenance::EmulatorProfile,
            },
            game_identity: Some(format!("LooseRomSha256:{game}")),
            platform: None,
            storage_root: root.clone(),
            available_space_bytes: None,
            snapshot_id: Some(id.into()),
            now_unix_seconds: Some(1),
            emulator_use: EmulatorUseStatus::NotDetected,
        })
        .unwrap()
    };
    let make = |id: &str, game: &str| make_from(&save, id, game);
    let kept = make("pre-cheat-1-0", "abc");
    make_from(&sorted, "pre-cheat-4-0", "abc");
    make("pre-cheat-2-0", "def");
    make("ordinary-3", "abc");
    let attest = |ids: &[&str]| CheatRunAttestation {
        composed_config: PathBuf::new(),
        launch_root: PathBuf::new(),
        game_sha256: "ABC".into(),
        pre_cheat_snapshots: ids.iter().map(|s| s.to_string()).collect(),
    };
    capture::pre_cheat_backups_hold(&root, &attest(&[]), t.path()).unwrap();
    capture::pre_cheat_backups_hold(&root, &attest(&["pre-cheat-1-0"]), t.path()).unwrap();
    // Kept from another folder than the one this run saves to.
    assert!(
        capture::pre_cheat_backups_hold(&root, &attest(&["pre-cheat-1-0"]), &t.path().join("x"))
            .is_err()
    );
    // RetroArch's sorted per-core folder (saves/Gambatte/game.srm) is inside
    // the folder this run saves to, as play_protect finds and capture
    // observes it; a folder beside or beneath it is not.
    capture::pre_cheat_backups_hold(&root, &attest(&["pre-cheat-4-0"]), t.path()).unwrap();
    capture::pre_cheat_backups_hold(
        &root,
        &attest(&["pre-cheat-1-0", "pre-cheat-4-0"]),
        t.path(),
    )
    .unwrap();
    assert!(
        capture::pre_cheat_backups_hold(
            &root,
            &attest(&["pre-cheat-4-0"]),
            &t.path().join("Gambatte").join("deeper")
        )
        .is_err()
    );
    let saves = Path::new("/run/saves");
    assert!(capture::kept_inside(
        Path::new("/run/saves/Gambatte/a.srm"),
        saves
    ));
    for outside in [
        "/run/saves",
        "/run/savesX/a.srm",
        "/run/saves/../a.srm",
        "run/saves/a.srm",
    ] {
        assert!(
            !capture::kept_inside(Path::new(outside), saves),
            "{outside}"
        );
    }
    // Another game's backup, a plain snapshot, or one that does not exist.
    for id in ["pre-cheat-2-0", "ordinary-3", "pre-cheat-9-9"] {
        assert!(
            capture::pre_cheat_backups_hold(&root, &attest(&[id]), t.path()).is_err(),
            "{id}"
        );
    }
    // A named backup that no longer verifies.
    let file = kept
        .storage_path
        .join("files")
        .join(&kept.manifest.artifacts[0].relative_path);
    fs::write(&file, b"tampered").unwrap();
    assert!(capture::pre_cheat_backups_hold(&root, &attest(&["pre-cheat-1-0"]), t.path()).is_err());
}

#[test]
fn the_configured_save_folder_is_found_without_a_gambatte_core() {
    // Codex on #626 (2026-12-03): on a RetroArch with no Gambatte core the
    // save folder went unlisted, so pre-cheat protection refused every
    // existing save as NOT_LISTED and Play with cheats could not start.
    // Listing needs only the profile's explicit save folder; SRAM
    // observation keeps its own exactly-one-Gambatte requirement.
    use crate::emulator_environment::retroarch::{
        DiscoveryEnvironment, ProfileKind, ProfileRef, ProfileScope,
    };
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    for dir in ["saves", "cores", "bin", ".config/retroarch"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(
        root.join(".config/retroarch/retroarch.cfg"),
        format!(
            "savefile_directory = \"{}\"\nlibretro_directory = \"{}\"\n",
            root.join("saves").display(),
            root.join("cores").display()
        ),
    )
    .unwrap();
    fs::write(root.join("cores/snes9x_libretro.so"), b"stub").unwrap();
    let exe = root.join("bin/retroarch");
    fs::write(&exe, b"\x7fELFstub").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let env = DiscoveryEnvironment {
        home: Some(root.into()),
        xdg_config_home: None,
        path: Some(root.join("bin").into()),
        explicit_executables: Vec::new(),
        user_flatpak_root: root.join("flatpak-user"),
        system_flatpak_root: root.join("flatpak-system"),
        app_image_search_roots: vec![root.join("Applications")],
        desktop_file_roots: vec![root.join("desktop")],
    };
    let profile = ProfileRef {
        profile_kind: ProfileKind::Native,
        scope: ProfileScope::User,
    };
    let saves = fs::canonicalize(root.join("saves")).unwrap();
    assert_eq!(discover_save_root_in(&env, profile).unwrap(), saves);
    assert!(
        discover_scope_in(&env, profile)
            .unwrap_err()
            .contains("Gambatte")
    );
    // With exactly one Gambatte core, observation agrees on the same folder.
    fs::write(root.join("cores/gambatte_libretro.so"), b"stub").unwrap();
    assert_eq!(discover_scope_in(&env, profile).unwrap().saves, saves);
    // No explicit save folder: nothing is guessed.
    fs::write(
        root.join(".config/retroarch/retroarch.cfg"),
        format!(
            "libretro_directory = \"{}\"\n",
            root.join("cores").display()
        ),
    )
    .unwrap();
    assert!(discover_save_root_in(&env, profile).is_err());
}

#[test]
fn a_cheat_session_that_is_not_observed_says_tracking_could_not_be_verified() {
    // Plain Play reports nothing about cheats.
    assert_eq!(capture::cheat_tracking(false, None, true), None);
    assert_eq!(capture::cheat_tracking(false, None, false), None);
    // Play with cheats: Verified only when observed; otherwise the refusal.
    assert_eq!(
        capture::cheat_tracking(true, None, true),
        Some(CheatTracking::Verified)
    );
    let refused =
        CheatTracking::Failed(format!("{CHEAT_TRACKING_UNVERIFIED}Launch config differs"));
    let unsupported = CheatTracking::Unsupported(CHEAT_TRACKING_UNSUPPORTED.into());
    for observed in [true, false] {
        for refusal in [&refused, &unsupported] {
            assert_eq!(
                capture::cheat_tracking(true, Some(refusal), observed),
                Some(refusal.clone())
            );
        }
    }
    let Some(CheatTracking::Failed(detached)) = capture::cheat_tracking(true, None, false) else {
        panic!("an observer that did not attach is a failure");
    };
    assert!(
        detached.starts_with(CHEAT_TRACKING_UNVERIFIED),
        "{detached}"
    );
    assert!(CHEAT_TRACKING_UNVERIFIED.contains("could not be verified"));
    assert!(CHEAT_TRACKING_UNVERIFIED.contains("not recorded as made with cheats"));
}

/// Owner 2026-12-03: a system without cheat-save tracking is neutral
/// information; a supported one that cannot be verified is a failure. Neither
/// ever claims a save was made with or without cheats.
#[test]
fn unsupported_cheat_tracking_is_information_and_supported_failure_is_a_warning() {
    use crate::emulator_environment::retroarch::{ProfileKind, ProfileScope};
    let applies = |kind, scope, core: &str, platform: &str| {
        capture::observation_applies(kind, scope, core, platform)
    };
    assert!(applies(
        ProfileKind::Native,
        ProfileScope::User,
        "gambatte",
        "Game Boy"
    ));
    assert!(applies(
        ProfileKind::Native,
        ProfileScope::User,
        "gambatte",
        "Game Boy Color"
    ));
    // Phantasy Star on Master System, another Game Boy core, Flatpak, a
    // system-wide profile: no tracking exists.
    assert!(!applies(
        ProfileKind::Native,
        ProfileScope::User,
        "genesis_plus_gx",
        "MasterSystem"
    ));
    assert!(!applies(
        ProfileKind::Native,
        ProfileScope::User,
        "sameboy",
        "Game Boy"
    ));
    assert!(!applies(
        ProfileKind::Flatpak,
        ProfileScope::User,
        "gambatte",
        "Game Boy"
    ));
    assert!(!applies(
        ProfileKind::Native,
        ProfileScope::System,
        "gambatte",
        "Game Boy"
    ));
    assert_eq!(
        not_observed(
            false,
            "Automatic SRAM observation is not supported for this launch"
        ),
        CheatTracking::Unsupported(CHEAT_TRACKING_UNSUPPORTED.into())
    );
    let CheatTracking::Failed(why) = not_observed(true, "Launch config differs") else {
        panic!("supported but unverified is a failure");
    };
    assert_eq!(
        why,
        format!("{CHEAT_TRACKING_UNVERIFIED}Launch config differs")
    );
    assert!(!CHEAT_TRACKING_UNSUPPORTED.contains("could not"));
    assert!(
        CHEAT_TRACKING_UNSUPPORTED
            .contains("not marked as made with cheats, nor as made without them")
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn a_cheat_session_that_fails_its_closing_check_stays_visible_and_unlabelled() {
    use crate::persistent_state_inventory::*;
    // The closing check (a named backup no longer verifies) keeps no origin
    // and says why; the Saves page lists that receipt as a warning for as
    // long as it exists, and no save is labelled made with cheats.
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let reason = capture::session_failure(
        true,
        "The backup pre-cheat-1-0 taken before cheats is missing or no longer verifies; no new provenance".into(),
    );
    assert!(reason.starts_with(CHEAT_TRACKING_UNVERIFIED), "{reason}");
    assert_eq!(capture::session_failure(false, "plain".into()), "plain");
    let receipt = Receipt {
        version: 1,
        session: "cheat-run".into(),
        context: ctx.clone(),
        origins: Vec::new(),
        reason: Some(reason.clone()),
    };
    let mut inventory = inventory_persistent_state(&[PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::NativeSave),
    )]);
    inventory::project(&mut inventory, vec![receipt.clone()], Some(&ctx.scope));
    assert!(
        inventory
            .warnings
            .iter()
            .any(|w| w.contains("cheat-run") && w.contains(CHEAT_TRACKING_UNVERIFIED)),
        "{:?}",
        inventory.warnings
    );
    assert!(
        inventory
            .records
            .iter()
            .all(|r| r.sram_origin.as_ref().is_none_or(|o| !o.made_with_cheats))
    );
    // Persistent: a later refresh from the same receipts says it again.
    let mut later = inventory_persistent_state(&[]);
    inventory::project(&mut later, vec![receipt], Some(&ctx.scope));
    assert!(
        later
            .warnings
            .iter()
            .any(|w| w.contains(CHEAT_TRACKING_UNVERIFIED))
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn a_cheat_run_started_with_its_attested_settings_completes_its_observed_lifecycle() {
    // Real-game regression (Gambatte demo on b7c2404d): Play with cheats
    // starts RetroArch with its composed settings, but the observer watched
    // only the real settings file, so every cheat session ended
    // "Incomplete observed cartridge lifecycle" and nothing could ever be
    // recorded as made with cheats. The observer now watches the settings
    // file the launch proved, as it was when proved.
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let composed_path = t.path().join("launch/retroarch.cfg");
    fs::create_dir_all(composed_path.parent().unwrap()).unwrap();
    fs::write(&composed_path, b"test=true\ncheats=on\n").unwrap();
    let composed = object(&composed_path).unwrap().0;
    let transcript = observe_config(
        t.path(),
        ctx.clone(),
        "normal",
        Default::default(),
        "cheat-run.srm",
        &composed,
        &composed.stamp,
    );
    assert!(transcript.complete(), "{:?}", transcript.reason);
    assert_eq!(transcript.artifacts.len(), 1);
    // Watching the composed file but expecting the real settings' stamp (or
    // a composed file changed after it was proved) is refused, never
    // completed.
    let wrong = observe_config(
        t.path(),
        ctx.clone(),
        "normal",
        Default::default(),
        "cheat-run-2.srm",
        &composed,
        &ctx.scope.configuration.stamp,
    );
    assert!(!wrong.complete());
    assert!(
        wrong
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("differs from selected scope")),
        "{:?}",
        wrong.reason
    );
    fs::write(&composed_path, b"test=true\ncheats=on\nchanged=1\n").unwrap();
    let changed = observe_config(
        t.path(),
        ctx,
        "normal",
        Default::default(),
        "cheat-run-3.srm",
        &composed,
        &composed.stamp,
    );
    assert!(!changed.complete());
    assert!(
        changed
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("differs from selected scope")),
        "{:?}",
        changed.reason
    );
}

#[test]
fn only_the_proved_composed_settings_are_watched_and_rechecked() {
    // Review of #704 (cb4ad212): the launch's settings choice, the bytes
    // proved, and the end-of-session recheck, tested where they are made.
    let t = tempfile::tempdir().unwrap();
    let saves = t.path().join("saves");
    let (scope, a) = cheat_launch(t.path(), "video_driver = \"gl\"\n", &saves);
    let args = |v: &[&str]| v.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    let composed = a.composed_config.to_str().unwrap().to_string();
    let real = scope.configuration.path.to_str().unwrap().to_string();
    let reason = |r: Result<Option<(Object, File)>, String>| r.err().unwrap_or_default();
    // Plain Play: the real settings, nothing held besides them.
    assert!(
        capture::launch_settings(&args(&["core", "rom"]), &scope, None)
            .unwrap()
            .is_none()
    );
    assert!(
        capture::launch_settings(&args(&["--config", &real]), &scope, None)
            .unwrap()
            .is_none()
    );
    // Another settings file without a cheat attestation.
    assert!(
        reason(capture::launch_settings(
            &args(&["--config", &composed]),
            &scope,
            None
        ))
        .contains("differs from discovered scope")
    );
    // The attested composed settings, held with exactly their bytes.
    let (held, file) = capture::launch_settings(&args(&["--config", &composed]), &scope, Some(&a))
        .unwrap()
        .unwrap();
    assert_eq!(held.path, a.composed_config);
    assert_eq!(held.sha256, object(&a.composed_config).unwrap().0.sha256);
    // Two composed settings files, or extended configuration.
    assert!(
        reason(capture::launch_settings(
            &args(&["--config", &composed, "--config", &composed]),
            &scope,
            Some(&a)
        ))
        .contains("More than one launch settings file")
    );
    for extended in [
        "--appendconfig",
        "--appendconfig=/tmp/x.cfg",
        "--subsystem=x",
    ] {
        assert!(
            reason(capture::launch_settings(
                &args(&["--config", &composed, extended]),
                &scope,
                Some(&a)
            ))
            .contains("Extended launch configuration"),
            "{extended}"
        );
    }
    // Bytes other than the held ones are never proved.
    let before = object(&a.composed_config).unwrap().0;
    let mut text = fs::read_to_string(&a.composed_config).unwrap();
    text.push_str("# later\n");
    fs::write(&a.composed_config, &text).unwrap();
    assert!(
        capture::attested_config(&a.composed_config, &before, &scope, &a)
            .unwrap_err()
            .contains("changed while it was checked")
    );
    // End of session: unchanged bytes pass even once the launch folder is
    // removed; bytes changed through the held file are refused.
    let (held, file2) = capture::launch_settings(&args(&["--config", &composed]), &scope, Some(&a))
        .unwrap()
        .unwrap();
    let launch = capture::read_held(&file2, &held).unwrap();
    fs::remove_dir_all(&a.launch_root).unwrap();
    capture::unchanged_since_launch(&file2, &held, &launch, None).unwrap();
    drop(file);
    let edited = t.path().join("edited.cfg");
    fs::write(&edited, b"one\n").unwrap();
    let (proved, f) = object(&edited).unwrap();
    capture::unchanged_since_launch(&f, &proved, b"one\n", None).unwrap();
    fs::write(&edited, b"two\n").unwrap();
    assert!(
        capture::unchanged_since_launch(&f, &proved, b"one\n", None)
            .unwrap_err()
            .contains("changed during the session")
    );
    fs::write(&edited, b"one\nmore\n").unwrap();
    assert!(capture::unchanged_since_launch(&f, &proved, b"one\n", None).is_err());
    // RetroArch's own save-on-exit rewrite of a proved file: sorted, marker
    // dropped, paths under HOME as "~/", other settings changed. It passes
    // through the held descriptor; a changed save folder does not.
    let home = t.path().join("home");
    let launch = format!(
        "video_scale = \"3\"\n# --- generated by EmuWiz for this launch only ---\n\
         config_save_on_exit = \"true\"\nsavefile_directory = \"{h}/ra/saves\"\n",
        h = home.display()
    );
    fs::write(&edited, &launch).unwrap();
    let (proved, f) = object(&edited).unwrap();
    fs::write(
        &edited,
        "config_save_on_exit = \"true\"\nsavefile_directory = \"~/ra/saves\"\nvideo_scale = \"4\"\n",
    )
    .unwrap();
    capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home)).unwrap();
    fs::write(
        &edited,
        "config_save_on_exit = \"true\"\nsavefile_directory = \"~/elsewhere\"\n",
    )
    .unwrap();
    assert!(
        capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home))
            .unwrap_err()
            .contains("savefile_directory changed")
    );
    // Review (ed687aba): the end read is not cut at the proved length. A
    // longer, equivalent rewrite passes; anything past the old length is
    // still read, so a duplicate or changed critical setting there is
    // refused, and a file past the size limit is refused.
    let padding = "x_setting = \"0\"\n".repeat(400);
    let grown =
        format!("config_save_on_exit = \"true\"\n{padding}savefile_directory = \"~/ra/saves\"\n");
    assert!(grown.len() > launch.len() * 10);
    fs::write(&edited, &grown).unwrap();
    capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home)).unwrap();
    for late in [
        "savefile_directory = \"~/ra/saves\"\n",
        "savefile_directory = \"/elsewhere\"\n",
    ] {
        fs::write(&edited, format!("{grown}{late}")).unwrap();
        assert!(
            capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home))
                .unwrap_err()
                .contains("savefile_directory is given more than once")
        );
    }
    let changed_late =
        format!("config_save_on_exit = \"true\"\n{padding}savefile_directory = \"~/elsewhere\"\n");
    fs::write(&edited, changed_late).unwrap();
    assert!(
        capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home))
            .unwrap_err()
            .contains("savefile_directory changed")
    );
    let oversize = fs::File::create(&edited).unwrap();
    oversize.set_len(MAX_FILE + 1).unwrap();
    assert!(
        capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home))
            .unwrap_err()
            .contains("size limit")
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn failed_cheat_sessions_name_their_game_core_and_time_newest_first() {
    // Owner 2026-12-03: cheat-tracking warnings are scoped to the affected
    // game and say which emulator and when. Only Play with cheats sessions
    // whose tracking failed are listed; plain-Play refusals and successful
    // sessions are not.
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let receipt = |session: &str, reason: Option<String>| Receipt {
        version: 1,
        session: session.into(),
        context: ctx.clone(),
        origins: Vec::new(),
        reason,
    };
    let failed = |why: &str| Some(capture::session_failure(true, why.into()));
    let listed = failures_from(vec![
        (
            receipt("older", failed("Incomplete observed cartridge lifecycle")),
            100,
        ),
        (
            receipt(
                "plain",
                Some(capture::session_failure(false, "plain refusal".into())),
            ),
            300,
        ),
        (receipt("fine", None), 400),
        (
            receipt(
                "newer",
                failed("Launch settings changed during the session"),
            ),
            200,
        ),
        (
            receipt(
                "before",
                Some(capture::session_failure(
                    true,
                    SAVE_MADE_BEFORE_TRACKING.into(),
                )),
            ),
            150,
        ),
        (
            receipt(
                "plain-before",
                Some(capture::session_failure(
                    false,
                    SAVE_MADE_BEFORE_TRACKING.into(),
                )),
            ),
            160,
        ),
    ]);
    let sessions: Vec<_> = listed.iter().map(|f| f.session.as_str()).collect();
    assert_eq!(sessions, ["newer", "before", "older"]);
    // A save made before tracking is its own kind of note, not a failure;
    // a plain Play session with the same cause is not listed.
    assert_eq!(listed[1].kind, CheatTrackingNotice::MadeBeforeTracking);
    assert_eq!(listed[1].reason, CHEAT_TRACKING_BEFORE_TRACKING);
    assert!(!listed[1].reason.starts_with(CHEAT_TRACKING_UNVERIFIED));
    assert_eq!(listed[0].kind, CheatTrackingNotice::Failed);
    assert!(CheatTracking::Failed(CHEAT_TRACKING_BEFORE_TRACKING.into()).is_made_before_tracking());
    assert!(
        !CheatTracking::Failed(format!("{CHEAT_TRACKING_UNVERIFIED}x")).is_made_before_tracking()
    );
    assert!(
        !CheatTracking::Unsupported(CHEAT_TRACKING_BEFORE_TRACKING.into())
            .is_made_before_tracking()
    );
    let newest = &listed[0];
    assert_eq!(newest.game_sha256, ctx.cartridge.sha256);
    assert_eq!(newest.cartridge_path, ctx.cartridge.path);
    assert_eq!(newest.core, ctx.core.path);
    assert_eq!(newest.when, 200);
    assert_eq!(newest.reason, "Launch settings changed during the session");
}

/// S4 (AIO Collection 2): plain Play reads the person's own settings file,
/// which RetroArch may rewrite on exit, also as a new file. The end check
/// reads the file now at the path (not the descriptor held since launch),
/// accepts the same bytes or an equivalent rewrite, and refuses a changed
/// critical setting, a hard link and a symlink.
#[test]
fn plain_play_accepts_retroarchs_own_rewrite_of_the_real_settings_file() {
    let t = tempfile::tempdir().unwrap();
    let home = t.path().join("home");
    let (scope, _) = cheat_launch(
        t.path(),
        &format!(
            "video_scale = \"3\"\nconfig_save_on_exit = \"true\"\nsavefile_directory = \"{h}/ra/saves\"\n",
            h = home.display()
        ),
        &t.path().join("generated"),
    );
    let cfg = scope.configuration.path.clone();
    let launch = fs::read(&cfg).unwrap();
    let (_, held) = object(&cfg).unwrap();
    let check =
        || capture::settings_at_path_mean_the_same(&scope.configuration, &launch, Some(&home));
    check().unwrap();
    // Rewritten as a new file (new inode, sorted, path under HOME as "~/",
    // another setting changed): the held descriptor would still read the old
    // bytes, the path check reads the new ones and accepts them.
    let replacement = t.path().join("retroarch.cfg.tmp");
    fs::write(
        &replacement,
        "config_save_on_exit = \"true\"\nsavefile_directory = \"~/ra/saves\"\nvideo_scale = \"2\"\n",
    )
    .unwrap();
    fs::rename(&replacement, &cfg).unwrap();
    check().unwrap();
    // The old descriptor still reads the launch bytes: only the path shows
    // what RetroArch left.
    assert_eq!(
        capture::read_held(&held, &scope.configuration).unwrap(),
        launch
    );
    let now = Scope {
        configuration: object(&cfg).unwrap().0,
        ..scope.clone()
    };
    assert_ne!(now, scope);
    assert!(capture::same_scope(&now, &scope, true));
    assert!(!capture::same_scope(&now, &scope, false));
    let elsewhere = Scope {
        saves: t.path().join("elsewhere"),
        ..now.clone()
    };
    assert!(!capture::same_scope(&elsewhere, &scope, true));
    let moved = Scope {
        configuration: Object {
            path: t.path().join("other.cfg"),
            ..now.configuration.clone()
        },
        ..now.clone()
    };
    assert!(!capture::same_scope(&moved, &scope, true));
    // A changed save folder setting is refused, through a new file too.
    fs::write(
        &replacement,
        "config_save_on_exit = \"true\"\nsavefile_directory = \"~/elsewhere\"\n",
    )
    .unwrap();
    fs::rename(&replacement, &cfg).unwrap();
    assert!(check().unwrap_err().contains("savefile_directory changed"));
    // A hard-linked or symlinked settings file is never read as the person's.
    fs::write(&cfg, &launch).unwrap();
    check().unwrap();
    fs::hard_link(&cfg, t.path().join("second-name.cfg")).unwrap();
    assert!(check().unwrap_err().contains("hard-linked"));
    fs::remove_file(t.path().join("second-name.cfg")).unwrap();
    fs::write(&replacement, &launch).unwrap();
    fs::remove_file(&cfg).unwrap();
    std::os::unix::fs::symlink(&replacement, &cfg).unwrap();
    assert!(check().is_err());
}
