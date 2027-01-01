"""Check the actual DSM payload so admin CSS cannot become a desktop stylesheet."""
from io import BytesIO
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


class SynologyUiTest(unittest.TestCase):
    def test_admin_styles_are_private_in_spk(self):
        # Only the UI layout matters here. No Synology toolchain or real APK needed.
        with tempfile.TemporaryDirectory() as temp:
            base = Path(temp)
            for name in ("gentv-server", "index.cgi", "proxy.cgi", "template.apk"):
                (base / name).touch()
            spk = base / "test.spk"
            subprocess.run([
                sys.executable, str(ROOT / "server/tools/build_spk.py"),
                "--arch", "x86_64", "--out", str(spk),
                "--binary", str(base / "gentv-server"), "--ui-dir", str(base),
                "--apk", str(base / "template.apk"), "--phone-apk", str(base / "template.apk"),
                "--icon", str(base / "unused.png"),
            ], check=True, stdout=subprocess.DEVNULL)
            with tarfile.open(spk) as outer:
                payload = outer.extractfile("package.tgz").read()
            with tarfile.open(fileobj=BytesIO(payload)) as package:
                files = {entry.name.removeprefix("./"): entry for entry in package if entry.isfile()}
                self.assertNotIn("ui/style.css", files)
                page = package.extractfile(files["ui/index.html"]).read().decode()
                self.assertIn('class="gentv-admin"', page)
                self.assertIn('href="assets/admin.css"', page)
                css = package.extractfile(files["ui/assets/admin.css"]).read().decode()

        # Include grouped selectors and responsive rules, ignoring animation steps.
        css = re.sub(r"/\*.*?\*/", "", css, flags=re.S)
        for rule in re.findall(r"([^{}]+)\{", css):
            rule = rule.strip()
            if rule.startswith("@keyframes "):
                self.assertTrue(rule.startswith("@keyframes gentv-"), rule)
            elif not rule.startswith("@media ") and not re.fullmatch(r"from|to|\d+%", rule):
                for selector in rule.split(","):
                    self.assertRegex(selector.strip(), r"^\.gentv-admin(?:\s|$)")
