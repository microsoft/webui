# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

"""Unit tests for scripts/pin-linux-multiarch.py."""

from __future__ import annotations

from collections import defaultdict
import importlib.util
from pathlib import Path
import unittest


def _load_module():
    path = Path(__file__).with_name("pin-linux-multiarch.py")
    spec = importlib.util.spec_from_file_location("pin_linux_multiarch", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


pin_multiarch = _load_module()


def _parse(text: str):
    versions = defaultdict(lambda: {"amd64": set(), "arm64": set()})
    ma_same: set[str] = set()
    pkg_sources: dict[str, str] = {}
    source_pkgs: dict[str, set[str]] = defaultdict(set)
    pin_multiarch.parse_packages_stream(
        text.splitlines(keepends=True),
        "amd64",
        "arm64",
        versions,
        ma_same,
        pkg_sources,
        source_pkgs,
    )
    return versions, ma_same, pkg_sources, source_pkgs


class PinLinuxMultiarchTests(unittest.TestCase):
    def test_debian_version_comparison(self) -> None:
        ordered = [
            "14-20240412-0ubuntu1",
            "14.2.0-4ubuntu2~24.04",
            "14.2.0-4ubuntu2~24.04.1",
            "14.2.0-4ubuntu2~24.04.2",
            "14.2.0-4ubuntu2",
            "1:1.0-1",
            "2:1.8.1-1ubuntu0.2",
        ]
        for idx in range(len(ordered) - 1):
            low, high = ordered[idx], ordered[idx + 1]
            self.assertEqual(pin_multiarch.compare_deb_versions(low, high), -1, f"{low} < {high}")
            self.assertEqual(pin_multiarch.compare_deb_versions(high, low), 1, f"{high} > {low}")
            self.assertEqual(pin_multiarch.compare_deb_versions(low, low), 0)

    def test_pins_arm64_ahead_gcc14_skew(self) -> None:
        packages = """\
Package: libgcc-s1
Source: gcc-14
Architecture: amd64
Version: 14.2.0-4ubuntu2~24.04.1
Multi-Arch: same

Package: libgcc-s1
Source: gcc-14
Architecture: arm64
Version: 14.2.0-4ubuntu2~24.04.1
Multi-Arch: same

Package: libgcc-s1
Source: gcc-14
Architecture: arm64
Version: 14.2.0-4ubuntu2~24.04.2
Multi-Arch: same

Package: libstdc++6
Source: gcc-14
Architecture: amd64
Version: 14.2.0-4ubuntu2~24.04.1
Multi-Arch: same

Package: libstdc++6
Source: gcc-14
Architecture: arm64
Version: 14.2.0-4ubuntu2~24.04.1
Multi-Arch: same

Package: libstdc++6
Source: gcc-14
Architecture: arm64
Version: 14.2.0-4ubuntu2~24.04.2
Multi-Arch: same
"""
        versions, ma_same, pkg_sources, source_pkgs = _parse(packages)
        pins = pin_multiarch.compute_pins(
            versions,
            ma_same,
            pkg_sources,
            source_pkgs,
            {"libgcc-s1": "14.2.0-4ubuntu2~24.04.1", "libstdc++6": "14.2.0-4ubuntu2~24.04.1"},
            "amd64",
            "arm64",
        )
        self.assertEqual(
            pins,
            [
                ("libgcc-s1", "14.2.0-4ubuntu2~24.04.1"),
                ("libstdc++6", "14.2.0-4ubuntu2~24.04.1"),
            ],
        )
        rendered = pin_multiarch.format_preferences(pins, "amd64", "arm64")
        self.assertIn("Package: libgcc-s1:amd64 libgcc-s1:arm64\n", rendered)
        self.assertIn("Pin: version 14.2.0-4ubuntu2~24.04.1\nPin-Priority: 990\n", rendered)

    def test_pins_amd64_ahead_using_installed_host_version(self) -> None:
        # Simulates noble-updates pruning 14.2.0-4ubuntu2~24.04.1 on amd64 when ~24.04.2 lands,
        # while the host still has ~24.04.1 installed and ports.ubuntu.com still serves ~24.04.1.
        packages = """\
Package: libgcc-s1
Source: gcc-14
Architecture: amd64
Version: 14-20240412-0ubuntu1
Multi-Arch: same

Package: libgcc-s1
Source: gcc-14
Architecture: amd64
Version: 14.2.0-4ubuntu2~24.04.2
Multi-Arch: same

Package: libgcc-s1
Source: gcc-14
Architecture: arm64
Version: 14-20240412-0ubuntu1
Multi-Arch: same

Package: libgcc-s1
Source: gcc-14
Architecture: arm64
Version: 14.2.0-4ubuntu2~24.04.1
Multi-Arch: same
"""
        dpkg_rows = [
            "install ok installed\tlibgcc-s1\tamd64\t14.2.0-4ubuntu2~24.04.1\tsame\n",
            "hold ok installed\tlibstdc++6\tamd64\t14.2.0-4ubuntu2~24.04.1\tsame\n",
            "deinstall ok config-files\told-pkg\tamd64\t1.0-1\tsame\n",
            "install ok installed\tother-arch\tarm64\t1.0-1\tsame\n",
        ]
        installed_host, dpkg_ma_same = pin_multiarch.parse_dpkg_status_stream(
            dpkg_rows, "amd64"
        )
        self.assertEqual(
            installed_host,
            {
                "libgcc-s1": "14.2.0-4ubuntu2~24.04.1",
                "libstdc++6": "14.2.0-4ubuntu2~24.04.1",
            },
        )
        self.assertEqual(dpkg_ma_same, {"libgcc-s1", "libstdc++6"})

        versions, ma_same, pkg_sources, source_pkgs = _parse(packages)
        ma_same |= dpkg_ma_same
        pins = pin_multiarch.compute_pins(
            versions,
            ma_same,
            pkg_sources,
            source_pkgs,
            installed_host,
            "amd64",
            "arm64",
        )
        self.assertEqual(pins, [("libgcc-s1", "14.2.0-4ubuntu2~24.04.1")])

    def test_aligns_non_multiarch_same_source_siblings(self) -> None:
        packages = """\
Package: libwebkitgtk-6.0-4
Source: webkit2gtk
Architecture: amd64
Version: 2.52.6-0ubuntu0.24.04.1
Multi-Arch: same

Package: libwebkitgtk-6.0-4
Source: webkit2gtk
Architecture: arm64
Version: 2.52.6-0ubuntu0.24.04.1
Multi-Arch: same

Package: libwebkitgtk-6.0-4
Source: webkit2gtk
Architecture: arm64
Version: 2.52.6-0ubuntu0.24.04.2
Multi-Arch: same

Package: libwebkitgtk-6.0-dev
Source: webkit2gtk
Architecture: amd64
Version: 2.52.6-0ubuntu0.24.04.1

Package: libwebkitgtk-6.0-dev
Source: webkit2gtk
Architecture: arm64
Version: 2.52.6-0ubuntu0.24.04.1

Package: libwebkitgtk-6.0-dev
Source: webkit2gtk
Architecture: arm64
Version: 2.52.6-0ubuntu0.24.04.2
"""
        versions, ma_same, pkg_sources, source_pkgs = _parse(packages)
        pins = pin_multiarch.compute_pins(
            versions, ma_same, pkg_sources, source_pkgs, {}, "amd64", "arm64"
        )
        self.assertEqual(
            pins,
            [
                ("libwebkitgtk-6.0-4", "2.52.6-0ubuntu0.24.04.1"),
                ("libwebkitgtk-6.0-dev", "2.52.6-0ubuntu0.24.04.1"),
            ],
        )

    def test_no_pins_when_mirrors_match_or_cannot_align_without_downgrade(self) -> None:
        packages = """\
Package: libgcc-s1
Source: gcc-14
Architecture: amd64
Version: 14.2.0-4ubuntu2~24.04.2
Multi-Arch: same

Package: libgcc-s1
Source: gcc-14
Architecture: arm64
Version: 14.2.0-4ubuntu2~24.04.2
Multi-Arch: same

Package: libcups2t64
Source: cups
Architecture: amd64
Version: 2.4.7-1.2ubuntu7.15
Multi-Arch: same

Package: libcups2t64
Source: cups
Architecture: arm64
Version: 2.4.7-1.2ubuntu7.15
Multi-Arch: same
"""
        versions, ma_same, pkg_sources, source_pkgs = _parse(packages)
        pins = pin_multiarch.compute_pins(
            versions,
            ma_same,
            pkg_sources,
            source_pkgs,
            {"libcups2t64": "2.4.7-1.2ubuntu7.16"},
            "amd64",
            "arm64",
        )
        self.assertEqual(pins, [])


if __name__ == "__main__":
    unittest.main()
