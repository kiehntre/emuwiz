-- Schema 31: games an emulator already has installed, as Library entries.
-- An installed game is an `archives` row of kind 'installed_game' whose
-- location is the installation folder, under a `source_folders` row of role
-- 'installed_games' that is never part of the configuration (so no scan is
-- given it). These two tables hold what makes it the same game across
-- rescans and restarts, and what the player chose to hide. They hold no file
-- contents, and nothing in an installation is ever written.
--
-- Minimum reader 31: an older build would read an installed game's row as
-- one of the player's own files, so no older build reads this database.
-- Additive: no existing table or row changes.
CREATE TABLE installed_games (
    archive_id    INTEGER PRIMARY KEY REFERENCES archives(id) ON DELETE CASCADE,
    installer     TEXT NOT NULL,
    platform      TEXT NOT NULL,
    stable_id     TEXT NOT NULL,
    last_check    TEXT NOT NULL,
    last_check_at TEXT NOT NULL
);
CREATE INDEX installed_games_identity ON installed_games(installer, platform, stable_id);
CREATE TABLE installed_game_hidden (
    installer TEXT NOT NULL,
    platform  TEXT NOT NULL,
    stable_id TEXT NOT NULL,
    hidden_at TEXT NOT NULL,
    PRIMARY KEY (installer, platform, stable_id)
);
