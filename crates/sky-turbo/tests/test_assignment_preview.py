"""Local boundary tests for the optional, file-free parent adapter."""
import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "host"))
from assignment_preview import assignment_preview


class PreviewTests(unittest.TestCase):
    def test_skip_invalid_empty_or_expensive(self):
        for blob in (b"", b" ", b"\0abc", b"\xff", b"\x11" * 500, b"x" * 3000 + b"\0"):
            with self.subTest(length=len(blob)):
                self.assertEqual(assignment_preview(blob), "")

    def test_quoted_complete(self):
        for text in ('field', 'abc\n"key":"v"\t🧩', 'é' * 512, 'a' * 1024):
            preview = assignment_preview(text.encode())
            frame, payload = preview.rsplit("\n", 1)
            self.assertIn("untrusted", frame)
            self.assertEqual(json.loads(payload), {"complete": True, "text": text})

    def test_split_unicode_on_both_boundaries(self):
        for text in ('a' * 1025, '🧩' * 257, '日本語' * 650, 'x' + '🧩' * 400 + 'y'):
            preview = assignment_preview(text.encode())
            data = json.loads(preview.rsplit("\n", 1)[1])
            self.assertFalse(data["complete"])
            self.assertTrue(text.startswith(data["start"]))
            self.assertTrue(text.endswith(data["end"]))
            for key in ("start", "end"):
                self.assertIn(len(data[key].encode()), range(509, 513))


if __name__ == "__main__":
    unittest.main()
