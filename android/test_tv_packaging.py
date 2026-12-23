"""Lightweight regressions for TV packaging; no Android SDK or Rust build."""
import tomllib
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class TvPackaging(unittest.TestCase):
    def test_phone_and_tv_share_launcher_and_optional_hardware(self):
        metadata = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["metadata"]["android"]
        app = metadata["application"]
        self.assertEqual(app["banner"], "@drawable/tv_banner")
        native = next(a for a in app["activity"] if a["name"] == ".NovaActivity")
        self.assertTrue(native["supports_picture_in_picture"])
        self.assertTrue(native["resizeable_activity"])
        categories = native["intent_filter"][0]["categories"]
        self.assertIn("android.intent.category.LAUNCHER", categories)
        self.assertIn("android.intent.category.LEANBACK_LAUNCHER", categories)
        features = {f["name"]: f["required"] for f in metadata["uses_feature"]}
        self.assertFalse(features["android.software.leanback"])
        self.assertFalse(features["android.hardware.touchscreen"])
        self.assertFalse(features["android.hardware.camera"])
        self.assertFalse(features["android.hardware.camera.autofocus"])
        for asset in ("tv_banner", "tv_wordmark"):
            ET.parse(ROOT / f"android/res/drawable/{asset}.xml")

    def test_only_nova_starts_its_file_picker(self):
        metadata = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["metadata"]["android"]
        activities = {a["name"]: a for a in metadata["application"]["activity"]}
        self.assertFalse(activities[".NovaDocumentPicker"]["exported"])
        for activity in activities:
            if activity != ".NovaActivity":
                self.assertTrue((ROOT / f"android/java/dev/misob/nova/{activity[1:]}.java").is_file(), activity)
        asked = {action for intent in metadata["queries"]["intent"] for action in intent["actions"]}
        self.assertIn("android.intent.action.OPEN_DOCUMENT", asked)
        self.assertIn("android.intent.action.OPEN_DOCUMENT_TREE", asked)

    def test_other_applications_can_only_send_content_videos(self):
        metadata = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["metadata"]["android"]
        activities = {a["name"]: a for a in metadata["application"]["activity"]}
        exported = [name for name, a in activities.items() if a.get("exported", name == ".NovaActivity")]
        self.assertEqual(sorted(exported), [".NovaActivity", ".NovaOpenActivity"])
        for intent in activities[".NovaOpenActivity"]["intent_filter"]:
            self.assertEqual(intent["actions"], ["android.intent.action.VIEW"])
            self.assertNotIn("android.intent.category.BROWSABLE", intent["categories"])
            for data in intent["data"]:
                self.assertEqual(data["scheme"], "content")
                self.assertEqual(data["mime_type"], "video/*")
    def test_no_access_to_all_files(self):
        metadata = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["metadata"]["android"]
        permissions = {p["name"].removeprefix("android.permission."): p for p in metadata["uses_permission"]}
        self.assertIn("READ_MEDIA_VIDEO", permissions)
        self.assertEqual(permissions["READ_EXTERNAL_STORAGE"]["max_sdk_version"], 32)
        self.assertNotIn("MANAGE_EXTERNAL_STORAGE", permissions)
        self.assertNotIn("WRITE_EXTERNAL_STORAGE", permissions)

if __name__ == "__main__":
    unittest.main()
