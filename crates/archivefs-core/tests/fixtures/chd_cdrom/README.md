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

- `gdrom-synthetic.chd`: `chdman createcd` (MAME 0.264, default codecs) of a four-track Dreamcast GDI
  (`1 0 4 2352 track01.bin`, `2 10 0 2352 track02.raw`, `3 45000 4 2352 track03.bin`,
  `4 45012 0 2352 track04.raw`). Track 1: MODE1_RAW, 10 frames; track 2: AUDIO, 8 frames;
  track 3: MODE1_RAW, 12 frames; track 4: AUDIO, 6 frames. Data sector `k` of track `i` has a sync
  pattern, MSF `00:02:(i*7+k)%75`, mode 1 and user bytes `(k*31 + j*7 + i) % 251`; audio byte `j` of
  frame `k` is `(k*13 + j*5 + i) % 253`. No real disc content. chdman records `CHGD` entries; track 2 is
  `FRAMES:44990 PAD:44982` (chdman pads the low-density area to 45000 frames), and `chdman extractcd`
  gives the four files back byte for byte. The files hash to
  - track 1: CRC32 `82507f3d`, MD5 `e7d5d58042b27889a7c6cf0a34eb2840`, SHA-1 `69c4aac33aadfada1608766d76df1b9d85eaffdd`
  - track 2: CRC32 `214fb15c`, MD5 `44b514289c6b04fc20c9f758f8094112`, SHA-1 `3c7e340bd59574399d1c0edd67390199767a8a99`
  - track 3: CRC32 `15e75a2f`, MD5 `35c92270c05f58c378d30407a860999c`, SHA-1 `8a961cfd46af6d60c6eb708f57223ccdb8100611`
  - track 4: CRC32 `d38ccddf`, MD5 `a552864f8b82f6d5ed08b7a3d525f957`, SHA-1 `a37af4feba8de09b9db0d5526246ca42a9c51914`
