"""Playback orientation source contracts; no APK or device execution."""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
ACTIVITY = ROOT / "android/java/dev/misob/nova/NovaActivity.java"


class PlaybackOrientation(unittest.TestCase):
    def test_restored_task_drops_the_old_player_request_before_its_window(self):
        source = ACTIVITY.read_text()
        create = source.split("protected void onCreate(Bundle state)", 1)[1].split("protected void onNewIntent", 1)[0]
        # Android keeps the request across process death, and orientationManaged
        # starts false, so nothing else releases it until the next playback.
        reset = "setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED)"
        self.assertIn(reset, create)
        self.assertLess(create.index(reset), create.index("super.onCreate(state)"))


if __name__ == "__main__":
    unittest.main()
