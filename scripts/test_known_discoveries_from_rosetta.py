#!/usr/bin/env python3
"""Synthetic-fixture tests for known_discoveries_from_rosetta.py (no real data)."""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import known_discoveries_from_rosetta as conv  # noqa: E402

CHT = """# ROSETTA discovery file (private)
# game: Test Game (USA)
# system: megadrive
# revision: USA
# sha1: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
# tested: emulator (Genesis Plus GX)
# use: press A+B at the title, then Start.
cheats = 1

cheat0_desc = "Level select"
cheat0_code = "ABCD-EFGH"
cheat0_enable = false
"""
PASSWORD_TXT = """Mega Drive / Pass Game (USA), MK-1
SHA-1 bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb

Debug password (verified in an emulator)
Enter ABCDEF at the password screen.
"""
JSON_NOTES = {"format": 1, "system": "ps1", "game": "Disc Game",
              "revision": {"sha1": "cc" * 20, "name": "SLUS-1"},
              "discoveries": [{"id": "menu", "reveal": "Debug menu", "tested": "emulator",
                               "activate": {"kind": "buttons", "steps": ["Pause", "Hold L2", "Up Up Down"]}},
                              {"id": "idea", "reveal": "Maybe a movie", "activate": {"kind": "buttons", "steps": ["?"]}},
                              {"id": "lead", "reveal": "Unproven", "status": "unverified_lead", "activate": {"kind": "buttons", "steps": ["??"]}}]}
CATALOGUE = """| Exp | System | Game | Revision | Status | Headline | Open leads |
|---|---|---|---|---|---|---|
|001|Mega Drive|Test Game|USA 14dd06fc|explored|dev switch by patch|zones 1/3|
|003|SNES|Parked Game|USA ed1b3038|paused early|partial|all|
|local|Mega Drive|Cool|Cool (Beta) 9b42bb33|local model, nothing found|0 finding(s), 0 with reproduced screen change|see x|
"""
PUBLISHED = {"version": 1, "entries": [
    {"system": "Atari - Jaguar", "game": "G", "title": "T", "status": "published_untested",
     "native": {"format": "retroarch_cht", "code": "1:2"}, "category": "level_select"},
    {"system": "Atari - Jaguar", "game": "G2", "title": "T2", "status": "emulator_tested"},
    {"system": "Nintendo - Nintendo 64", "game": "N", "title": "Stage select", "status": "documented_not_verified",
     "activation": "At the opening.", "native": {"format": "button_sequence", "code": "Up, Down"},
     "source": {"name": "Site", "url": "https://x.example/"}, "applies_to_files": ["N (U).z64"]},
    {"system": "Nintendo - Nintendo 64", "game": "N", "title": "Lead", "status": "unresolved"},
    {"system": "Nintendo - Nintendo 64", "game": "Paper Mario (USA)", "title": "Paper Mario map warp: tst_01",
     "status": "verified_in_retroarch", "rom_sha1": "3837f44cda784b466c9a2d99df70d77c322b97a0",
     "native": {"format": "retroarch_cht", "code": "800A0000+81000001"}, "evidence": ["a.png"],
     "loading": "retroarch", "exploration": "verified",
     "launch": {"core": "parallel_n64_libretro", "rom_sha1": "3837f44cda784b466c9a2d99df70d77c322b97a0",
                "verified_with": "RetroArch 1.22.2", "core_options": {"k": "v"}, "steps": [], "needs": []}},
    {"system": "Nintendo - Nintendo 64", "game": "Armorines", "title": "x", "status": "not_reproduced",
     "mystery": {"what_we_know": "a menu", "next_leads": ["find the DMA"], "solved_by": None, "contributions": [], "junk": "x"},
     "provenance": {"class": "rosetta_finding", "reuse": "ours"}},
    {"system": "Nintendo - Nintendo 64", "game": "Excitebike 64", "title": "debug", "status": "verified_in_emulator",
     "compat_issue": "black screen in RetroArch"}]}


