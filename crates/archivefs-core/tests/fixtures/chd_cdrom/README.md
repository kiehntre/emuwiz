# CHD CD-ROM decoder fixtures (synthetic)

Generated with `chdman createcd -c <codec>` (MAME 0.264) from a 16-frame
synthetic MODE1_RAW image: sector `i` has MSF `00:02:i`, mode 1, and user bytes
`(i*31 + j*7) % 251`. No real ROM or disc content. Hunk size 19584 (8 frames),
2 hunks, 1 ECC flag byte per hunk.

- `cdzs.chd`, `cdlz.chd`, `cdzl.chd`: unmodified valid files.
- `cdzs-declared-length-overrun.chd`: `cdzs.chd` with bytes 230..232 (hunk 0's
  big-endian compressed-sector-stream length) set to `0xFFFF`. Header, map,
  metadata and file length are untouched, so it opens normally; the hunk
  CRC16 is only checked after decoding. Before the fix this panicked in
  `CdCodec::decompress` (`input[header_bytes..][..0xFFFF]`, cdrom.rs:203).

- `redump-two-track.chd`: `chdman createcd` (MAME 0.264, default codecs) of a
  Redump-style CUE with one `.bin` per track. Track 1: MODE1/2352, 17 frames,
  sector `i` with a sync pattern, MSF `00:02:i`, mode 1 and user bytes
  `(i*31 + j*7) % 251`. Track 2: AUDIO, 20 frames with `INDEX 00` at 00:00:00
  and `INDEX 01` at 00:00:10 (a 10-frame pregap kept in the `.bin`), bytes
  `(i*13 + j*5) % 253`. chdman records `FRAMES:20 PREGAP:10 PGTYPE:VAUDIO` and
  pads track 1 to 20 frames; `chdman extractcd` gives the same bytes back. The
  two `.bin` files hash to CRC32 `bf087800` / `1f945bd7`, SHA-1
  `d4328d4793fcda7bec74fc60d1673c4ff690e911` /
  `f069e31530b95e014867af48b14ad8c7f6df0c4a`.
- `cooked-mode1.chd`: `chdman createcd` of a one-track `MODE1/2048` CUE (16
  sectors of `(i*7) % 251`). chdman records `TYPE:MODE1`, a cooked track with no
  raw sectors, so Redump-style track verification must refuse it.
