use super::*;
use crate::safe_read::TrustedRoots;
use std::os::unix::fs::PermissionsExt;

/// A stand-in for rom-converto with the same argument shape. `compress`
/// writes a marker line followed by the gzip of the input; `decompress`
/// reverses it. `hook` runs after the operation with `$op`, `$in`, `$out`.
fn fake_tool(dir: &Path, hook: &str) -> RecompressTool {
    let path = dir.join("fake-rom-converto-cli");
    fs::write(
        &path,
        format!(
            r#"#!/bin/sh
set -eu
[ "$1" = "--no-update-check" ] || exit 64
shift
if [ "$1" = "--version" ]; then echo "rom-converto 0.15.0"; exit 0; fi
[ "$2" = "--no-cache" ] && [ "$4" = "--on-conflict" ] && [ "$5" = "error" ] || exit 64
case "$1" in dol|rvl) ;; *) exit 64 ;; esac
op=$3; in=$6; out=$7
[ ! -e "$out" ] || exit 1
[ -n "$HOME" ] && [ -d "$HOME" ] || exit 65
case "$op" in
  compress) {{ printf 'FAKERVZ\n'; gzip -c "$in"; }} > "$out" ;;
  decompress) tail -c +9 "$in" | gzip -dc > "$out" ;;
  *) exit 64 ;;
esac
{hook}
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    // A script written and run at once can meet ETXTBSY ("Text file busy")
    // when another test thread forks while the write handle is still open:
    // a kernel race in this test's setup, not a property of the tool. Try
    // again briefly, as sram_provenance's probe does.
    let mut tries = 0;
    loop {
        match RecompressTool::probe_with(&path, Isolation::Direct) {
            Err(error) if tries < 5 && error.to_string().contains("Text file busy") => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            other => return other.unwrap(),
        }
    }
}

fn gamecube_iso(path: &Path) -> Vec<u8> {
    let mut bytes: Vec<u8> = (0..96 * 1024u32).map(|i| (i % 251) as u8).collect();
    bytes[0x18..0x1c].fill(0);
    bytes[0x1c..0x20].copy_from_slice(&GAMECUBE_MAGIC);
    fs::write(path, &bytes).unwrap();
    bytes
}

struct Fixture {
    dir: tempfile::TempDir,
    source: PathBuf,
    destination: PathBuf,
    original: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("games")).unwrap();
        let source = dir.path().join("games/Game.iso");
        let original = gamecube_iso(&source);
        let destination = dir.path().join("games/Game.rvz");
        Self {
            dir,
            source,
            destination,
            original,
        }
    }
    fn options(&self) -> RepairExecutionOptions {
        RepairExecutionOptions {
            trusted: TrustedRoots::from_paths([self.dir.path()]),
            journal_dir: self.dir.path().join("journal"),
            audit_cache: crate::dat::sources::audit_cache::AuditCacheConfig::Disabled,
        }
    }
    fn plan(&self, tool: &RecompressTool, mode: RecompressSourceMode) -> RecompressPlan {
        plan_recompress(
            &self.source,
            &self.destination,
            RecompressRoute::GameCubeIsoToRvz,
            tool,
            mode,
            None,
        )
        .unwrap()
    }
    /// Names in the games folder, sorted: proves no stage or stray file is left.
    fn games(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir.path().join("games"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
    fn journals(&self) -> usize {
        fs::read_dir(self.dir.path().join("journal")).map_or(0, Iterator::count)
    }
}

fn never() -> AtomicBool {
    AtomicBool::new(false)
}

#[test]
fn round_trip_is_proven_then_published_and_undo_withdraws_only_the_output() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::KeepSource);
    let mut phases = Vec::new();
    let (receipt, mut transaction) =
        execute_recompress_with_progress(&plan, &fx.options(), None, &never(), &mut |phase| {
            phases.push(phase.step())
        })
        .unwrap();
    assert_eq!(phases, [1, 2, 3]);

    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
    assert!(fx.destination.is_file());
    assert_eq!(receipt.source_sha256, receipt.restored_sha256);
    assert_eq!(receipt.restored_bytes, fx.original.len() as u64);
    assert_eq!(
        receipt.output_bytes,
        fs::metadata(&fx.destination).unwrap().len()
    );
    assert_eq!(
        receipt.saved_bytes,
        fx.original.len() as i64 - receipt.output_bytes as i64
    );
    assert_eq!(receipt.tool_version, "rom-converto 0.15.0");
    assert_eq!(receipt.tool_sha256.len(), 64);
    assert_eq!(receipt.compress_argv[1], "dol");
    assert_eq!(receipt.emulator_compatibility, "not tested");
    assert_eq!(
        transaction.source_cleanup,
        RecompressSourceCleanup::NotRequested
    );
    // The receipt is in the journal and survives a restart.
    assert!(is_lossless_recompress_output(
        &transaction.output.transaction
    ));
    let journal = fx.dir.path().join("journal");
    let reloaded = load_recompress_transaction(&journal, &receipt.transaction_id).unwrap();
    assert_eq!(
        receipt_of(&reloaded.output.transaction),
        Some(receipt.clone())
    );
    // The stage holds nothing: no restored copy, no tool home.
    let stage = transaction.staged_path.parent().unwrap().to_path_buf();
    assert_eq!(fs::read_dir(&stage).unwrap().count(), 0);

    let result = rollback_recompress(&mut transaction, &journal, &never()).unwrap();
    assert_eq!(result, RollbackResult::FullyRolledBack);
    assert_eq!(fx.games(), ["Game.iso"]);
    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
}