class Convert(unittest.TestCase):
    def build(self):
        tmp = Path(tempfile.mkdtemp())
        d = tmp / "discoveries"
        (d / "megadrive/test/aaaaaaaa").mkdir(parents=True)
        (d / "megadrive/test/aaaaaaaa/Test Game (USA).cht").write_text(CHT)
        (d / "megadrive/pass/bbbbbbbb").mkdir(parents=True)
        (d / "megadrive/pass/bbbbbbbb/pw.txt").write_text(PASSWORD_TXT)
        (d / "ps1/disc").mkdir(parents=True)
        (d / "ps1/disc/cccccccc.json").write_text(json.dumps(JSON_NOTES))
        (d / "export").mkdir()
        (d / "export/index.json").write_text(json.dumps(PUBLISHED))
        (tmp / "CATALOGUE.md").write_text(CATALOGUE)
        return tmp

    def test_every_source_is_read_with_its_tier_and_nothing_is_dropped(self):
        entries = conv.dedupe(conv.collect(self.build(), self.build() / "discoveries/export/index.json"))
        by = lambda **kw: [e for e in entries if all(e.get(k) == v for k, v in kw.items())]
        self.assertEqual(len(by(kind="code", tier="verified", game="Test Game (USA)")), 1)  # the .cht cheat
        code = by(kind="code", tier="verified", game="Test Game (USA)")[0]
        self.assertFalse(code["enabled_by_default"])
        self.assertEqual(code["sha1"], "a" * 40)
        self.assertTrue(by(kind="instruction", game="Test Game (USA)"))  # readable how-to
        self.assertTrue(any("ABCDEF" in e["text"] for e in by(game="Pass Game (USA)")))  # password
        buttons = by(kind="button_sequence")
        self.assertEqual({e["tier"] for e in buttons}, {"verified", "research_note", "lead"})  # tested, idea, lead
        self.assertEqual([e["tier"] for e in buttons if e["title"] == "Unproven"], ["lead"])
        self.assertTrue(any("Up Up Down" in e["text"] for e in buttons))
        self.assertEqual(len(by(tier="known_untested")), 1)  # emulator_tested is not an unknown-status leak
        n64 = by(game="N")
        self.assertEqual({e["tier"] for e in n64}, {"research_note", "lead"})
        seq = [e for e in n64 if e["tier"] == "research_note"][0]
        self.assertIn("Up, Down", seq["text"])  # a button sequence is readable text
        self.assertNotIn("native", seq)  # never an executable code
        self.assertEqual(seq["file_name"], "N (U).z64")
        pm = by(game="Paper Mario (USA)")[0]
        self.assertEqual((pm["tier"], pm["kind"], pm["sha1"]), ("verified", "code", "3837f44cda784b466c9a2d99df70d77c322b97a0"))
        self.assertEqual((pm["loading"], pm["exploration"], pm["evidence"]), ("retroarch", "verified", ["a.png"]))
        self.assertEqual(pm["launch"]["core"], "parallel_n64_libretro")
        self.assertEqual(pm["tested"], "RetroArch 1.22.2")
        self.assertFalse(pm["enabled_by_default"])
        self.assertEqual(by(game="Armorines")[0]["tier"], "lead")
        mystery = by(game="Armorines")[0]["mystery"]
        self.assertEqual(mystery, {"what_we_know": "a menu", "next_leads": ["find the DMA"]})  # only known keys, empties dropped
        self.assertEqual(by(game="Armorines")[0]["provenance"], {"class": "rosetta_finding", "reuse": "ours"})
        self.assertEqual(by(game="Excitebike 64")[0]["compat_issue"], "black screen in RetroArch")
        tiers = {e["game"]: e["tier"] for e in by(kind="note")}
        self.assertEqual(tiers["Parked Game"], "lead")
        self.assertEqual(tiers["Test Game"], "research_note")
        self.assertNotIn("Cool", tiers)  # "nothing found" with 0 findings carries nothing to read

    def test_a_row_gets_a_complete_hash_only_from_the_sha1_file_of_the_folder_it_names(self):
        root = Path(tempfile.mkdtemp())
        folder = root / "systems/megadrive/g/14dd06fc"
        folder.mkdir(parents=True)
        (folder / "SHA1").write_text("14dd06fc" + "0" * 32 + "  file\n")
        wrong = root / "systems/megadrive/g/9b42bb33"
        wrong.mkdir(parents=True)
        (wrong / "SHA1").write_text("ffffffff" + "0" * 32 + "\n")  # does not start with its folder's digits
        row = "|1|Mega Drive|G|USA 14dd06fc|explored|h|systems/megadrive/g/14dd06fc/|"
        bad = "|2|Mega Drive|H|USA 9b42bb33|explored|h|systems/megadrive/g/9b42bb33/|"
        none = "|3|Mega Drive|I|USA aaaaaaaa|explored|h|no folder named|"
        (root / "CATALOGUE.md").write_text("| Exp | S | G | R | St | H | L |\n|---|\n" + "\n".join([row, bad, none]))
        by = {e["game"]: e["sha1"] for e in conv.from_catalogue_md(root / "CATALOGUE.md", root)}
        self.assertEqual(by["G"], "14dd06fc" + "0" * 32)  # complete, from the named folder's SHA1 file
        self.assertEqual(by["H"], "9b42bb33")  # file disagrees with its folder: stays partial
        self.assertEqual(by["I"], "aaaaaaaa")  # nothing authoritative: stays partial

    def test_a_complete_sha1_still_names_and_promotes_the_notes_of_its_eight_digit_folder(self):
        root = Path(tempfile.mkdtemp())
        folder = root / "systems/megadrive/slug-name/14dd06fc"
        folder.mkdir(parents=True)
        (folder / "SHA1").write_text("14dd06fc" + "0" * 32 + "  file\n")
        (folder / "NOTES.txt").write_text("Press A at the title.")
        row = "|1|Mega Drive|Canonical Game|USA 14dd06fc|explored|h|systems/megadrive/slug-name/14dd06fc/|"
        (root / "CATALOGUE.md").write_text("| Exp | S | G | R | St | H | L |\n|---|\n" + row)
        found = conv.collect(root, None)
        notes = [e for e in found if e.get("text") == "Press A at the title."]
        self.assertEqual(len(notes), 1)
        # with the full SHA-1 present the note must still take the catalogue's canonical name, not the folder slug
        self.assertEqual(notes[0]["game"], "Canonical Game")

    def test_dedupe_keeps_unique_discoveries_and_drops_only_exact_repeats(self):
        one = conv.entry("S", "G", "verified", "code", "T", text="x", sha1="a" * 8)
        two = conv.entry("S", "G", "known_untested", "code", "T", text="x", sha1="a" * 8)
        other = conv.entry("S", "G", "verified", "code", "T", text="y", sha1="a" * 8)
        out = conv.dedupe([two, one, other])
        self.assertEqual(len(out), 2)
        self.assertEqual({e["text"] for e in out}, {"x", "y"})
        self.assertEqual([e for e in out if e["text"] == "x"][0]["tier"], "verified")

    def test_it_refuses_to_overwrite_an_existing_output(self):
        root = self.build()
        out = root / "out.json"
        out.write_text("keep")
        with self.assertRaises(SystemExit):
            conv.main([str(root), "--output", str(out)])
        self.assertEqual(out.read_text(), "keep")


