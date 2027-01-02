"""Check the actual DSM payload so admin CSS cannot become a desktop stylesheet."""
from io import BytesIO
from pathlib import Path
import re
import argparse
from unittest import mock
import zipfile
from server.tools import build_spk
import tarfile
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


class SynologyUiTest(unittest.TestCase):
    @mock.patch.object(build_spk, "find_aapt", return_value="aapt")
    @mock.patch.object(build_spk.subprocess, "check_output")
    def test_renamed_debug_or_embedded_apks_cannot_enter_spk(self, dump, _aapt):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "gentv-phone.apk"
            package = "com.gentv.mobile.debug"
            info = f"package: name='{package}' versionCode='20' versionName='3.7.4'\\n"
            with zipfile.ZipFile(path, 'w') as apk:
                apk.writestr("AndroidManifest.xml", b"fixture")
            dump.return_value = info
            build_spk.check_template(path, package)
            for bad in [info + "application-debuggable", info.replace("3.7.4", "3.7.4-debug"),
                        info.replace(package, "other.package")]:
                dump.return_value = bad
                with self.assertRaises(SystemExit):
                    build_spk.check_template(path, package)
            dump.return_value = info
            with zipfile.ZipFile(path, 'a') as apk:
                apk.writestr("assets/launcher/gentv-home.apk", b"unexpected")
            with self.assertRaises(SystemExit):
                build_spk.check_template(path, package)

    def test_admin_styles_are_private_in_spk(self):
        # Only the UI layout matters here. No Synology toolchain or real APK needed.
        with tempfile.TemporaryDirectory() as temp:
            base = Path(temp)
            for name in ("gentv-server", "index.cgi", "proxy.cgi", "template.apk"):
                (base / name).touch()
            spk = base / "test.spk"
            with mock.patch.object(build_spk, "check_template") as check:
                build_spk.build(argparse.Namespace(
                    binary=base / "gentv-server", arch="x86_64", out=spk, version=None,
                    ui_dir=base, apk=base / "template.apk", phone_apk=base / "template.apk",
                    apktool=base / "unused", jre_dir=None, icon=base / "unused.png"))
                self.assertEqual(check.call_count, 2)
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
