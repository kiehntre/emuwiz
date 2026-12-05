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
-- Like every table that names a Library row: a write here marks any
-- Discovery import record of that row as touched, so that import's Undo
-- stops for review instead of removing a row something else now relies on.
-- An installed game's row is never one an import made, so these normally
-- match nothing; they hold if that is ever untrue.
CREATE TRIGGER discovery_touch_installed_games_insert AFTER INSERT ON installed_games
BEGIN UPDATE discovery_import_records SET touched=1 WHERE archive_id = NEW.archive_id; END;
CREATE TRIGGER discovery_touch_installed_games_update AFTER UPDATE ON installed_games
BEGIN UPDATE discovery_import_records SET touched=1 WHERE archive_id = OLD.archive_id OR archive_id = NEW.archive_id; END;
CREATE TRIGGER discovery_touch_installed_games_delete AFTER DELETE ON installed_games
BEGIN UPDATE discovery_import_records SET touched=1 WHERE archive_id = OLD.archive_id; END;
CREATE TABLE installed_game_hidden (
    installer TEXT NOT NULL,
    platform  TEXT NOT NULL,
    stable_id TEXT NOT NULL,
    hidden_at TEXT NOT NULL,
    PRIMARY KEY (installer, platform, stable_id)
);