#[test]
fn quarantine_moves_the_original_aside_and_undo_after_restart_restores_it() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::QuarantineSource);
    let quarantine = fx.dir.path().join("quarantine");
    let (receipt, transaction) =
        execute_recompress(&plan, &fx.options(), Some(&quarantine), &never()).unwrap();
    let RecompressSourceCleanup::Quarantined(kept) = transaction.source_cleanup.clone() else {
        panic!("{:?}", transaction.source_cleanup);
    };
    let kept = &kept;
    assert!(kept.starts_with(quarantine.join(RECOMPRESS_QUARANTINE_SUBDIR)));
    assert_eq!(fs::read(kept).unwrap(), fx.original);
    assert!(fs::symlink_metadata(&fx.source).is_err());
    assert!(fx.destination.is_file());
    drop(transaction);

    let journal = fx.dir.path().join("journal");
    let mut reloaded = load_recompress_transaction(&journal, &receipt.transaction_id).unwrap();
    assert!(reloaded.source_quarantine.is_some());
    let result = rollback_recompress(&mut reloaded, &journal, &never()).unwrap();
    assert_eq!(result, RollbackResult::FullyRolledBack);
    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
    assert_eq!(fx.games(), ["Game.iso"]);
    assert!(fs::symlink_metadata(kept).is_err());
}

#[test]
fn undo_keeps_the_verified_output_when_the_original_is_not_proven() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::KeepSource);
    let (_, mut transaction) = execute_recompress(&plan, &fx.options(), None, &never()).unwrap();
    // The original was changed by something else after the conversion.
    fs::write(&fx.source, b"different").unwrap();
    let error = rollback_recompress(&mut transaction, &fx.dir.path().join("journal"), &never())
        .unwrap_err();
    assert!(error.contains("verified output is kept"), "{error}");
    assert!(fx.destination.is_file());
}

#[test]
fn quarantine_without_a_folder_is_refused_before_anything_is_written() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::QuarantineSource);
    let error = execute_recompress(&plan, &fx.options(), None, &never()).unwrap_err();
    assert!(matches!(error, RecompressError::Refused(_)), "{error}");
    assert_eq!(fx.games(), ["Game.iso"]);
}

#[test]
fn a_restore_that_differs_publishes_nothing_and_leaves_no_stage() {
    for hook in [
        // One extra byte, one flipped leading byte, and a truncated restore.
        r#"[ "$op" != decompress ] || printf x >> "$out""#,
        r#"[ "$op" != decompress ] || printf z | dd of="$out" bs=1 conv=notrunc 2>/dev/null"#,
        r#"[ "$op" != decompress ] || : > "$out""#,
    ] {
        let fx = Fixture::new();
        let tool = fake_tool(fx.dir.path(), hook);
        let plan = fx.plan(&tool, RecompressSourceMode::QuarantineSource);
        let quarantine = fx.dir.path().join("quarantine");
        let error =
            execute_recompress(&plan, &fx.options(), Some(&quarantine), &never()).unwrap_err();
        assert!(
            matches!(error, RecompressError::VerificationFailed(_)),
            "{error}"
        );
        assert_eq!(fx.games(), ["Game.iso"], "{hook}");
        assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
        assert_eq!(fx.journals(), 0);
        assert!(!quarantine.exists());
    }
}

