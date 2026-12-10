from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

from check_release_archive import check_elf


class ElfTest(unittest.TestCase):
    def test_binary_types(self):
        with TemporaryDirectory() as work:
            binary = Path(work) / "softsink"
            for flags, executable in ((["-no-pie"], True), (["-fPIE", "-pie"], True),
                                      (["-c"], False), (["-fPIC", "-shared"], False)):
                with self.subTest(flags=flags):
                    subprocess.run(["cc", *flags, "-o", str(binary), "-x", "c", "-"],
                                   input="int main(void) { return 0; }\n", text=True, check=True)
                    if executable:
                        check_elf(binary)
                    else:
                        with self.assertRaises(ValueError):
                            check_elf(binary)
