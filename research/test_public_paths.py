"""Public study helpers must retain verifiable, operator-independent copies."""

import hashlib
import json
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[1]
# Include Python strings with doubled Windows separators.
PERSONAL = re.compile(r"(?i)(?:[a-z]:[\\/]+users[\\/]+|(?<!\w)(?<!/var)/(?:users|home|volumes)/)")


class PublicPaths(unittest.TestCase):
    def test_helpers(self):
        for folder in ("beta/runtime", "research/v348-oci-support",
                       "research/windows-cleanup-v355", "research/project-v359-linux",
                       "research/project-v359-windows"):
            for path in (ROOT / folder).iterdir():
                if path.suffix in {".py", ".json"}:
                    with self.subTest(path=path.name):
                        self.assertNotRegex(path.read_text(encoding="utf-8"), PERSONAL)

    def test_published_helpers(self):
        for platform in ("linux", "windows"):
            folder = ROOT / "research" / ("project-v359-" + platform)
            proof = json.loads((folder / "SOURCE-PROOF.json").read_bytes())
            self.assertEqual(proof["helper_manifest"].keys(), proof["published_helper_manifest"].keys())
            for name, digest in proof["published_helper_manifest"].items():
                self.assertEqual(hashlib.sha256((folder / name).read_bytes()).hexdigest(), digest, name)
        build = json.loads((ROOT / "docs/RESEARCH-BUILD-v348.json").read_bytes())
        for entry in build["runtime_support_files"]:
            data = (ROOT / entry["path"]).read_bytes()
            self.assertEqual((len(data), hashlib.sha256(data).hexdigest()),
                             (entry["size"], entry["sha256"]))
