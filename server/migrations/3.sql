-- When the capture was made, as the app tells it; the order of the library on the site.
ALTER TABLE media ADD COLUMN captured_at INTEGER NOT NULL DEFAULT 0;
UPDATE media SET captured_at = created_at;
