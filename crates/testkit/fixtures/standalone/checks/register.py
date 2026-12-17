"""Validate the parity register without equating testkit checks with application passes."""
import argparse
from collections import Counter
from pathlib import Path
import tomllib


def validate(data):
    cases = data["case"]
    if not cases:
        raise ValueError("empty case inventory")
    seen = set()
    unresolved = []
    for row in cases:
        key = row["id"]
        def require(ok, reason):
            if not ok:
                raise ValueError(f"{key}: {reason}")

        require(key and key not in seen, "missing or duplicate identifier")
        seen.add(key)
        require(row["milestone"] in {f"M{i}" for i in range(8)}, "invalid gate")
        for field, choices in data["vocabulary"].items():
            require(row[field] in choices, f"invalid {field}")
        require(row["action"].strip() and row["expect"].strip(), "empty scenario")
        internal = row["scope"] == "engineering"
        ref, status = row["reference"], row["result"]
        require(internal == (ref == "internal"), "reference scope mismatch")
        if ref in ("present", "absent"):
            require(row["reference_proof"].strip() and data["reference_build"].strip()
                    and data["baseline_id"].strip(), "missing reference evidence")
        if status in ("blocked", "fail"):
            require(row["blocker"].strip(), "missing blocker or defect")
        if status not in ("pass", "excluded"):
            unresolved.append(key)
            continue
        require(ref != "unverified", "unclassified comparison")
        require(row["proof"].strip(), "missing proof")
        excluded = row["scope"] == "candidate" and ref == "absent"
        require((status == "excluded") == excluded, "invalid exclusion or pass")
        if status == "pass":
            for field in ("wasabi_revision", "sdk_tested_revision", "gpui_tested_revision",
                          "gpui_platform_tested_revision", "linux_profiles", "run_date"):
                require(data[field], f"missing {field}")
    required = set(Path(__file__).with_name("required-ids.txt").read_text().splitlines())
    missing = required - seen
    if missing:
        raise ValueError(f"missing registered cases: {sorted(missing)}")
    return unresolved


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--release", action="store_true", help="also reject unresolved cases")
    parser.add_argument("register", nargs="?", type=Path,
                        default=Path(__file__).resolve().parents[1] / "parity.toml")
    args = parser.parse_args()
    with args.register.open("rb") as handle:
        data = tomllib.load(handle)
    unresolved = validate(data)
    counts = Counter(c["result"] for c in data["case"])
    print(f"{len(data['case'])} cases, {dict(counts)}. Unresolved: {len(unresolved)}")
    if args.release and unresolved:
        raise SystemExit("Release blocked. First unresolved cases: " + ", ".join(unresolved[:5]))
