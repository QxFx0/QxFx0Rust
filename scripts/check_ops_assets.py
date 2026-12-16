#!/usr/bin/env python3
"""Static security/ops gate for deployment assets and GitHub workflows.

Checks (no privileges or systemd installation required):

1. Every operational shell script passes `sh -n`.
2. Every systemd service carries the expected sandboxing directives, runs as
   `qxfx0`, and has an empty capability bounding set.
3. Every systemd timer is enabled and references its matching service.
4. The backup and soak wrappers still refuse `/` as their writable root.
5. Every `actions/checkout` step in `.github/workflows/*.yml` disables
   persisted credentials.
6. Every workflow declares least-privilege top-level `permissions` with
   `contents: read`.
"""

from __future__ import annotations

import pathlib
import re
import subprocess
import sys

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
SHELL_SCRIPTS = [
    "ops/qxfx0-backup.sh",
    "ops/qxfx0-monitor.sh",
    "ops/qxfx0-soak.sh",
    "scripts/diagnostic-soak-1000.sh",
    "scripts/soak-report.sh",
]
REQUIRED_SERVICE_LINES = [
    "User=qxfx0",
    "Group=qxfx0",
    "EnvironmentFile=-/etc/qxfx0/qxfx0.env",
    "NoNewPrivileges=true",
    "CapabilityBoundingSet=",
    "AmbientCapabilities=",
    "PrivateDevices=true",
    "PrivateTmp=true",
    "ProtectClock=true",
    "ProtectControlGroups=true",
    "ProtectHome=true",
    "ProtectHostname=true",
    "ProtectKernelLogs=true",
    "ProtectKernelModules=true",
    "ProtectKernelTunables=true",
    "ProtectSystem=strict",
    "RestrictNamespaces=true",
    "RestrictRealtime=true",
    "RestrictSUIDSGID=true",
    "LockPersonality=true",
    "MemoryDenyWriteExecute=true",
    "SystemCallArchitectures=native",
    "UMask=0077",
    "Type=oneshot",
]


def fail(message: str) -> None:
    print(f"ops-assets FAIL: {message}")
    raise SystemExit(1)


def check_shell_syntax() -> None:
    for relative in SHELL_SCRIPTS:
        path = REPO_ROOT / relative
        if not path.is_file():
            fail(f"missing shell script: {relative}")
        result = subprocess.run(["sh", "-n", str(path)], capture_output=True, text=True)
        if result.returncode != 0:
            fail(f"shell syntax error in {relative}: {result.stderr.strip()}")
    print(f"ops-assets: shell syntax OK ({len(SHELL_SCRIPTS)} scripts)")


def check_systemd_services() -> None:
    systemd_dir = REPO_ROOT / "ops" / "systemd"
    services = sorted(systemd_dir.glob("*.service"))
    timers = sorted(systemd_dir.glob("*.timer"))
    if not services:
        fail("no systemd services found")
    if len(services) != len(timers):
        fail("each systemd service needs a matching timer")
    for service in services:
        lines = {line.strip() for line in service.read_text(encoding="utf-8").splitlines()}
        missing = [required for required in REQUIRED_SERVICE_LINES if required not in lines]
        if missing:
            fail(f"{service.name} lacks hardening directives: {missing}")
        if not any(line.startswith("ReadWritePaths=/var/") for line in lines):
            fail(f"{service.name} has no restricted /var ReadWritePaths")
        if not any(line.startswith("ExecStart=") for line in lines):
            fail(f"{service.name} has no ExecStart")
    for timer in timers:
        text = timer.read_text(encoding="utf-8")
        service_name = timer.name.removesuffix(".timer") + ".service"
        if f"Unit={service_name}" not in text:
            fail(f"{timer.name} does not reference Unit={service_name}")
        if "WantedBy=timers.target" not in text or "[Install]" not in text:
            fail(f"{timer.name} is not enabled via timers.target")
    print(f"ops-assets: systemd units hardened OK ({len(services)} services, {len(timers)} timers)")


def check_wrapper_root_guards() -> None:
    checks = [
        ("ops/qxfx0-backup.sh", 'if [ "$backup_dir" = "/" ]; then'),
        ("ops/qxfx0-soak.sh", 'if [ -z "$soak_root" ] || [ "$soak_root" = "/" ]; then'),
    ]
    for relative, needle in checks:
        text = (REPO_ROOT / relative).read_text(encoding="utf-8")
        if needle not in text:
            fail(f"{relative} lost its root-path guard")
    print("ops-assets: root-path guards OK")


def check_workflow_checkouts() -> None:
    workflows = sorted((REPO_ROOT / ".github" / "workflows").glob("*.yml"))
    if not workflows:
        fail("no GitHub workflows found")
    checkout_count = 0
    for workflow in workflows:
        text = workflow.read_text(encoding="utf-8")
        if not re.search(
            r"^permissions:\n  contents: read\n", text, flags=re.MULTILINE
        ):
            fail(f"{workflow.name}: missing top-level permissions: contents: read")
        for match in re.finditer(r"- name: Checkout repository\n((?:        .*\n)+)", text):
            block = match.group(1)
            checkout_count += 1
            if "uses: actions/checkout@" not in block:
                fail(f"{workflow.name}: checkout step does not pin actions/checkout")
            if "persist-credentials: false" not in block:
                fail(f"{workflow.name}: checkout step must set persist-credentials: false")
    if checkout_count == 0:
        fail("no checkout steps found in workflows")
    print(f"ops-assets: workflow checkouts OK ({checkout_count} checkouts)")


def main() -> int:
    check_shell_syntax()
    check_systemd_services()
    check_wrapper_root_guards()
    check_workflow_checkouts()
    print("ops-assets OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