#[test]
fn a_failing_or_silent_tool_publishes_nothing() {
    for (hook, verification) in [
        (r#"[ "$op" != compress ] || exit 3"#, false),
        (r#"[ "$op" != compress ] || rm -f "$out""#, false),
        (r#"[ "$op" != decompress ] || exit 3"#, true),
        (r#"[ "$op" != decompress ] || rm -f "$out""#, true),
    ] {
        let fx = Fixture::new();
        let tool = fake_tool(fx.dir.path(), hook);
        let plan = fx.plan(&tool, RecompressSourceMode::KeepSource);
        let error = execute_recompress(&plan, &fx.options(), None, &never()).unwrap_err();
        match error {
            RecompressError::ToolFailed(_) => assert!(!verification, "{hook}"),
            RecompressError::VerificationFailed(_) => assert!(verification, "{hook}"),
            other => panic!("{hook}: {other}"),
        }
        assert_eq!(fx.games(), ["Game.iso"], "{hook}");
        assert_eq!(fx.journals(), 0);
    }
}

#[test]
fn an_original_that_changes_during_conversion_is_stale_and_nothing_is_published() {
    let fx = Fixture::new();
    let source = fx.source.display().to_string();
    // The round trip of the bytes the tool read still matches, so only the
    // revalidation of the original can catch this.
    let tool = fake_tool(
        fx.dir.path(),
        &format!(r#"[ "$op" != decompress ] || touch -d '2001-01-01' '{source}'"#),
    );
    let plan = fx.plan(&tool, RecompressSourceMode::KeepSource);
    let error = execute_recompress(&plan, &fx.options(), None, &never()).unwrap_err();
    assert!(matches!(error, RecompressError::StaleSource(_)), "{error}");
    assert_eq!(fx.games(), ["Game.iso"]);
    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);

    // Changed between review and execution: refused before the tool runs.
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::KeepSource);
    let mut changed = fx.original.clone();
    changed[4096] ^= 1;
    fs::write(&fx.source, &changed).unwrap();
    let error = execute_recompress(&plan, &fx.options(), None, &never()).unwrap_err();
    assert!(matches!(error, RecompressError::StaleSource(_)), "{error}");
    assert_eq!(fx.games(), ["Game.iso"]);
}

#[test]
fn a_file_that_appears_at_the_destination_is_never_replaced() {
    let fx = Fixture::new();
    let destination = fx.destination.display().to_string();
    let tool = fake_tool(
        fx.dir.path(),
        &format!(r#"[ "$op" != decompress ] || printf mine > '{destination}'"#),
    );
    let plan = fx.plan(&tool, RecompressSourceMode::QuarantineSource);
    let quarantine = fx.dir.path().join("quarantine");
    let error = execute_recompress(&plan, &fx.options(), Some(&quarantine), &never()).unwrap_err();
    assert!(
        matches!(error, RecompressError::VerificationFailed(_)),
        "{error}"
    );
    assert_eq!(fs::read(&fx.destination).unwrap(), b"mine");
    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
    assert_eq!(fx.games(), ["Game.iso", "Game.rvz"]);
}

#[test]
fn unsafe_sources_and_destinations_are_refused_at_planning() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let games = fx.dir.path().join("games");
    let plan = |source: &Path, destination: &Path, route, free| {
        plan_recompress(
            source,
            destination,
            route,
            &tool,
            RecompressSourceMode::KeepSource,
            free,
        )
    };
    let gc = RecompressRoute::GameCubeIsoToRvz;
    let refused = |result: Result<RecompressPlan, RecompressError>, what: &str| {
        assert!(
            matches!(result, Err(RecompressError::Refused(_))),
            "{what}: {result:?}"
        );
    };

    // A link to a real image, and a real image reached through a linked folder.
    let link = games.join("Link.iso");
    std::os::unix::fs::symlink(&fx.source, &link).unwrap();
    refused(
        plan(&link, &games.join("Link.rvz"), gc, None),
        "symlink source",
    );
    let linked_dir = fx.dir.path().join("linked");
    std::os::unix::fs::symlink(&games, &linked_dir).unwrap();
    refused(
        plan(&linked_dir.join("Game.iso"), &fx.destination, gc, None),
        "symlinked source folder",
    );
    refused(
        plan(&fx.source, &linked_dir.join("Game.rvz"), gc, None),
        "symlinked destination folder",
    );
    // No clobber, including a dangling link at the destination.
    let taken = games.join("Taken.rvz");
    fs::write(&taken, b"keep").unwrap();
    refused(plan(&fx.source, &taken, gc, None), "existing destination");
    assert_eq!(fs::read(&taken).unwrap(), b"keep");
    let dangling = games.join("Dangling.rvz");
    std::os::unix::fs::symlink(games.join("nowhere"), &dangling).unwrap();
    refused(plan(&fx.source, &dangling, gc, None), "dangling link");
    // Wrong shapes.
    refused(plan(&fx.source, &fx.source, gc, None), "same path");
    refused(
        plan(&fx.source, &games.join("Game.iso.bak"), gc, None),
        "destination extension",
    );
    refused(
        plan(Path::new("Game.iso"), &fx.destination, gc, None),
        "relative source",
    );
    refused(
        plan(
            &fx.source,
            &fx.destination,
            RecompressRoute::WiiIsoToRvz,
            None,
        ),
        "GameCube image on the Wii route",
    );
    let not_a_disc = games.join("Other.iso");
    fs::write(&not_a_disc, vec![7u8; 4096]).unwrap();
    refused(
        plan(&not_a_disc, &games.join("Other.rvz"), gc, None),
        "no disc magic",
    );
    let wrong_extension = games.join("Game.bin");
    fs::copy(&fx.source, &wrong_extension).unwrap();
    refused(
        plan(&wrong_extension, &fx.destination, gc, None),
        "source extension",
    );
    // Free space: two full copies plus the margin.
    let needed = required_free_bytes(fx.original.len() as u64);
    assert!(matches!(
        plan(&fx.source, &fx.destination, gc, Some(needed - 1)),
        Err(RecompressError::InsufficientSpace { .. })
    ));
    assert!(plan(&fx.source, &fx.destination, gc, Some(needed)).is_ok());
    assert!(!fx.destination.exists());
}

#[test]
fn cancellation_before_the_start_writes_nothing() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::KeepSource);
    let error = execute_recompress(&plan, &fx.options(), None, &AtomicBool::new(true)).unwrap_err();
    assert!(matches!(error, RecompressError::Cancelled));
    assert_eq!(fx.games(), ["Game.iso"]);
}

#[test]
fn a_converter_replaced_after_the_check_is_not_run() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::KeepSource);
    let mut script = fs::read(&tool.path).unwrap();
    script.extend_from_slice(b"\n# changed\n");
    fs::write(&tool.path, script).unwrap();
    let error = execute_recompress(&plan, &fx.options(), None, &never()).unwrap_err();
    assert!(
        matches!(error, RecompressError::ToolUnavailable(_)),
        "{error}"
    );
    assert_eq!(fx.games(), ["Game.iso"]);
}

