ALTER TABLE schedules_projection
    ADD COLUMN catchup_window_seconds BIGINT,
    ADD COLUMN catchup_window_nanos INTEGER,
    ADD CONSTRAINT schedule_catchup_window_valid CHECK (
        (catchup_window_seconds IS NULL AND catchup_window_nanos IS NULL)
        OR (
            catchup_window_seconds IS NOT NULL AND catchup_window_nanos IS NOT NULL
            AND catchup_window_seconds BETWEEN 0 AND 315576000000
            AND catchup_window_nanos BETWEEN 0 AND 999999999
            AND (catchup_window_seconds < 315576000000 OR catchup_window_nanos = 0)
        )
    );
