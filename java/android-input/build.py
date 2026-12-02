"""Reproducible DEX build for the Android live preview InputAgent helper.

Usage:
    python3 build.py [--sdk /path/to/android-sdk] [--javac /path/to/javac] [--out DEX]
"""
from __future__ import annotations

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile


def find_sdk(explicit: str | None) -> pathlib.Path:
    candidates = []
    if explicit:
        candidates.append(pathlib.Path(explicit))
    for env in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        val = os.environ.get(env)
        if val:
            candidates.append(pathlib.Path(val))
    candidates.extend([
        pathlib.Path.home() / "Library" / "Android" / "sdk",
        pathlib.Path.home() / "Android" / "Sdk",
    ])
    for path in candidates:
        if (path / "platforms").is_dir() and (path / "build-tools").is_dir():
            return path
    sys.exit("Android SDK not found; pass --sdk /path/to/android-sdk")


def find_javac(explicit: str | None) -> str:
    if explicit:
        return explicit
    for candidate in (
        "/opt/homebrew/opt/openjdk@17/bin/javac",
        "/opt/homebrew/opt/openjdk/bin/javac",
        shutil.which("javac"),
    ):
        if candidate and pathlib.Path(candidate).is_file():
            return candidate
    sys.exit("javac not found; pass --javac /path/to/javac")


def run(cmd: list[str], env: dict[str, str] | None = None) -> None:
    code = subprocess.run(cmd, env=env).returncode
    if code:
        sys.exit(f"{cmd[0]} failed with exit status {code}")


def main() -> None:
    root = pathlib.Path(__file__).resolve().parent
    args = sys.argv[1:]
    sdk_arg = None
    javac_arg = None
    out_path = root / "openidea-android-input.dex"
    i = 0
    while i < len(args):
        if args[i] == "--sdk" and i + 1 < len(args):
            sdk_arg = args[i + 1]
            i += 2
        elif args[i] == "--javac" and i + 1 < len(args):
            javac_arg = args[i + 1]
            i += 2
        elif args[i] == "--out" and i + 1 < len(args):
            out_path = pathlib.Path(args[i + 1]).resolve()
            i += 2
        else:
            sys.exit(f"Unknown argument: {args[i]}")

    sdk = find_sdk(sdk_arg)
    javac = find_javac(javac_arg)
    java_home = str(pathlib.Path(javac).resolve().parent.parent)

    android_jars = sorted((sdk / "platforms").glob("android-*/android.jar"))
    if not android_jars:
        sys.exit(f"No platforms/android-*/android.jar found under {sdk}")
    android_jar = android_jars[-1]

    d8_bins = sorted((sdk / "build-tools").glob("*/d8"))
    if not d8_bins:
        sys.exit(f"No build-tools/*/d8 found under {sdk}")
    d8 = d8_bins[-1]

    sources = sorted((root / "src").rglob("*.java"))
    env = os.environ.copy()
    env["JAVA_HOME"] = java_home
    env["PATH"] = f"{pathlib.Path(javac).parent}{os.pathsep}{env.get('PATH', '')}"

    with tempfile.TemporaryDirectory() as tmpdir:
        tmp = pathlib.Path(tmpdir)
        classes = tmp / "classes"
        classes.mkdir()
        dex_out = tmp / "dex"
        dex_out.mkdir()

        run(
            [
                javac,
                "--release",
                "8",
                "-g:none",
                "-Xlint:-options",
                "-classpath",
                str(android_jar),
                "-d",
                str(classes),
                *[str(p) for p in sources],
            ],
            env=env,
        )
        class_files = sorted(classes.rglob("*.class"))
        run(
            [
                str(d8),
                "--min-api",
                "21",
                "--release",
                "--lib",
                str(android_jar),
                "--output",
                str(dex_out),
                *[str(p) for p in class_files],
            ],
            env=env,
        )
        shutil.copyfile(dex_out / "classes.dex", out_path)
        print(f"Built {out_path} ({out_path.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
