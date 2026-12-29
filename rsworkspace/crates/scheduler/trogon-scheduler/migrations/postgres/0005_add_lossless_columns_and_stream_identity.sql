-- The parts of a schedule the typed columns dropped: sub-second intervals and
-- TTLs, and the timezone database release recorded with a timezone.
ALTER TABLE schedules_projection
    ADD COLUMN every_nanos INTEGER,
    ADD COLUMN delivery_ttl_nanos INTEGER,
    ADD COLUMN timezone_version TEXT;

-- Creation time of the event stream whose sequences the checkpoint counts. A
-- recreated stream restarts its sequences, so the sequence alone cannot show
-- that a checkpoint belongs to another stream. NULL (a checkpoint from before
-- this column) forces one rebuild, which also fills the columns above.
ALTER TABLE jetstream_projection_checkpoint
    ADD COLUMN stream_created_at_nanos BIGINT;
