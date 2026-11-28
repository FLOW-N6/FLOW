-- Schema version 9: filmstrip of the videos. Per video (medium, SHA-256) up to ten stills as
-- JPEG (longest edge ≤ 320 px), evenly spread over the duration with a margin of 8 % (at most
-- 3 s) at start and end. `t_ms` is the position of the still in the video (milliseconds from start),
-- which the player jumps to. Computed during the run with ffmpeg; without ffmpeg the table stays empty.
CREATE TABLE video_frames (
  sha256 TEXT NOT NULL REFERENCES media(sha256),
  idx INTEGER NOT NULL,
  t_ms INTEGER NOT NULL,
  jpeg BLOB NOT NULL,
  PRIMARY KEY (sha256, idx)
) WITHOUT ROWID;
