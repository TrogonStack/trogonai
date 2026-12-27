PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS definitions (
    name TEXT PRIMARY KEY, recipe TEXT NOT NULL, version TEXT NOT NULL,
    enabled INTEGER NOT NULL, plan TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, version TEXT NOT NULL,
    plan TEXT NOT NULL, trigger TEXT NOT NULL, profile TEXT NOT NULL,
    status TEXT NOT NULL, decision TEXT NOT NULL, work TEXT NOT NULL,
    created TEXT NOT NULL, subject TEXT NOT NULL DEFAULT '',
    output TEXT NOT NULL DEFAULT '', error TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS jobs_by_status ON jobs(status);
CREATE TABLE IF NOT EXISTS sessions (
    run TEXT REFERENCES jobs(id), occurrence TEXT NOT NULL,
    status TEXT NOT NULL, session TEXT NOT NULL DEFAULT '', output TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(run, occurrence)
);
CREATE TABLE IF NOT EXISTS activity (
    recorded TEXT NOT NULL, actor TEXT NOT NULL, action TEXT NOT NULL,
    target TEXT NOT NULL, revision TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deliveries (
    source TEXT NOT NULL, delivery TEXT NOT NULL, fingerprint TEXT NOT NULL,
    PRIMARY KEY(source, delivery)
);
UPDATE jobs SET status='queued' WHERE status='running';
CREATE TABLE IF NOT EXISTS polls (
    run TEXT REFERENCES jobs(id), occurrence TEXT NOT NULL, revision TEXT NOT NULL,
    handler TEXT NOT NULL, config TEXT NOT NULL, due INTEGER NOT NULL,
    PRIMARY KEY(run, occurrence)
);
CREATE INDEX IF NOT EXISTS poll_deadlines ON polls(due);
CREATE TABLE IF NOT EXISTS cursors (
    run TEXT REFERENCES jobs(id), watch TEXT NOT NULL, value TEXT NOT NULL,
    PRIMARY KEY(run, watch)
);
CREATE TABLE IF NOT EXISTS github_watch_history (
    run TEXT NOT NULL REFERENCES jobs(id), watch TEXT NOT NULL, key TEXT NOT NULL,
    PRIMARY KEY(run, watch, key)
) WITHOUT ROWID;
