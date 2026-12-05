//! Plain words for a library change that could not be saved because the
//! library database stayed busy for the whole bounded wait.
//!
//! The database gives up after its busy wait and reports "database is
//! locked". That is true but says nothing a player can act on. Only the
//! wording is decided here: nothing is retried and no lock is looked at. The
//! cause is not known at this point (another EmuWiz window, or an earlier
//! task held up by a drive that is not answering), so neither is claimed.

/// What a failed save left behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Saved {
    /// The change is saved whole or not at all.
    Nothing,
    /// The work saves in several steps; steps before the failure stay.
    Earlier,
}

const BUSY: &str = "EmuWiz could not save this because the library is busy with another task.";
const ADVICE: &str = "Try again shortly. If it keeps happening, close any other EmuWiz window; a \
                      drive that is not responding can also keep the library busy until it \
                      answers.";

/// Whether this error text is the database giving up on a busy library.
pub(crate) fn is_busy(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("database is locked") || lower.contains("database table is locked")
}

/// The plain message for a busy library, or `None` for any other error,
/// which keeps its own text.
pub(crate) fn plain(raw: &str, saved: Saved) -> Option<String> {
    is_busy(raw).then(|| {
        let kept = match saved {
            Saved::Nothing => "Nothing was changed, so your change was not saved.",
            Saved::Earlier => "What was saved before this stays; the rest was not saved.",
        };
        format!("{BUSY} {kept} {ADVICE}")
    })
}

/// The feedback for a failed action: the plain message with the error's
/// own words as its details when the library was busy, the error otherwise.
pub(crate) fn failed(raw: String, saved: Saved) -> crate::app::ActionFeedback {
    let plain = plain(&raw, saved);
    let (message, more_information) = match plain {
        Some(plain) => (plain, Some(raw)),
        None => (raw, None),
    };
    crate::app::ActionFeedback {
        succeeded: false,
        message,
        cleanup: None,
        warning: None,
        more_information,
    }
}

/// Whether this text is already the plain message.
pub(crate) fn is_plain(message: &str) -> bool {
    message.starts_with(BUSY)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = "database error: failed to add the game: database is locked";

    #[test]
    fn a_busy_library_is_said_plainly_for_a_change_saved_whole_or_not_at_all() {
        assert_eq!(
            plain(RAW, Saved::Nothing).as_deref(),
            Some(
                "EmuWiz could not save this because the library is busy with another task. \
                 Nothing was changed, so your change was not saved. Try again shortly. If it \
                 keeps happening, close any other EmuWiz window; a drive that is not responding \
                 can also keep the library busy until it answers."
            )
        );
    }

    #[test]
    fn a_busy_library_during_work_saved_in_steps_does_not_say_nothing_changed() {
        let shown = plain(
            "database error: failed to refresh source folder: database is locked",
            Saved::Earlier,
        )
        .unwrap();
        assert!(shown.contains("What was saved before this stays; the rest was not saved."));
        assert!(!shown.contains("Nothing was changed"));
        assert!(is_plain(&shown));
    }

    #[test]
    fn a_failed_action_keeps_the_errors_own_words_as_details_only_when_busy() {
        let busy = failed(RAW.to_string(), Saved::Nothing);
        assert!(!busy.succeeded);
        assert!(is_plain(&busy.message));
        assert!(busy.message.contains("Nothing was changed"));
        assert_eq!(busy.more_information.as_deref(), Some(RAW));

        let stepped = failed(RAW.to_string(), Saved::Earlier);
        assert!(stepped.message.contains("What was saved before this stays"));

        let other = failed(
            "database error: no platform alias matches 'x'".into(),
            Saved::Nothing,
        );
        assert_eq!(
            other.message,
            "database error: no platform alias matches 'x'"
        );
        assert_eq!(other.more_information, None);
    }

    #[test]
    fn a_locked_table_counts_as_busy() {
        assert!(is_busy(
            "database error: failed to save: database table is locked"
        ));
    }

    #[test]
    fn other_database_errors_keep_their_own_text() {
        for raw in [
            "database error: failed to read schema version: not a database",
            "database error: failed to add the game: UNIQUE constraint failed",
            "database error: disk I/O error",
            "scanner error: /games: Permission denied (os error 13)",
        ] {
            assert_eq!(plain(raw, Saved::Nothing), None, "{raw}");
            assert!(!is_plain(raw));
        }
    }
}
