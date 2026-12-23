#!/usr/bin/env python3
"""Deterministically bump Agent Desk release version across all project manifests."""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

SEMVER_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)$")


def parse_semver(raw: str) -> tuple[int, int, int]:
    cleaned = raw.strip().lstrip("v")
    m = SEMVER_RE.match(cleaned)
    if not m:
        raise ValueError(f"invalid SemVer '{raw}' (expected X.Y.Z)")
    return int(m.group(1)), int(m.group(2)), int(m.group(3))


def format_semver(v: tuple[int, int, int]) -> str:
    return f"{v[0]}.{v[1]}.{v[2]}"


def resolve_target_version(
    current: tuple[int, int, int], spec: str
) -> tuple[int, int, int]:
    lowered = spec.strip().lower()
    if lowered == "patch":
        return (current[0], current[1], current[2] + 1)
    if lowered == "minor":
        return (current[0], current[1] + 1, 0)
    if lowered == "major":
        return (current[0] + 1, 0, 0)
    target = parse_semver(spec)
    if target <= current:
        raise ValueError(
            f"target version {format_semver(target)} must be strictly greater than "
            f"current version {format_semver(current)}"
        )
    return target


def read_cargo_workspace_version(cargo_toml: Path) -> str:
    in_section = False
    for raw in cargo_toml.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            in_section = line == "[workspace.package]"
            continue
        if in_section:
            m = re.match(r'^version\s*=\s*"([^"]+)"\s*(?:#.*)?$', line)
            if m:
                return m.group(1)
    raise ValueError(f"failed to locate [workspace.package] version in {cargo_toml}")


def update_cargo_toml(cargo_toml: Path, new_version: str) -> str:
    lines = cargo_toml.read_text(encoding="utf-8").splitlines(keepends=True)
    in_section = False
    replaced = 0
    out: list[str] = []
    for raw in lines:
        stripped = raw.strip()
        if stripped.startswith("["):
            in_section = stripped == "[workspace.package]"
        elif in_section and re.match(r'^version\s*=\s*"[^"]+"', stripped):
            raw = re.sub(
                r'^(version\s*=\s*)"[^"]+"',
                rf'\1"{new_version}"',
                raw,
                count=1,
            )
            replaced += 1
        out.append(raw)
    if replaced != 1:
        raise ValueError(
            f"expected 1 [workspace.package] version entry in {cargo_toml}, found {replaced}"
        )
    return "".join(out)


def update_info_plist(plist_path: Path, new_version: str) -> tuple[str, int, int]:
    content = plist_path.read_text(encoding="utf-8")

    short_re = re.compile(
        r"(<key>CFBundleShortVersionString</key>\s*<string>)([^<]+)(</string>)"
    )
    if len(short_re.findall(content)) != 1:
        raise ValueError(f"expected 1 CFBundleShortVersionString in {plist_path}")
    content = short_re.sub(rf"\g<1>{new_version}\g<3>", content, count=1)

    build_re = re.compile(r"(<key>CFBundleVersion</key>\s*<string>)(\d+)(</string>)")
    matches = build_re.findall(content)
    if len(matches) != 1:
        raise ValueError(
            f"expected 1 integer CFBundleVersion in {plist_path}, found {len(matches)}"
        )
    old_build = int(matches[0][1])
    new_build = old_build + 1
    content = build_re.sub(rf"\g<1>{new_build}\g<3>", content, count=1)
    return content, old_build, new_build


def update_package_json(pkg_path: Path, new_version: str) -> str:
    content = pkg_path.read_text(encoding="utf-8")
    ver_re = re.compile(r'(^\s*"version"\s*:\s*)"[^"]+"', re.MULTILINE)
    if not ver_re.search(content):
        raise ValueError(f"failed to find version field in {pkg_path}")
    return ver_re.sub(rf'\g<1>"{new_version}"', content, count=1)


def update_web_app_tsx(app_tsx: Path, new_version: str) -> str:
    content = app_tsx.read_text(encoding="utf-8")
    block_re = re.compile(
        r'(const\s+DEFAULT_APP_INFO\s*:\s*AppInfo\s*=\s*\{[^}]*?version:\s*)"[^"]+"',
        re.DOTALL,
    )
    if len(block_re.findall(content)) != 1:
        raise ValueError(f"expected 1 DEFAULT_APP_INFO.version in {app_tsx}")
    return block_re.sub(rf'\g<1>"{new_version}"', content, count=1)


def ensure_tag_absent(repo_root: Path, tag: str) -> None:
    res = subprocess.run(
        ["git", "-C", str(repo_root), "rev-parse", "-q", "--verify", f"refs/tags/{tag}"],
        capture_output=True,
        text=True,
    )
    if res.returncode == 0:
        raise ValueError(f"git tag '{tag}' already exists locally")


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Bump Agent Desk version across Cargo.toml, Info.plist, web/package.json, and web/src/App.tsx."
    )
    parser.add_argument(
        "target",
        help="Bump kind (patch, minor, major) or explicit SemVer (e.g. 0.2.1)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Validate and print planned version changes without writing files",
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parents[4],
        help="Repository root path (defaults to workspace root)",
    )
    parser.add_argument(
        "--skip-tag-check",
        action="store_true",
        help="Skip checking whether local git tag vX.Y.Z already exists",
    )
    args = parser.parse_args()

    repo_root = args.repo_root.resolve()
    cargo_toml = repo_root / "Cargo.toml"
    info_plist = repo_root / "crates/app/assets/Info.plist"
    pkg_json = repo_root / "web/package.json"
    app_tsx = repo_root / "web/src/App.tsx"

    for p in (cargo_toml, info_plist, pkg_json, app_tsx):
        if not p.is_file():
            sys.stderr.write(f"error: required file not found: {p}\n")
            return 1

    try:
        current_str = read_cargo_workspace_version(cargo_toml)
        current_ver = parse_semver(current_str)
        next_ver = resolve_target_version(current_ver, args.target)
        next_str = format_semver(next_ver)
        tag = f"v{next_str}"

        if not args.skip_tag_check:
            ensure_tag_absent(repo_root, tag)

        new_cargo = update_cargo_toml(cargo_toml, next_str)
        new_plist, old_build, new_build = update_info_plist(info_plist, next_str)
        new_pkg = update_package_json(pkg_json, next_str)
        new_app = update_web_app_tsx(app_tsx, next_str)
    except ValueError as err:
        sys.stderr.write(f"error: {err}\n")
        return 1

    mode = "DRY-RUN" if args.dry_run else "UPDATED"
    if not args.dry_run:
        cargo_toml.write_text(new_cargo, encoding="utf-8")
        info_plist.write_text(new_plist, encoding="utf-8")
        pkg_json.write_text(new_pkg, encoding="utf-8")
        app_tsx.write_text(new_app, encoding="utf-8")

    print(f"[{mode}] version: {current_str} -> {next_str} (tag: {tag})")
    print(f"[{mode}] CFBundleVersion: {old_build} -> {new_build}")
    print(f"[{mode}] files: Cargo.toml, crates/app/assets/Info.plist, web/package.json, web/src/App.tsx")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
