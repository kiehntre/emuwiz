//! Stage B: whether Play should start with the cheats a person turned on for
//! this game in EmuWiz's cheat library (Game Details). Play with cheats then
//! runs on EmuWiz's own checked-write engine (Cheat Finder's session in its
//! ordinary-Play mode, with the player's real saves backed up first), so
//! cheats can be switched on and off while the game runs.
//!
//! Plain Play is never slowed or changed for a game without cheats: the
//! library is only consulted for a cartridge-sized file whose core has an
//! EmuWiz cheat rule, outside any archive.

use archivefs_core::cheat_finder::cheat_store::{CheatStore, GameKey};
use archivefs_core::cheat_finder::native_export;
use archivefs_core::launch::RetroArchLaunchRequest;

/// The largest game file looked at for cheats at Play (the cartridge
/// machines with cheat rules are all far smaller).
const MAX_GAME_BYTES: u64 = 8 * 1024 * 1024;

/// Whether this launch should go through the cheat launch: the core has an
/// EmuWiz cheat rule, the file is a plain cartridge-sized file outside any
/// archive, and at least one cheat is on for exactly this file. Reads the
/// file only when the first checks pass. Any doubt is `false` (plain Play).
pub(crate) fn has_cheats_on(request: &RetroArchLaunchRequest) -> bool {
    let content = &request.selected_content_path;
    if !native_export::has_rule_for_core(&request.core_stem)
        || archivefs_core::archive_mount_stage::is_staged_request(
            content,
            &request.expected_platform_id,
        )
    {
        return false;
    }
    let Some(size) = std::fs::symlink_metadata(content)
        .ok()
        .filter(|m| m.file_type().is_file() && m.len() <= MAX_GAME_BYTES)
        .map(|m| m.len())
    else {
        return false;
    };
    let Ok(root) = CheatStore::default_root() else {
        return false;
    };
    // Opening runs the store's recovery; a store that cannot be opened has
    // no usable cheats.
    let Ok(store) = CheatStore::open(&root) else {
        return false;
    };
    // Only a file the size of a game with cheats is read at all.
    if !store.game_sizes().is_ok_and(|sizes| sizes.contains(&size)) {
        return false;
    }
    let Ok(key) = GameKey::of_file(content) else {
        return false;
    };
    store
        .list(&key)
        .is_ok_and(|cheats| cheats.iter().any(|c| c.enabled))
}
