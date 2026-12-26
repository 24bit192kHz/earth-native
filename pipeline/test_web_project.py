"""The entries tools/web-project writes, and that the page has the same settings."""
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parent.parent
loader = SourceFileLoader("web_project", str(ROOT / "tools/web-project"))
web_project = module_from_spec(spec_from_loader("web_project", loader))
loader.exec_module(web_project)
TEXTS, ARABIC = (json.loads((ROOT / "web" / name).read_text(encoding="utf-8")) for name in ("workshop.json", "arabic.json"))
MADE = {"file": "index.html", "general": {"properties": {"schemecolor": {"order": 0, "type": "color", "value": "0 0 0"}}},
        "title": "index", "type": "web"}
LAYOUT = ("title", "text", "group", "groupend")
LANGUAGES = ["English", "Deutsch", "Español", "Français", "Português", "Türkçe", "Bahasa Indonesia"]
THEMES = ["Open-Meteo", "Nord", "Tokyo Night", "Catppuccin", "Dracula", "Gruvbox", "Everforest", "Rosé Pine", "Kanagawa", "One Dark", "Solarized", "Monokai", "Ayu"]


class WebProjectTests(unittest.TestCase):
    def test_only_the_allowed_entries_are_written(self):
        project = web_project.filled(MADE, TEXTS, ARABIC)
        self.assertEqual(set(project), {"file", "type", "general", "title", "description", "tags", "contentrating", "ratingsex", "ratingviolence"})
        self.assertEqual((project["file"], project["type"]), ("index.html", "web"))
        self.assertEqual(project["general"]["properties"]["schemecolor"], MADE["general"]["properties"]["schemecolor"])
        self.assertEqual(len(project["tags"]), 1)

    def test_what_the_app_wrote_stays(self):
        kept = {"preview": "preview.gif", "version": 3, "workshopid": "1", "workshopurl": "steam://1"}
        project = web_project.filled({**MADE, **kept}, TEXTS, ARABIC)
        self.assertEqual({key: project[key] for key in kept}, kept)

    def test_a_second_genre_is_refused(self):
        for tags in (["Landscape", "Nature"], ["landscape"], []):
            with self.assertRaises(ValueError):
                web_project.filled(MADE, {**TEXTS, "tags": tags}, ARABIC)

    def test_every_setting_is_one_the_page_reads(self):
        page = "".join((ROOT / "web/page" / name).read_text(encoding="utf-8") for name in ("settings.js", "clock.js"))
        for key, entry in TEXTS["properties"].items():
            if entry["type"] not in LAYOUT:
                self.assertRegex(page, rf"\b{key}\b")

    def test_every_text_is_there_in_arabic(self):
        texts = {text for entry in TEXTS["properties"].values() for text in (entry.get("text"), *(option["label"] for option in entry.get("options", []))) if text}
        self.assertEqual(set(ARABIC) - texts, set())
        for text in texts - set(ARABIC):  # Languages, digits, dates the names of colour themes and of a service stay as they are.
            self.assertTrue(text in THEMES + LANGUAGES or not re.search("[A-Za-z]", text), text)

    def test_names_stand_for_texts(self):
        general = web_project.filled(MADE, TEXTS, ARABIC)["general"]
        said = general["localization"]
        self.assertEqual(set(said), {"en-us", "ar-sa"})
        self.assertEqual(set(said["en-us"]), set(said["ar-sa"]))
        used = set()
        for key, entry in TEXTS["properties"].items():
            made = general["properties"][key]
            if entry["type"] == "groupend":
                self.assertEqual(set(made), {"type", "order"})
                continue
            self.assertLessEqual({"type", "text", "value", "order"}, set(made))
            for before, after in ((entry["text"], made["text"]), *zip((o["label"] for o in entry.get("options", [])), (o["label"] for o in made.get("options", [])))):
                if after != before:
                    self.assertRegex(after, "^user_[a-z0-9_]+$")
                    self.assertNotIn(after, used)
                    used.add(after)
                    self.assertEqual((said["en-us"][after], said["ar-sa"][after]), (before, ARABIC[before]))
        self.assertEqual(used, set(said["en-us"]))

    def test_the_settings_are_whole(self):
        for key, entry in TEXTS["properties"].items():
            self.assertRegex(key, r"^[a-z0-9_]+$")
            self.assertNotIn(key, ("volume", "rate", "alignment", "cameraparallax", "schemecolor", "audioprocessing"))
            self.assertEqual("value" in entry, entry["type"] not in LAYOUT)
            if entry["type"] == "combo":
                values = [option["value"] for option in entry["options"]]
                self.assertIn(entry["value"], values)
                self.assertTrue(all(isinstance(value, str) for value in values))
            for other in re.findall(r"(\w+)\.value", entry.get("condition", "")):
                self.assertIn(other, TEXTS["properties"])


if __name__ == "__main__":
    unittest.main()
