//! Starting a Xenia that has never run, so that it makes its own settings.
//!
//! Checked against the Xenia Canary AppImage in an empty scratch home: its
//! first start with no game creates `<XDG data home>/Xenia` and
//! `xenia-canary.config.toml` in it. EmuWiz creates neither; it only starts
//! the program the person chose and looks again afterwards.

use std::path::Path;

use crate::launch::process_spawn::{
    PreparedProcessCommand, spawn_watched_process_with_environment,
};
use crate::patch_manager::validate_chosen_xenia_executable;

/// Starts the chosen Xenia program with no game and with `data_home` as its
/// data home, and returns its process id. The program is checked first
/// ([`validate_chosen_xenia_executable`]); it is not stopped, watched for or
/// restarted afterwards: the person closes it.
pub fn start_xenia_for_first_setup(executable: &Path, data_home: &Path) -> Result<u32, String> {
    validate_chosen_xenia_executable(executable).map_err(|blocker| blocker.detail)?;
    if !data_home.is_absolute() {
        return Err("the data folder is not an absolute path".into());
    }
    let command = PreparedProcessCommand {
        executable: executable.to_path_buf(),
        arguments: Vec::new(),
        working_directory: None,
    };
    spawn_watched_process_with_environment(
        &command,
        &[("XDG_DATA_HOME".into(), data_home.as_os_str().to_os_string())],
    )
    .map(|process| process.pid)
    .map_err(|error| format!("Xenia could not be started: {error}"))
}