#[test]
fn the_tool_is_probed_strictly_and_never_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let tool = fake_tool(dir.path(), "");
    let link = dir.path().join("link-cli");
    std::os::unix::fs::symlink(&tool.path, &link).unwrap();
    assert!(RecompressTool::probe_with(&link, Isolation::Direct).is_err());
    let silent = dir.path().join("silent-cli");
    fs::write(&silent, "#!/bin/sh\necho something else\n").unwrap();
    fs::set_permissions(&silent, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(RecompressTool::probe_with(&silent, Isolation::Direct).is_err());
    fs::set_permissions(&tool.path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(RecompressTool::probe_with(&tool.path, Isolation::Direct).is_err());
    assert_eq!(
        rom_converto_candidates(Some(Path::new("relative"))).len(),
        2
    );
    assert_eq!(rom_converto_candidates(Some(Path::new("/h"))).len(), 4);
}

#[test]
fn the_sandbox_has_no_network_one_writable_folder_and_an_empty_environment() {
    let stage = Path::new("/library/.emuwiz-recompress-x");
    let args: Vec<String> = sandbox_args(stage, &stage.join(TOOL_HOME))
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let has = |window: &[&str]| args.windows(window.len()).any(|w| w == window);
    assert!(has(&["--ro-bind", "/", "/"]));
    assert!(has(&[
        "--bind",
        "/library/.emuwiz-recompress-x",
        "/library/.emuwiz-recompress-x"
    ]));
    assert_eq!(args.iter().filter(|arg| *arg == "--bind").count(), 1);
    for flag in [
        "--unshare-net",
        "--unshare-pid",
        "--die-with-parent",
        "--clearenv",
    ] {
        assert!(args.iter().any(|arg| arg == flag), "{flag}");
    }
    let tool = RecompressTool {
        path: PathBuf::from("/opt/rc"),
        version: "rom-converto 0.15.0".into(),
        sha256: String::new(),
        isolation: Isolation::Bubblewrap(PathBuf::from(REVIEWED_BWRAP_PATH)),
    };
    let command = tool.command(stage, &["--version".into()]);
    assert_eq!(
        Path::new(command.get_program()),
        Path::new(REVIEWED_BWRAP_PATH)
    );
    let environment: Vec<_> = command
        .get_envs()
        .map(|(key, _)| key.to_string_lossy().into_owned())
        .collect();
    assert_eq!(environment, ["HOME", "PATH"]);
}

#[test]
fn inside_the_real_sandbox_the_tool_cannot_write_outside_the_stage() {
    if !sandbox_usable() {
        return;
    }
    let fx = Fixture::new();
    let source = fx.source.display().to_string();
    let marker = fx.dir.path().join("games/escaped");
    // The tool tries to damage the original and to write beside it. Both
    // must fail inside the sandbox, and the conversion still succeeds.
    let hook = format!(
        r#"if (printf x >> '{source}') 2>/dev/null; then exit 9; fi
if (: > '{}') 2>/dev/null; then exit 9; fi"#,
        marker.display()
    );
    let mut tool = fake_tool(fx.dir.path(), &hook);
    tool.isolation = Isolation::Bubblewrap(PathBuf::from(REVIEWED_BWRAP_PATH));
    let plan = fx.plan(&tool, RecompressSourceMode::KeepSource);
    let (receipt, _) = execute_recompress(&plan, &fx.options(), None, &never()).unwrap();
    assert_eq!(receipt.source_sha256, receipt.restored_sha256);
    assert!(receipt.isolation.starts_with("bubblewrap"));
    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
    assert!(!marker.exists());
}

#[test]
fn preview_counts_only_local_regular_disc_images_and_claims_no_saving() {
    let fx = Fixture::new();
    let games = fx.dir.path().join("games");
    let wii = games.join("Wii.iso");
    let mut bytes = vec![0u8; 4096];
    bytes[0x18..0x1c].copy_from_slice(&WII_MAGIC);
    fs::write(&wii, &bytes).unwrap();
    let wii_as_gcm = games.join("Wii.gcm");
    fs::write(&wii_as_gcm, &bytes).unwrap();
    let link = games.join("Link.iso");
    std::os::unix::fs::symlink(&fx.source, &link).unwrap();
    let other = games.join("Other.iso");
    fs::write(&other, vec![1u8; 4096]).unwrap();
    let ignored = games.join("Notes.txt");
    fs::write(&ignored, b"x").unwrap();

    let preview = preview_recompress(&[
        fx.source.clone(),
        wii.clone(),
        wii_as_gcm,
        link,
        other,
        ignored,
    ]);
    let routes: Vec<_> = preview.candidates.iter().map(|c| c.route).collect();
    assert_eq!(
        routes,
        [
            RecompressRoute::GameCubeIsoToRvz,
            RecompressRoute::WiiIsoToRvz
        ]
    );
    assert_eq!(preview.candidate_bytes, fx.original.len() as u64 + 4096);
    assert_eq!(preview.skipped.len(), 3);
}

/// Real-tool acceptance, run by hand on a disposable copy only:
/// `EMUWIZ_RECOMPRESS_REAL_ISO=<scratch copy> EMUWIZ_RECOMPRESS_REAL_TOOL=<rom-converto-cli>`.
/// Converts with the sandboxed real tool, proves the round trip, checks an
/// independent restore of the published RVZ, then undoes everything.
#[test]
#[ignore = "needs a real rom-converto and a scratch copy of a GameCube or Wii ISO"]
fn real_rom_converto_round_trip_on_a_scratch_copy() {
    let (Some(iso), Some(tool)) = (
        std::env::var_os("EMUWIZ_RECOMPRESS_REAL_ISO").map(PathBuf::from),
        std::env::var_os("EMUWIZ_RECOMPRESS_REAL_TOOL").map(PathBuf::from),
    ) else {
        panic!("set EMUWIZ_RECOMPRESS_REAL_ISO and EMUWIZ_RECOMPRESS_REAL_TOOL");
    };
    let tool = RecompressTool::probe(&tool).unwrap();
    let mut header = [0u8; 0x20];
    fs::File::open(&iso)
        .unwrap()
        .read_exact(&mut header)
        .unwrap();
    let route = RecompressRoute::detect(&header).unwrap();
    let folder = iso.parent().unwrap();
    let destination = iso.with_extension("rvz");
    let options = RepairExecutionOptions {
        trusted: TrustedRoots::from_paths([folder]),
        journal_dir: folder.join("journal"),
        audit_cache: crate::dat::sources::audit_cache::AuditCacheConfig::Disabled,
    };
    let quarantine = folder.join("quarantine");
    let plan = plan_recompress(
        &iso,
        &destination,
        route,
        &tool,
        RecompressSourceMode::QuarantineSource,
        None,
    )
    .unwrap();
    let (receipt, mut transaction) =
        execute_recompress(&plan, &options, Some(&quarantine), &never()).unwrap();
    println!(
        "RECEIPT {}",
        serde_json::to_string_pretty(&receipt).unwrap()
    );
    println!("CLEANUP {:?}", transaction.source_cleanup);
    assert_eq!(receipt.source_sha256, receipt.restored_sha256);
    assert!(matches!(
        transaction.source_cleanup,
        RecompressSourceCleanup::Quarantined(_)
    ));
    assert!(fs::symlink_metadata(&iso).is_err() && destination.is_file());
    let result = rollback_recompress(&mut transaction, &options.journal_dir, &never()).unwrap();
    assert_eq!(result, RollbackResult::FullyRolledBack);
    let back = capture_identity(&iso).unwrap();
    println!(
        "UNDO original restored sha256 {} ({} bytes); output withdrawn: {}",
        regular_sha256(&back).unwrap(),
        back.size_bytes,
        fs::symlink_metadata(&destination).is_err()
    );
    assert_eq!(regular_sha256(&back).unwrap(), receipt.source_sha256);
    assert!(fs::symlink_metadata(&destination).is_err());
}

#[test]
fn undo_by_journal_id_restores_a_quarantined_original_before_withdrawing_the_output() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let journal = fx.dir.path().join("journal");
    for mode in [
        RecompressSourceMode::KeepSource,
        RecompressSourceMode::QuarantineSource,
    ] {
        let plan = fx.plan(&tool, mode);
        let quarantine = fx.dir.path().join("quarantine");
        let (receipt, _) =
            execute_recompress(&plan, &fx.options(), Some(&quarantine), &never()).unwrap();
        let outcome = rollback_output_journal(&journal, &receipt.transaction_id, &never()).unwrap();
        assert_eq!(outcome.result, RollbackResult::FullyRolledBack);
        assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
        assert_eq!(fx.games(), ["Game.iso"], "{mode:?}");
    }
    // An ordinary journal id is refused, never rolled back as a plain move.
    assert!(rollback_output_journal(&journal, "not-a-journal", &never()).is_err());
}

