from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from check_linux_package import DESKTOP, check_desktop_entry


class DesktopEntryTest(unittest.TestCase):
    def test_packaged_desktop_entry(self):
        check_desktop_entry(Path(__file__).resolve().parents[1] / "packaging" / f"{DESKTOP}.desktop")

    def test_exec_must_be_literal_and_in_the_main_group(self):
        main = f"[Desktop Entry]\nIcon={DESKTOP}\nStartupWMClass={DESKTOP}\n"
        with TemporaryDirectory() as work:
            path = Path(work) / f"{DESKTOP}.desktop"
            for entry in (main + "[Desktop Action Example]\nExec=softsink\n",
                          "[DEFAULT]\nExec=softsink\n" + main,
                          main + "exec=softsink\n",
                          main + "Exec=%(Command)s\nCommand=softsink\n"):
                with self.subTest(entry=entry):
                    path.write_text(entry, encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, "Incorrect desktop entry"):
                        check_desktop_entry(path)
