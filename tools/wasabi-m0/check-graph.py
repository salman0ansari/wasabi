#!/usr/bin/env python3
"""Enforce the isolated greenfield core dependency boundary."""

import json
from pathlib import Path
import sys

# Dependency direction is deliberately explicit. No production code in this
# slice may load the testkit, SDK, user accounts, GPUI or a network transport.
EXPECTED = {
    "wasabi-domain": ("domain", {}),
    "wasabi-application": ("application", {"wasabi-domain": None}),
    "wasabi-whatsapp": ("whatsapp", {
        "wasabi-domain": None, "wasabi-application": None,
    }),
    "wasabi-store": ("store", {
        "wasabi-domain": None, "wasabi-application": None,
        "rusqlite": None, "tempfile": "dev",
    }),
}
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
EXTERNAL = {"rusqlite": "=0.44.0", "tempfile": "=3.27.0"}


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def check(data: dict, root: Path) -> None:
    require(Path(data["workspace_root"]).resolve() == root, "wrong M0 workspace")
    packages = {p["name"]: p for p in data["packages"]}
    require(
        len(packages) == len(data["packages"]) and packages.keys() == EXPECTED.keys(),
        "unexpected M0 package set",
    )
    require(
        set(data["workspace_members"]) == {p["id"] for p in packages.values()},
        "unexpected M0 workspace members",
    )
    for name, p in packages.items():
        folder, expected_deps = EXPECTED[name]
        require(
            Path(p["manifest_path"]).resolve() == root / "crates" / folder / "Cargo.toml",
            f"{name}: manifest outside the isolated workspace",
        )
        require(p["publish"] == [], f"{name}: package is publishable")
        deps = {d["name"]: d for d in p["dependencies"]}
        require(
            len(deps) == len(p["dependencies"]) and deps.keys() == expected_deps.keys(),
            f"{name}: unexpected dependency set",
        )
        expected_targets = {"lib", "test"}
        for target in p["targets"]:
            require(set(target["kind"]).issubset(expected_targets), f"{name}: unexpected executable or build script")
            require(
                Path(target["src_path"]).resolve().is_relative_to(root / "crates" / folder),
                f"{name}: source outside its package",
            )
        require(p["targets"], f"{name}: no testable target")
        for dep, details in deps.items():
            require(
                details["kind"] == expected_deps[dep]
                and not details["optional"]
                and details["target"] is None
                and details["rename"] is None,
                f"{name}: unexpected dependency kind for {dep}",
            )
            if dep in EXTERNAL:
                require(
                    details["source"] == REGISTRY and details["req"] == EXTERNAL[dep],
                    f"{name}: unexpected external dependency origin or version",
                )
                if dep == "rusqlite":
                    require(
                        set(details["features"]) == {"bundled-sqlcipher"}
                        and not details["uses_default_features"],
                        "SQLCipher must not fall back to a plaintext engine",
                    )
            else:
                dep_folder, _ = EXPECTED[dep]
                require(
                    details["source"] is None
                    and Path(details["path"]).resolve() == root / "crates" / dep_folder,
                    f"{name}: dependency escaped the isolated workspace",
                )


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: cargo metadata --no-deps --offline --locked --format-version 1 | check-graph.py WORKSPACE")
    try:
        check(json.load(sys.stdin), Path(sys.argv[1]).resolve(strict=True))
    except (OSError, KeyError, TypeError, ValueError) as exc:
        raise SystemExit(f"M0 dependency boundary failed: {exc}") from exc
    print("M0 dependency boundary valid; no provider runtime or testkit dependency.")


if __name__ == "__main__":
    main()
