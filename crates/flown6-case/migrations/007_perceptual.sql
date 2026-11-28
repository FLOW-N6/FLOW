-- Schema version 7: similarity index (ADR 0019). Per image medium the PDQ hash (64 hex), the eight
-- rotations/mirrorings (8 × 64 hex, comma-separated, order original, rotate90,
-- rotate180, rotate270, flipX, flipY, flipPlus1, flipMinus1), the quality (0–100) and the
-- colour signature (4×4 grid of mean colours, 48 bytes). Computed during the run from the original, in the
-- same decoding pass as the thumbnail; version of the computation in meta.perceptual_version.

CREATE TABLE perceptual (
  sha256 TEXT PRIMARY KEY REFERENCES media(sha256),
  pdq TEXT NOT NULL,
  dihedral TEXT NOT NULL,
  quality INTEGER NOT NULL,
  color BLOB NOT NULL
);
