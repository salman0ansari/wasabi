#!/usr/bin/env python3
"""Check that the native foundation links no store, provider or test adapter."""

import json
from pathlib import Path
import sys

FORBIDDEN_KINDS = {"custom-build", "proc-macro", "example", "bench"}
GPUI_REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
RULES = {
    "wasabi-domain": ("crates/domain", {}),
    "wasabi-application": ("crates/application", {("wasabi-domain", None): set()}),
    "wasabi-desktop": ("crates/desktop", {
        ("wasabi-application", None): set(),
        ("wasabi-domain", None): set(),
        ("unicode-segmentation", None): set(),
        ("gpui", None): set(),
        ("gpui", "dev"): {"test-support"},
    }),
    "wasabi": ("apps/wasabi", {
        ("wasabi-application", None): set(),
        ("wasabi-desktop", None): set(),
        ("gpui", None): set(),
        ("gpui_platform", None): {"wayland", "x11"},
    }),
}


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def check(data, root):
    require(Path(data["workspace_root"]).resolve() == root, "wrong workspace")
    packages = {p["name"]: p for p in data["packages"]}
    require(packages.keys() == RULES.keys() and len(data["packages"]) == len(packages),
            "unexpected desktop workspace packages")
    require({p["id"] for p in packages.values()} == set(data["workspace_members"]),
            "unexpected desktop member list")
    for name, pkg in packages.items():
        folder, rule = RULES[name]
        package_root = root / folder
        require(Path(pkg["manifest_path"]).resolve() == package_root / "Cargo.toml"
                and pkg["publish"] == [], f"{name}: wrong package manifest or publish rule")
        deps = {(d["name"], d["kind"]): d for d in pkg["dependencies"]}
        require(deps.keys() == rule.keys() and len(deps) == len(pkg["dependencies"]),
                f"{name}: unexpected dependency set")
        for key, dep in deps.items():
            target, _ = key
            require(not dep["optional"] and dep["rename"] is None and dep["target"] is None
                    and set(dep["features"]) == rule[key], f"{name}: changed dependency shape")
            if target in {"gpui", "gpui_platform"}:
                require(dep["source"] == GPUI_REGISTRY and dep["req"] == "=0.3.0"
                        and not dep["uses_default_features"], f"{name}: unpinned GPUI configuration")
            elif target == "unicode-segmentation":
                require(dep["source"] == GPUI_REGISTRY and dep["req"] == "=1.14.0",
                        f"{name}: unpinned grapheme segmentation")
            else:
                require(dep["source"] is None and Path(dep["path"]).resolve() == root / RULES[target][0],
                        f"{name}: dependency escapes workspace")
        for target in pkg["targets"]:
            kinds = set(target["kind"])
            wanted = {"bin"} if name == "wasabi" else {"lib", "test"}
            require(kinds.issubset(wanted) and not kinds.intersection(FORBIDDEN_KINDS)
                    and Path(target["src_path"]).resolve().is_relative_to(package_root),
                    f"{name}: unrelated target in foundation")


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: check-graph.py WORKSPACE (reads cargo metadata from stdin)")
    try:
        check(json.load(sys.stdin), Path(sys.argv[1]).resolve(strict=True))
    except (OSError, KeyError, TypeError, ValueError) as exc:
        raise SystemExit(f"GPUI dependency boundary failed: {exc}") from exc
    print("GPUI dependency boundary valid; no local storage, provider or test transport.")


if __name__ == "__main__":
    main()