fn quarantined(fx: &Fixture, receipt: &RecompressReceipt) -> PathBuf {
    fx.dir
        .path()
        .join("quarantine")
        .join(RECOMPRESS_QUARANTINE_SUBDIR)
        .join(&receipt.source_sha256[..16])
        .join("Game.iso")
}

#[test]
fn a_quarantine_that_cannot_start_keeps_both_files_and_undo_still_works() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::QuarantineSource);
    // The quarantine "folder" is a file, so nothing can be created in it.
    let blocked = fx.dir.path().join("quarantine");
    fs::write(&blocked, b"not a folder").unwrap();
    let (_, mut transaction) =
        execute_recompress(&plan, &fx.options(), Some(&blocked), &never()).unwrap();
    assert!(matches!(
        transaction.source_cleanup,
        RecompressSourceCleanup::QuarantineFailed {
            source_restored: true,
            ..
        }
    ));
    assert_eq!(fx.games().len(), 3, "original, RVZ and the empty stage");
    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
    let journal = fx.dir.path().join("journal");
    let result = rollback_recompress(&mut transaction, &journal, &never()).unwrap();
    assert_eq!(result, RollbackResult::FullyRolledBack);
    assert_eq!(transaction.undo_leftover, None);
    assert_eq!(fx.games(), ["Game.iso"]);
}

