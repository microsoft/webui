#!/usr/bin/env python3
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

"""Generate temporary APT preferences that align skewed Multi-Arch: same packages.

Ubuntu publishes amd64 packages (archive.ubuntu.com / security.ubuntu.com) and
arm64 packages (ports.ubuntu.com) independently. When one archive publishes a
Multi-Arch: same update (such as gcc-14 / libgcc-s1 / libstdc++6) before the
other, APT's greedy solver selects mismatched candidate versions across the two
architectures and fails with "not installable" / "held broken packages".

This script inspects the active APT Packages indices and dpkg host state, finds
any Multi-Arch: same package whose highest available version differs between
the host and target architectures, and pins that package (plus its same-source
siblings that are also skewed) to the highest version common to both
architectures without downgrading installed host packages.
"""

from __future__ import annotations

import argparse
from collections import defaultdict
from pathlib import Path
import subprocess
import sys
from typing import Iterable, Mapping


def parse_deb_version(version: str) -> tuple[int, str, str]:
    """Split a Debian version into (epoch, upstream, revision)."""
    if ":" in version:
        epoch_text, remainder = version.split(":", 1)
        epoch = int(epoch_text)
    else:
        epoch, remainder = 0, version
    if "-" in remainder:
        upstream, revision = remainder.rsplit("-", 1)
    else:
        upstream, revision = remainder, ""
    return epoch, upstream, revision


def _non_digit_order(ch: str) -> int:
    if ch == "~":
        return -1
    if ch == "":
        return 0
    if ch.isalpha():
        return ord(ch)
    return ord(ch) + 256


def _compare_non_digits(left: str, right: str) -> int:
    left_len, right_len = len(left), len(right)
    for index in range(max(left_len, right_len)):
        left_ch = left[index] if index < left_len else ""
        right_ch = right[index] if index < right_len else ""
        if left_ch != right_ch:
            return -1 if _non_digit_order(left_ch) < _non_digit_order(right_ch) else 1
    return 0


def _compare_part(left: str, right: str) -> int:
    left_i = right_i = 0
    left_len, right_len = len(left), len(right)
    while left_i < left_len or right_i < right_len:
        left_start = left_i
        while left_i < left_len and not left[left_i].isdigit():
            left_i += 1
        right_start = right_i
        while right_i < right_len and not right[right_i].isdigit():
            right_i += 1
        result = _compare_non_digits(
            left[left_start:left_i], right[right_start:right_i]
        )
        if result:
            return result

        left_start = left_i
        while left_i < left_len and left[left_i].isdigit():
            left_i += 1
        right_start = right_i
        while right_i < right_len and right[right_i].isdigit():
            right_i += 1
        left_num = int(left[left_start:left_i]) if left_i > left_start else 0
        right_num = int(right[right_start:right_i]) if right_i > right_start else 0
        if left_num != right_num:
            return -1 if left_num < right_num else 1
    return 0


def compare_deb_versions(left: str, right: str) -> int:
    """Compare two Debian version strings per dpkg rules (-1, 0, or 1)."""
    left_epoch, left_upstream, left_rev = parse_deb_version(left)
    right_epoch, right_upstream, right_rev = parse_deb_version(right)
    if left_epoch != right_epoch:
        return -1 if left_epoch < right_epoch else 1
    upstream_cmp = _compare_part(left_upstream, right_upstream)
    if upstream_cmp:
        return upstream_cmp
    return _compare_part(left_rev, right_rev)


def highest_version(versions: Iterable[str]) -> str:
    """Return the highest Debian version in a non-empty iterable."""
    iterator = iter(versions)
    best = next(iterator)
    for candidate in iterator:
        if compare_deb_versions(candidate, best) > 0:
            best = candidate
    return best


def parse_packages_stream(
    lines: Iterable[str],
    host_arch: str,
    target_arch: str,
    versions: dict[str, dict[str, set[str]]],
    multi_arch_same: set[str],
    pkg_sources: dict[str, str],
    source_pkgs: dict[str, set[str]],
) -> None:
    """Extract package versions, Multi-Arch: same flags, and source mapping."""
    arches = (host_arch, target_arch)
    pkg = arch = ver = multi_arch = source = None

    def flush() -> None:
        if pkg and arch in arches and ver:
            versions[pkg][arch].add(ver)
            if multi_arch == "same":
                multi_arch_same.add(pkg)
            source_name = source.split()[0] if source else pkg
            pkg_sources[pkg] = source_name
            source_pkgs[source_name].add(pkg)

    for raw_line in lines:
        line = raw_line.rstrip("\r\n")
        if not line:
            flush()
            pkg = arch = ver = multi_arch = source = None
        elif line.startswith("Package: "):
            pkg = line[9:]
        elif line.startswith("Architecture: "):
            arch = line[14:]
        elif line.startswith("Version: "):
            ver = line[9:]
        elif line.startswith("Multi-Arch: "):
            multi_arch = line[12:]
        elif line.startswith("Source: "):
            source = line[8:]
    flush()


