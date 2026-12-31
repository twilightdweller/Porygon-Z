"""Report all RustSec findings. Only existing, exact dependency versions can warn."""

import json
from pathlib import Path
import subprocess
import sys

# Songbird 0.6.1 pins ringbuf 0.4 and davey 0.1. Recheck these entries on
# upstream updates. Never exempt a different crate version or advisory.
KNOWN = {
    ("crypto-bigint", "0.5.5"): {"RUSTSEC-2026-0387"},
    ("ringbuf", "0.4.8"): {"RUSTSEC-2026-0293"},
    ("libcrux-secrets", "0.0.5"): {"RUSTSEC-2026-0212"},
    ("libcrux-sha3", "0.0.8"): {"RUSTSEC-2026-0207", "RUSTSEC-2026-0208"},
    # Optional packages in the lockfile, absent from the Windows and Linux builds.
    ("libcrux-aesgcm", "0.0.7"): {"RUSTSEC-2026-0209", "RUSTSEC-2026-0211"},
    ("libcrux-chacha20poly1305", "0.0.7"): {"RUSTSEC-2026-0124"},
    ("libcrux-kem", "0.0.7"): {"RUSTSEC-2026-0330", "RUSTSEC-2026-0331"},
}


def check(report):
    findings = report["vulnerabilities"]["list"]
    if len(findings) != report["vulnerabilities"]["count"]:
        raise ValueError("Incomplete advisory report")
    new = 0
    for item in findings:
        pkg = item["package"]
        key = (pkg["name"], pkg["version"])
        advisory = item["advisory"]["id"]
        known = advisory in KNOWN.get(key, ())
        new += not known
        level = "warning" if known else "error"
        print(f"::{level}::{key[0]} {key[1]}  https://rustsec.org/advisories/{advisory}.html")
    for category, items in report["warnings"].items():
        for item in items:
            print(f"{category} - {item['package']['name']} {item['package']['version']}")
    print(f"RustSec reported {len(findings)} advisories, including {new} new findings.")
    return new


if __name__ == "__main__":
    lock = Path(__file__).resolve().parents[1] / "Cargo.lock"
    result = subprocess.run(
        ["cargo", "audit", "--file", str(lock), "--json"], stdout=subprocess.PIPE, check=False
    )
    if result.returncode not in (0, 1):
        sys.exit(result.returncode)
    report = json.loads(result.stdout)
    if result.returncode == 1 and not report["vulnerabilities"]["list"]:
        sys.exit("Audit failed without a finding")
    sys.exit(1 if check(report) else 0)