#[test]
fn a_quarantine_that_fails_after_it_was_journaled_is_put_back_and_undo_still_works() {
    for reload in [false, true] {
        let fx = Fixture::new();
        let tool = fake_tool(fx.dir.path(), "");
        let plan = fx.plan(&tool, RecompressSourceMode::QuarantineSource);
        // Something already sits where the original would be moved to.
        let occupied = fx
            .dir
            .path()
            .join("quarantine")
            .join(RECOMPRESS_QUARANTINE_SUBDIR)
            .join(&plan.source_sha256[..16]);
        fs::create_dir_all(&occupied).unwrap();
        fs::write(occupied.join("Game.iso"), b"earlier").unwrap();
        let quarantine = fx.dir.path().join("quarantine");
        let (receipt, mut transaction) =
            execute_recompress(&plan, &fx.options(), Some(&quarantine), &never()).unwrap();
        assert!(
            matches!(
                transaction.source_cleanup,
                RecompressSourceCleanup::QuarantineFailed {
                    source_restored: true,
                    ..
                }
            ),
            "{:?}",
            transaction.source_cleanup
        );
        assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
        assert_eq!(fs::read(occupied.join("Game.iso")).unwrap(), b"earlier");
        assert!(fx.destination.is_file());

        let journal = fx.dir.path().join("journal");
        if reload {
            transaction = load_recompress_transaction(&journal, &receipt.transaction_id).unwrap();
        }
        let result = rollback_recompress(&mut transaction, &journal, &never()).unwrap();
        assert_eq!(result, RollbackResult::FullyRolledBack, "reload {reload}");
        assert_eq!(fx.games(), ["Game.iso"]);
        assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
        assert_eq!(fs::read(occupied.join("Game.iso")).unwrap(), b"earlier");
    }
}