def compute_pins(
    versions: Mapping[str, Mapping[str, set[str]]],
    multi_arch_same: set[str],
    pkg_sources: Mapping[str, str],
    source_pkgs: Mapping[str, set[str]],
    installed_host: Mapping[str, str],
    host_arch: str,
    target_arch: str,
) -> list[tuple[str, str]]:
    """Compute (package, version) pins to resolve cross-arch mirror skew."""
    skewed_sources: set[str] = set()
    for pkg in multi_arch_same:
        pkg_versions = versions.get(pkg)
        if not pkg_versions:
            continue
        target_versions = pkg_versions.get(target_arch, set())
        if not target_versions:
            continue
        host_versions = set(pkg_versions.get(host_arch, set()))
        installed = installed_host.get(pkg)
        if installed:
            host_versions.add(installed)
        if not host_versions:
            continue
        if highest_version(host_versions) != highest_version(target_versions):
            skewed_sources.add(pkg_sources.get(pkg, pkg))

    candidates: set[str] = set()
    for source_name in skewed_sources:
        candidates.update(source_pkgs.get(source_name, ()))

    pins: list[tuple[str, str]] = []
    for pkg in sorted(candidates):
        pkg_versions = versions.get(pkg)
        if not pkg_versions:
            continue
        target_versions = pkg_versions.get(target_arch, set())
        if not target_versions:
            continue
        host_versions = set(pkg_versions.get(host_arch, set()))
        installed = installed_host.get(pkg)
        if installed:
            host_versions.add(installed)
        if not host_versions:
            continue
        if highest_version(host_versions) == highest_version(target_versions):
            continue
        common = host_versions & target_versions
        if installed:
            common = {
                v for v in common if compare_deb_versions(v, installed) >= 0
            }
        if not common:
            continue
        pins.append((pkg, highest_version(common)))
    return pins


def format_preferences(
    pins: Iterable[tuple[str, str]], host_arch: str, target_arch: str
) -> str:
    """Render an APT preferences file pinning both architectures to each version."""
    stanzas = [
        f"Package: {pkg}:{host_arch} {pkg}:{target_arch}\n"
        f"Pin: version {version}\n"
        f"Pin-Priority: 990\n"
        for pkg, version in pins
    ]
    return "\n".join(stanzas)


def parse_dpkg_status_stream(
    lines: Iterable[str], host_arch: str
) -> tuple[dict[str, str], set[str]]:
    """Parse `dpkg-query -W` rows for installed host-architecture packages."""
    installed: dict[str, str] = {}
    multi_arch_same: set[str] = set()
    for raw_line in lines:
        parts = raw_line.rstrip("\r\n").split("\t")
        if len(parts) != 5:
            continue
        status, pkg, arch, ver, multi_arch = parts
        status_fields = status.split()
        if (
            len(status_fields) == 3
            and status_fields[1] == "ok"
            and status_fields[2] == "installed"
            and arch == host_arch
        ):
            installed[pkg] = ver
            if multi_arch == "same":
                multi_arch_same.add(pkg)
    return installed, multi_arch_same


def read_installed_host_packages(host_arch: str) -> tuple[dict[str, str], set[str]]:
    """Read installed host-architecture packages and Multi-Arch: same flags."""
    output = subprocess.check_output(
        [
            "dpkg-query",
            "-W",
            "-f=${Status}\t${Package}\t${Architecture}\t${Version}\t${Multi-Arch}\n",
        ],
        text=True,
    )
    return parse_dpkg_status_stream(output.splitlines(), host_arch)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host-arch", default="amd64")
    parser.add_argument("--target-arch", default="arm64")
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("apt_options", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)

    apt_opts = args.apt_options
    if apt_opts and apt_opts[0] == "--":
        apt_opts = apt_opts[1:]

    installed_host, multi_arch_same = read_installed_host_packages(args.host_arch)

    index_files = subprocess.check_output(
        [
            "apt-get",
            *apt_opts,
            "indextargets",
            "--format",
            "$(FILENAME)",
            "Created-By: Packages",
        ],
        text=True,
    ).splitlines()

    versions: dict[str, dict[str, set[str]]] = defaultdict(
        lambda: {args.host_arch: set(), args.target_arch: set()}
    )
    pkg_sources: dict[str, str] = {}
    source_pkgs: dict[str, set[str]] = defaultdict(set)

    for path in index_files:
        if not path:
            continue
        with subprocess.Popen(
            ["/usr/lib/apt/apt-helper", "cat-file", path],
            stdout=subprocess.PIPE,
            text=True,
            errors="replace",
        ) as proc:
            assert proc.stdout is not None
            parse_packages_stream(
                proc.stdout,
                args.host_arch,
                args.target_arch,
                versions,
                multi_arch_same,
                pkg_sources,
                source_pkgs,
            )
            if proc.wait() != 0:
                print(
                    f"error: /usr/lib/apt/apt-helper cat-file failed for {path}",
                    file=sys.stderr,
                )
                return 1

    pins = compute_pins(
        versions,
        multi_arch_same,
        pkg_sources,
        source_pkgs,
        installed_host,
        args.host_arch,
        args.target_arch,
    )
    args.output.write_text(
        format_preferences(pins, args.host_arch, args.target_arch),
        encoding="utf-8",
    )
    if pins:
        print(
            f"Aligned {len(pins)} skewed multi-arch package(s) between "
            f"{args.host_arch} and {args.target_arch}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
