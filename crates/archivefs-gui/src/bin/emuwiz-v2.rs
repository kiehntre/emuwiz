//! Developer-compatible name for the authoritative native EmuWiz GUI v2.
fn main() -> eframe::Result<()> {
    let result = archivefs_gui::gui_v2::run();
    // The window is gone. A database worker still in the middle of its
    // work is waited for here, never ended half-way.
    archivefs_gui::finish_before_exit();
    result
}