#[test]
fn a_second_undo_changes_nothing() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::QuarantineSource);
    let quarantine = fx.dir.path().join("quarantine");
    let (receipt, _) =
        execute_recompress(&plan, &fx.options(), Some(&quarantine), &never()).unwrap();
    let journal = fx.dir.path().join("journal");
    let first = rollback_output_journal(&journal, &receipt.transaction_id, &never()).unwrap();
    assert_eq!(first.result, RollbackResult::FullyRolledBack);
    // A new RVZ made later at the same place must survive a repeated Undo.
    fs::write(&fx.destination, b"a later file").unwrap();
    let mut again = load_recompress_transaction(&journal, &receipt.transaction_id).unwrap();
    let second = rollback_recompress(&mut again, &journal, &never());
    assert!(
        matches!(second, Ok(RollbackResult::FullyRolledBack) | Err(_)),
        "{second:?}"
    );
    assert_eq!(again.undo_leftover, None);
    assert_eq!(fs::read(&fx.destination).unwrap(), b"a later file");
    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
}

#[test]
fn undo_with_the_originals_place_taken_keeps_the_rvz_and_the_quarantined_original() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::QuarantineSource);
    let quarantine = fx.dir.path().join("quarantine");
    let (receipt, _) =
        execute_recompress(&plan, &fx.options(), Some(&quarantine), &never()).unwrap();
    let rvz = fs::read(&fx.destination).unwrap();
    fs::write(&fx.source, b"someone else's file").unwrap();
    let journal = fx.dir.path().join("journal");
    let outcome = rollback_output_journal(&journal, &receipt.transaction_id, &never());
    assert!(
        !matches!(
            outcome.as_ref().map(|outcome| &outcome.result),
            Ok(RollbackResult::FullyRolledBack)
        ),
        "{outcome:?}"
    );
    assert_eq!(fs::read(&fx.destination).unwrap(), rvz);
    assert_eq!(fs::read(&fx.source).unwrap(), b"someone else's file");
    assert_eq!(fs::read(quarantined(&fx, &receipt)).unwrap(), fx.original);
}

