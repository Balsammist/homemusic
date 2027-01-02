"""The application rules must build without the GTK binary, Cargo or its dependencies."""

import os
import subprocess
from pathlib import Path


def test_navigation_uses_only_the_standard_library(tmp_path):
    module = Path(__file__).resolve().parents[1] / "src/navigation.rs"
    target = tmp_path / ("navigation-tests.exe" if os.name == "nt" else "navigation-tests")
    subprocess.run(
        ["rustc", "--edition=2024", "--test", "-Dwarnings", module, "-o", target],
        check=True,
    )
    subprocess.run([target], check=True)
