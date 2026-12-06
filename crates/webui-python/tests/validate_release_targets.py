# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

"""Assert CI definitions agree with the xtask Python release contract.

``xtask/src/publish.rs`` owns the release contract: the distribution name, the
interpreter/ABI tags, and one platform tag per supported target. Those same tags
are restated in the Azure build pipeline and the GitHub workflow, where a typo
or a forgotten target only surfaces as a failed release. The Azure release jobs
also declare the tooling, cache isolation, and persistent export mounts needed to
produce those wheels. This script fails fast when either contract drifts.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).parents[3]
CONTRACT_SOURCE = Path("xtask/src/publish.rs")
AZURE_PIPELINE_SOURCE = Path(".ado/pipelines/azure-pipelines-build.yml")
AZURE_CD_PIPELINE_SOURCE = Path(".ado/pipelines/azure-pipelines-cd.yml")
MANYLINUX_SCRIPT_SOURCE = Path(
    "crates/webui-python/scripts/build-manylinux-wheel.sh"
)

# Restatements of the contract. Each entry maps a file to the extractor that
# recovers the platform tags it pins.
WHEEL_TAG_SOURCES = (AZURE_PIPELINE_SOURCE,)
MATRIX_TAG_SOURCE = Path(".github/workflows/pr.yml")

CONTRACT_TAG = re.compile(r'python_platform_tag:\s*"([^"]+)"')
CONTRACT_CONST = re.compile(r'const PYTHON_(\w+):\s*&str\s*=\s*"([^"]+)"')
WHEEL_TAG = re.compile(r"cp311-abi3-([A-Za-z0-9_.]+)")
MATRIX_TAG = re.compile(r"^\s*platform_tag:\s*(\S+)\s*$", re.MULTILINE)
STAGE_HEADER = re.compile(r"^- stage:\s*(\S+)\s*$", re.MULTILINE)
STAGE_JOBS_MARKER = re.compile(r"^  jobs:\s*$", re.MULTILINE)
WORKSPACE_CACHE_PATH = re.compile(
    r"\$\((?:Pipeline\.Workspace|Agent\.BuildDirectory|Build\.SourcesDirectory)\)"
    r"[^\r\n]*[/\\]\.(?:cargo|pnpm-store)\b"
)
CARGO_CACHE_ASSIGNMENT = re.compile(r"^\s*CARGO_CACHE_HOME:\s*(.+?)\s*$", re.MULTILINE)
PNPM_STORE_ASSIGNMENT = re.compile(r"^\s*PNPM_STORE_PATH:\s*(.+?)\s*$", re.MULTILINE)
SKIP_CG_ASSIGNMENT = re.compile(
    r"^\s*skipComponentGovernanceDetection:\s*('true'|true)\s*$", re.MULTILINE
)
SKIP_CG_DIRECTIVE = re.compile(
    r"^\s*(?:skipComponentGovernanceDetection\s*:|"
    r"[^#\r\n]*variable=skipComponentGovernanceDetection\b)",
    re.MULTILINE,
)


def _read(relative: Path) -> str:
    return (REPO_ROOT / relative).read_text(encoding="utf-8")


def _contract_tags() -> set[str]:
    source = _read(CONTRACT_SOURCE)
    constants = dict(CONTRACT_CONST.findall(source))
    expected_constants = {
        "DISTRIBUTION_NAME": "microsoft_webui",
        "INTERPRETER_TAG": "cp311",
        "ABI_TAG": "abi3",
    }
    for name, value in expected_constants.items():
        if constants.get(name) != value:
            raise ValueError(
                f"{CONTRACT_SOURCE}: PYTHON_{name} is {constants.get(name)!r}, "
                f"expected {value!r}. Update every CI restatement together with "
                f"the contract."
            )

    tags = CONTRACT_TAG.findall(source)
    unique = set(tags)
    if len(unique) != 6:
        raise ValueError(
            f"{CONTRACT_SOURCE}: expected 6 unique python_platform_tag values, "
            f"found {sorted(unique)}"
        )
    return unique


def _restated_tags(relative: Path, pattern: re.Pattern[str]) -> set[str]:
    return {tag.removesuffix(".whl") for tag in pattern.findall(_read(relative))}


def _job_block(source: str, job: str, next_job: str) -> str:
    start_marker = f"  - job: {job}"
    end_marker = f"  - job: {next_job}"
    try:
        start = source.index(start_marker)
        end = source.index(end_marker, start + len(start_marker))
    except ValueError as error:
        raise ValueError(
            f"{AZURE_PIPELINE_SOURCE}: could not locate {job} job boundaries"
        ) from error
    return source[start:end]


def _strip_yaml_comments(source: str) -> str:
    return "\n".join(
        line for line in source.splitlines() if not line.lstrip().startswith("#")
    )


def _split_stage_header_and_jobs(stage_name: str, stage: str) -> tuple[str, str]:
    match = STAGE_JOBS_MARKER.search(stage)
    if match is None:
        raise ValueError(
            f"{AZURE_PIPELINE_SOURCE}: stage {stage_name} is missing a jobs section"
        )
    return stage[: match.start()], stage[match.end() :]


def _stage_blocks(source: str) -> dict[str, str]:
    matches = list(STAGE_HEADER.finditer(source))
    if not matches:
        raise ValueError(f"{AZURE_PIPELINE_SOURCE}: could not locate stage definitions")
    blocks: dict[str, str] = {}
    for index, match in enumerate(matches):
        name = match.group(1)
        start = match.start()
        end = matches[index + 1].start() if index + 1 < len(matches) else len(source)
        blocks[name] = source[start:end]
    return blocks


def _validate_component_governance_isolation(pipeline: str) -> None:
    uncommented = _strip_yaml_comments(pipeline)
    stages = _stage_blocks(uncommented)
    if "PrepareRelease" not in stages:
        raise ValueError(f"{AZURE_PIPELINE_SOURCE}: missing PrepareRelease stage")

    prepare = stages["PrepareRelease"]
    for required in (
        "ComponentGovernanceComponentDetection@0",
        "sourceScanPath: $(Build.SourcesDirectory)",
    ):
        if required not in prepare:
            raise ValueError(
                f"{AZURE_PIPELINE_SOURCE}: PrepareRelease must run the authoritative "
                f"source Component Governance scan ({required!r} missing)"
            )
    if SKIP_CG_DIRECTIVE.search(prepare) is not None:
        raise ValueError(
            f"{AZURE_PIPELINE_SOURCE}: PrepareRelease must not disable Component Governance"
        )

    expected_cargo_cache = "$(Agent.TempDirectory)/.cargo"
    expected_pnpm_store = "$(Agent.TempDirectory)/.pnpm-store"
    for stage_name in ("ValidateHotfix", "BuildArtifacts"):
        if stage_name not in stages:
            raise ValueError(f"{AZURE_PIPELINE_SOURCE}: missing {stage_name} stage")
        stage_header, _ = _split_stage_header_and_jobs(stage_name, stages[stage_name])
        for required in (
            f"CARGO_CACHE_HOME: {expected_cargo_cache}",
            f"PNPM_STORE_PATH: {expected_pnpm_store}",
        ):
            if required not in stage_header:
                raise ValueError(
                    f"{AZURE_PIPELINE_SOURCE}: stage {stage_name} is missing stage-level "
                    f"Component Governance / cache isolation setting {required!r}"
                )

    for stage_name, stage in stages.items():
        if stage_name == "PrepareRelease":
            continue
        stage_header, stage_jobs = _split_stage_header_and_jobs(stage_name, stage)
        if SKIP_CG_ASSIGNMENT.search(stage_header) is None:
            raise ValueError(
                f"{AZURE_PIPELINE_SOURCE}: non-source stage {stage_name} must set "
                "stage-level skipComponentGovernanceDetection: 'true' so auto-injected "
                "scans do not re-scan build outputs or caches"
            )
        if SKIP_CG_DIRECTIVE.search(stage_jobs) is not None:
            raise ValueError(
                f"{AZURE_PIPELINE_SOURCE}: stage {stage_name} jobs must not override "
                "skipComponentGovernanceDetection"
            )

    for value in CARGO_CACHE_ASSIGNMENT.findall(uncommented):
        if value not in {expected_cargo_cache, "$(CARGO_CACHE_HOME)"}:
            raise ValueError(
                f"{AZURE_PIPELINE_SOURCE}: CARGO_CACHE_HOME must be {expected_cargo_cache!r} "
                f"(outside Pipeline.Workspace), found {value!r}"
            )
    for value in PNPM_STORE_ASSIGNMENT.findall(uncommented):
        if value not in {expected_pnpm_store, "$(PNPM_STORE_PATH)"}:
            raise ValueError(
                f"{AZURE_PIPELINE_SOURCE}: PNPM_STORE_PATH must be {expected_pnpm_store!r} "
                f"(outside Pipeline.Workspace), found {value!r}"
            )

    for relative in (AZURE_PIPELINE_SOURCE, AZURE_CD_PIPELINE_SOURCE):
        text = uncommented if relative == AZURE_PIPELINE_SOURCE else _strip_yaml_comments(
            _read(relative)
        )
        match = WORKSPACE_CACHE_PATH.search(text)
        if match is not None:
            raise ValueError(
                f"{relative}: package cache path {match.group(0)!r} must not live inside "
                "Pipeline.Workspace / Build.SourcesDirectory where Component Governance scans"
            )
        if relative == AZURE_CD_PIPELINE_SOURCE and "CARGO_CACHE_HOME" in text:
            raise ValueError(
                f"{relative}: CD pipeline must not configure CARGO_CACHE_HOME or unpack crates"
            )


def _validate_azure_release_jobs() -> None:
    pipeline = _read(AZURE_PIPELINE_SOURCE)
    _validate_component_governance_isolation(pipeline)
    linux = _job_block(pipeline, "BuildLinuxAssets", "BuildLinuxDesktop")
    macos = _job_block(pipeline, "BuildMacOSAssets", "BuildWindowsAssets")
    windows = _job_block(pipeline, "BuildWindowsAssets", "AssembleRelease")
    portable = _read(Path(".ado/build-linux-portable.sh"))
    dockerfile = _read(Path(".ado/portable-linux.Dockerfile"))
    requirements = (
        (
            "Linux wheel job",
            linux,
            (
                "    pool:\n"
                "      name: OneESPool\n"
                "      demands:\n"
                "      - ImageOverride -equals HostedPoolLinuxImage\n",
                "-f .ado/portable-linux.Dockerfile -t webui-portable-linux .ado",
                '--user "$(id -u):$(id -g)"',
                "-w /io webui-portable-linux bash .ado/build-linux-portable.sh",
                "-e TARGET_TRIPLE -e ARTIFACT_NAME -e RELEASE_VERSION "
                "-e SOURCE_DATE_EPOCH",
                '-v "$CARGO_CACHE_HOME/registry/cache:/cargo-cache"',
                '-v "${BUILD_ARTIFACT_STAGING_DIRECTORY}:/out"',
                '"$TARGET_TRIPLE" "/out/$ARTIFACT_NAME"\n'
                "      env:\n"
                "        ARTIFACT_NAME: $(artifactName)\n"
                "        BUILD_ARTIFACT_STAGING_DIRECTORY: "
                "$(Build.ArtifactStagingDirectory)",
            ),
        ),
        (
            "portable Linux build environment",
            portable,
            (
                "export CARGO_TARGET_DIR=/tmp/webui-target",
                'sha256sum --check --strict -',
                '"$rustup_init" -y --profile minimal --default-toolchain none',
                '--cli "$CARGO_TARGET_DIR/$TARGET_TRIPLE/release/webui"',
                "GLIBC_2.35",
            ),
        ),
        (
            "portable Linux build image",
            dockerfile,
            (
                "FROM ubuntu:22.04@sha256:",
                "FROM golang:1.25.0-bookworm@sha256:",
                "COPY --from=go /usr/local/go /opt/go",
                "gcc-aarch64-linux-gnu g++-aarch64-linux-gnu",
            ),
        ),
        (
            "macOS wheel job",
            macos,
            ('python3.11 -m pip install --upgrade "maturin==1.14.1"',),
        ),
        (
            "Windows wheel job",
            windows,
            ('python -m pip install --upgrade "maturin==1.14.1"',),
        ),
    )
    for label, block, snippets in requirements:
        missing = [snippet for snippet in snippets if snippet not in block]
        if missing:
            raise ValueError(
                f"{AZURE_PIPELINE_SOURCE}: {label} is missing required release "
                f"configuration: {missing}"
            )

    if "vmImage:" in linux:
        raise ValueError(
            f"{AZURE_PIPELINE_SOURCE}: Linux release builds must use the "
            "1ES pool rather than a standard Microsoft-hosted agent"
        )

    manylinux = _read(MANYLINUX_SCRIPT_SOURCE)
    target_dir = "export CARGO_TARGET_DIR=/tmp/webui-target"
    if target_dir not in manylinux:
        raise ValueError(
            f"{MANYLINUX_SCRIPT_SOURCE}: manylinux builds must use an isolated "
            "Cargo target directory"
        )


def main() -> int:
    try:
        contract = _contract_tags()
    except (OSError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1

    failed = False
    restatements = [(source, WHEEL_TAG) for source in WHEEL_TAG_SOURCES]
    restatements.append((MATRIX_TAG_SOURCE, MATRIX_TAG))

    for relative, pattern in restatements:
        try:
            restated = _restated_tags(relative, pattern)
        except OSError as error:
            print(f"error: {error}", file=sys.stderr)
            failed = True
            continue

        if restated != contract:
            failed = True
            print(
                f"error: {relative} does not match the {CONTRACT_SOURCE} release "
                f"contract.\n"
                f"  missing: {sorted(contract - restated) or 'none'}\n"
                f"  unexpected: {sorted(restated - contract) or 'none'}",
                file=sys.stderr,
            )
        else:
            print(f"validated {relative}")

    try:
        _validate_azure_release_jobs()
    except (OSError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        failed = True
    else:
        print(f"validated {AZURE_PIPELINE_SOURCE} release jobs")

    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
