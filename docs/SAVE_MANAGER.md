# Save Manager

Blue → Saves → **Save Manager** (also a button on Saves & States). Every PS1 and PS2
memory-card save and every DuckStation and PCSX2 save state, by game.

Core: `archivefs_core::save_library`. Page: `gui_v2/save_manager`.

## Where it looks

- Every DuckStation and PCSX2 install EmuWiz can find, all of them at once: native, Flatpak,
  remembered profiles, and portable ones found through the launcher (`portable.txt`,
  `portable.ini`).
- In each, the folders that install's own settings name (`[MemoryCards] Directory`, `[Folders]
  SaveStates`, `MemoryCards`, `Savestates`). A default folder an install does not use is not read.
- RetroArch and RPCS3 PS1 cards, through the memory-card manager.
- Nothing else. There is no disk scan. An empty folder is an ordinary result.

## Which game a save belongs to

Strongest first. The page always says which one applies.

| Shown as | Evidence |
|---|---|
| Disc code matches | the library's game file has this disc code, verified by EmuWiz |
| Disc code checked | the person pressed "Check the disc" on this exact file |
| Emulator recorded this game file | DuckStation wrote this exact path into a save state |
| Linked by you | the person's own choice, removable |
| Suggested, not confirmed | RetroArch lists this disc code with that file, or its database names the code and a game has that name; not a match |
| Possible match by name | a name only; never counts as a match |

A game whose disc code is known to be a different one is never offered. Saves without a disc
code are never tied to a game. Links and disc checks are kept in
`<data>/save-manager/links.json`; a damaged file is reported and left alone.

### Storage of each copy

Every copy is judged and labelled on its own: **Local**, **Ratarmount / remote-backed** or
**Unknown storage**. The label comes from the kernel's mount table, following links, never from a
file or folder name, and classifying never looks at anything on remote storage. A path whose
storage is not connected, or a filesystem EmuWiz does not recognise (mergerfs, for example), is
unknown. Matched copies come first, then suggestions, each local before remote. With no local
copy the page says so.

"Check the disc" names the one file it reads and where it is. It refuses if the file is not on
the storage that was shown. The result holds for that file only: a local result while the local
file is unchanged, a remote result until that mount goes away or EmuWiz closes.

## What it writes

| Action | Result |
|---|---|
| Back up a card | `memory_card_manager::backup` (unchanged) |
| Back up a state or folder card | `<data>/save-backups/<time>-<name>/` with a SHA-256 record |
| Export one card save | `.mcs` (PS1) or `.psu` (PS2) |
| Export a state, copy a whole card | a plain copy |

Every copy is read back and compared, and the original is read again afterwards: if it changed
meanwhile, nothing is kept. Nothing is overwritten. A destination inside an emulator's save
folder is refused, also through a link. There is no restore, import, rename or delete here.

## Licences

myMCpp, PSMemoryManager and MemcardRex are GPL-3.0, so none of their code is used; EmuWiz can
start them as separate programs (Memory cards page). DuckStation is CC-BY-NC-ND: only the layout
of its state header is used, none of its code. PCSX2's `GameIndex.yaml` is read from the
person's own install for names and is not shipped. `ruzstd` (MIT) was already in the tree.

## Not covered

- Saves inside a PCSX2 folder card are listed and backed up whole, not exported one by one.
- DuckStation states older than format 69 have no screenshot or game path shown.
- The screenshot of a PCSX2 state is shown; its contents are not unpacked.
- Other emulators: a new source only has to produce `SaveEntry` values.
