ALTER TABLE printers ADD COLUMN watchdog_event_id TEXT;
ALTER TABLE printers ADD COLUMN watchdog_reset_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE printers ADD COLUMN watchdog_reset_reason TEXT;
ALTER TABLE printers ADD COLUMN watchdog_progress_stage TEXT;
ALTER TABLE printers ADD COLUMN watchdog_reported_at INTEGER;