class LaunchHashTests(unittest.TestCase):
    def test_hash_is_inherited_only_from_the_same_row_and_conflicts_are_refused(self):
        mod = conv
        a, b = "a" * 40, "b" * 40
        base = {"core": "x_libretro"}
        self.assertEqual(mod.launch_with_own_hash({"rom_sha1": a, "launch": dict(base)})["rom_sha1"], a)
        self.assertEqual(mod.launch_with_own_hash({"rom_sha1": a, "launch": dict(base, rom_sha1=a.upper())})["rom_sha1"].lower(), a)
        self.assertIsNone(mod.launch_with_own_hash({"rom_sha1": a, "launch": dict(base, rom_sha1=b)}))
        self.assertIsNone(mod.launch_with_own_hash({"rom_sha1": "abcd1234", "launch": dict(base)}).get("rom_sha1"))
        self.assertIsNone(mod.launch_with_own_hash({"rom_sha1": a}))


class EvidenceIdTests(unittest.TestCase):
    def test_a_published_entry_keeps_its_id_so_its_evidence_folder_still_matches(self):
        def row(id_, title):
            return {"id": id_, "system": "S", "game": "G", "title": title,
                    "status": "verified_in_retroarch", "evidence": ["a.png"]}
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "published.json"
            path.write_text(json.dumps({"entries": [
                row("mario-debug", "one"), row("mario-debug", "two"),
                row("../evil", "three"), row("fine_id-2", "four")]}))
            entries = conv.dedupe(conv.from_published(path))
        ids = {e["title"]: e["id"] for e in entries}
        self.assertEqual(ids["one"], "mario-debug")
        self.assertNotEqual(ids["two"], "mario-debug")      # repeated id: derived
        self.assertRegex(ids["three"], r"^[0-9a-f]{12}$")   # unsafe id: derived
        self.assertEqual(ids["four"], "fine_id-2")
        self.assertTrue(all("origin_id" not in e for e in entries))


if __name__ == "__main__":
    unittest.main()