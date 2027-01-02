"""Check RustSec findings against both production dependency trees."""

import json
from pathlib import Path
import subprocess
import sys

# Songbird 0.6.1 pins ringbuf 0.4 and davey 0.1. Recheck these entries on
# upstream updates. Never exempt a different crate version or advisory.
KNOWN_IN_BUILD = {
    ("crypto-bigint", "0.5.5"): {"RUSTSEC-2026-0387"},
    ("ringbuf", "0.4.8"): {"RUSTSEC-2026-0293"},
    ("libcrux-secrets", "0.0.5"): {"RUSTSEC-2026-0212"},
    ("libcrux-sha3", "0.0.8"): {"RUSTSEC-2026-0207", "RUSTSEC-2026-0208"},
}

# An exception here becomes an error if the package enters either build.
LOCK_ONLY = {
    ("libcrux-aesgcm", "0.0.7"): {"RUSTSEC-2026-0209", "RUSTSEC-2026-0211"},
    ("libcrux-chacha20poly1305", "0.0.7"): {"RUSTSEC-2026-0124"},
    ("libcrux-kem", "0.0.7"): {"RUSTSEC-2026-0330", "RUSTSEC-2026-0331"},
}


TARGETS = ("x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc")
ROOT = Path(__file__).resolve().parents[1]


def build_packages(target):
    output = subprocess.check_output(
        [
            "cargo", "tree", "--locked", "--color", "never",
            "--manifest-path", str(ROOT / "Cargo.toml"),
            "--target", target, "--edges", "normal,build",
            "--prefix", "none", "--format", "{p}",
        ],
        text=True,
    )
    packages = set()
    for line in output.splitlines():
        # The package ID starts with "name vX.Y.Z", sometimes followed by a path or (*).
        name, version, *_ = line.split()
        if not version.startswith("v"):
            raise ValueError(f"Unexpected cargo tree output for {target}")
        packages.add((name, version[1:]))
    if not any(name == "porygon-z" for name, _ in packages):
        raise ValueError(f"Missing Porygon-Z dependency tree for {target}")
    return packages


def check(report, builds):
    findings = report["vulnerabilities"]["list"]
    if len(findings) != report["vulnerabilities"]["count"]:
        raise ValueError("Incomplete advisory report")
    errors = in_build = 0
    for item in findings:
        pkg = item["package"]
        key = (pkg["name"], pkg["version"])
        advisory = item["advisory"]["id"]
        targets = [target for target in TARGETS if key in builds[target]]
        in_build += bool(targets)
        known = advisory in KNOWN_IN_BUILD.get(key, ()) or (
            not targets and advisory in LOCK_ONLY.get(key, ())
        )
        errors += not known
        level = "warning" if known else "error"
        scope = ", ".join(targets) or "lockfile only"
        print(f"::{level}::{key[0]} {key[1]} ({scope})  "
              f"https://rustsec.org/advisories/{advisory}.html")
    for category, items in report["warnings"].items():
        for item in items:
            print(f"{category} - {item['package']['name']} {item['package']['version']}")
    print(f"RustSec reported {len(findings)} advisories. {in_build} in build trees, "
          f"{len(findings) - in_build} in lockfile only, {errors} outside the baseline.")
    return errors


if __name__ == "__main__":
    lock = ROOT / "Cargo.lock"
    result = subprocess.run(
        ["cargo", "audit", "--file", str(lock), "--json"], stdout=subprocess.PIPE, check=False
    )
    if result.returncode not in (0, 1):
        sys.exit(result.returncode)
    report = json.loads(result.stdout)
    if result.returncode == 1 and not report["vulnerabilities"]["list"]:
        sys.exit("Audit failed without a finding")
    builds = {target: build_packages(target) for target in TARGETS}
    sys.exit(1 if check(report, builds) else 0)
