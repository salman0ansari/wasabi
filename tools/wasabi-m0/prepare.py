#!/usr/bin/env python3
"""Copy only the checked greenfield sources into a fresh isolated workspace."""

import argparse
from pathlib import Path
import shutil

PACKAGES = {
    False: {
        "crates/domain": ("src",),
        "crates/application": ("src",),
        "crates/store": ("src", "tests"),
        "crates/whatsapp": ("src",),
    },
    True: {
        "crates/domain": ("src",),
        "crates/application": ("src",),
        "crates/desktop": ("src",),
        "apps/wasabi": ("src",),
    },
}
HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def no_symlinks(path: Path) -> None:
    for item in (path, *path.parents):
        if item == ROOT:
            return
        if item.is_symlink():
            raise ValueError(f"symlink in source path: {path.relative_to(ROOT)}")
    raise ValueError("source outside the repository")


def copy(source: Path, target: Path) -> None:
    no_symlinks(source)
    if not source.is_file() or source.stat().st_size > 1024 * 1024:
        raise ValueError(f"missing or oversized M0 source: {source.relative_to(ROOT)}")
    target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with target.open("xb") as output, source.open("rb") as original:
        shutil.copyfileobj(original, output)


def materialize(target: Path, desktop: bool) -> None:
    # Refuse to modify any existing workspace, settings, or target outputs.
    target.mkdir(mode=0o700)
    manifest_dir = HERE / "gpui" if desktop else HERE
    copy(manifest_dir / "workspace.toml", target / "Cargo.toml")
    copy(manifest_dir / "Cargo.lock", target / "Cargo.lock")
    for root_dir, folders in PACKAGES[desktop].items():
        package = Path(root_dir)
        copy(ROOT / package / "Cargo.toml", target / package / "Cargo.toml")
        for folder in folders:
            root = ROOT / package / folder
            no_symlinks(root)
            if not root.is_dir():
                raise ValueError(f"missing M0 source directory: {package / folder}")
            count = 0
            for path in sorted(root.rglob("*")):
                no_symlinks(path)
                if path.is_dir():
                    continue
                if path.suffix not in {".rs", ".sql"}:
                    raise ValueError(f"unexpected M0 source type: {path.relative_to(ROOT)}")
                count += 1
                if count > 128:
                    raise ValueError(f"too many M0 source files: {package / folder}")
                copy(path, target / path.relative_to(ROOT))
            if count == 0:
                raise ValueError(f"empty M0 source directory: {package / folder}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--desktop", action="store_true", help="materialize the offline GPUI foundation instead of Core")
    parser.add_argument("workspace", type=Path)
    args = parser.parse_args()
    try:
        materialize(args.workspace.absolute(), args.desktop)
    except (OSError, ValueError) as exc:
        raise SystemExit(f"M0 workspace not prepared: {exc}") from exc


if __name__ == "__main__":
    main()
