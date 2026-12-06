-- Records the database engine upgrade to DuckDB 2.0. Its real purpose is to be a
-- pending migration: the runner copies every existing book to <book>.bak-v12 before
-- the new engine first writes to it, so the old release can still open the copy.
-- Portable SQL.
CREATE TABLE IF NOT EXISTS engine_upgrades (
    engine VARCHAR PRIMARY KEY,
    upgraded_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
);
INSERT INTO engine_upgrades (engine) VALUES ('DuckDB 2.0.1');