#[test]
fn undo_after_the_original_was_already_moved_back_on_its_own_withdraws_the_rvz() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::QuarantineSource);
    let quarantine = fx.dir.path().join("quarantine");
    let (receipt, transaction) =
        execute_recompress(&plan, &fx.options(), Some(&quarantine), &never()).unwrap();
    let journal = fx.dir.path().join("journal");
    // A plain Undo of only the second journal (the original's move).
    let mut source = transaction.source_quarantine.unwrap().transaction;
    let alone = rollback_repair_transaction(&mut source, &journal, &never()).unwrap();
    assert_eq!(alone, RollbackResult::FullyRolledBack);
    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
    assert!(fx.destination.is_file(), "both exist: nothing was lost");

    let outcome = rollback_output_journal(&journal, &receipt.transaction_id, &never()).unwrap();
    assert_eq!(outcome.result, RollbackResult::FullyRolledBack);
    assert_eq!(fx.games(), ["Game.iso"]);
    assert_eq!(fs::read(&fx.source).unwrap(), fx.original);
}

#[test]
fn undo_removes_only_the_proven_output_and_reports_anything_else_in_the_stage() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let plan = fx.plan(&tool, RecompressSourceMode::KeepSource);
    let (_, mut transaction) = execute_recompress(&plan, &fx.options(), None, &never()).unwrap();
    let stage = transaction.staged_path.parent().unwrap().to_path_buf();
    // Things that are not ours appear in the staging folder afterwards.
    fs::write(stage.join("restored.iso"), b"not ours").unwrap();
    fs::create_dir(stage.join("tool-home")).unwrap();
    fs::write(stage.join("tool-home/keep"), b"not ours").unwrap();
    let journal = fx.dir.path().join("journal");
    let result = rollback_recompress(&mut transaction, &journal, &never()).unwrap();
    assert_eq!(result, RollbackResult::FullyRolledBack);
    assert!(!fx.destination.exists() && !stage.join(STAGED_OUTPUT).exists());
    assert_eq!(fs::read(stage.join("restored.iso")).unwrap(), b"not ours");
    assert_eq!(fs::read(stage.join("tool-home/keep")).unwrap(), b"not ours");
    let note = transaction.undo_leftover.clone().unwrap();
    assert!(note.contains("holds other files"), "{note}");

    // A file that is not the published one is never removed.
    let staged = fx.dir.path().join("games/.emuwiz-recompress-x/output.rvz");
    fs::create_dir(staged.parent().unwrap()).unwrap();
    fs::write(&staged, b"different").unwrap();
    let expected = transaction.output.transaction.entries[0].identity.clone();
    let note = remove_withdrawn_output(&staged, Some(&expected)).unwrap();
    assert!(
        note.contains("not the file this conversion published"),
        "{note}"
    );
    assert_eq!(fs::read(&staged).unwrap(), b"different");
    // Nor anything outside a folder with the staging prefix.
    let elsewhere = fx.dir.path().join("games/output.rvz");
    fs::write(&elsewhere, b"x").unwrap();
    assert!(remove_withdrawn_output(&elsewhere, None).is_some());
    assert!(elsewhere.exists());
}

#[test]
fn originals_in_the_recoverable_folder_are_never_offered_or_converted() {
    let fx = Fixture::new();
    let tool = fake_tool(fx.dir.path(), "");
    let kept = fx
        .dir
        .path()
        .join("games")
        .join(RECOMPRESS_QUARANTINE_SUBDIR)
        .join("0123456789abcdef");
    fs::create_dir_all(&kept).unwrap();
    let original = kept.join("Game.iso");
    fs::copy(&fx.source, &original).unwrap();
    let preview = preview_recompress(&[original.clone(), fx.source.clone()]);
    assert_eq!(preview.candidates.len(), 1);
    assert_eq!(preview.candidates[0].path, fx.source);
    assert_eq!(preview.skipped.len(), 1);
    assert!(preview.skipped[0].1.contains("recoverable folder"));
    let refused = plan_recompress(
        &original,
        &kept.join("Game.rvz"),
        RecompressRoute::GameCubeIsoToRvz,
        &tool,
        RecompressSourceMode::KeepSource,
        None,
    );
    assert!(
        matches!(refused, Err(RecompressError::Refused(_))),
        "{refused:?}"
    );
    assert!(worst_case_tool_time(0) >= Duration::from_secs(1800));
}
