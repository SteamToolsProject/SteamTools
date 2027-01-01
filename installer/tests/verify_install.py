"""Exercise the read-only report with inert files and a simulated Steam process."""

import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile

from coexist import CORE, SOURCE


# 只在测试子进程里模拟进程信息. 不启动 Steam, 不依赖机器上的真实安装.
COMMAND = r"""
function Get-Process {
    [CmdletBinding()] param([string]$Name)
    if ($Name -ne 'steam') { throw 'unexpected process' }
    [pscustomobject]@{ Path = Join-Path $PWD 'steam.exe'; Id = 12345; HasExited = $false
        StartTime = [DateTimeOffset]::FromUnixTimeMilliseconds(2000) }
}
& ./tests/verify-install.ps1 -Checksums ./checksums.sha256
"""


def digest(body):
    return hashlib.sha256(body).hexdigest()


def exercise(root, shell):
    data = root / "steamtools"
    data.mkdir()
    (root / "tests").mkdir()
    shutil.copyfile(SOURCE / "tests/verify-install.ps1", root / "tests/verify-install.ps1")
    (root / "steam.exe").write_bytes(b"fixture")
    hashes = []
    for name in CORE:
        (root / name).write_bytes(name.encode())
        hashes.append(digest(name.encode()))
    (root / "checksums.sha256").write_text("".join(f"{h}  {n}\n" for h, n in zip(hashes, CORE)))
    (root / "legacy-releases.txt").write_text("v8.0.0 " + " ".join(hashes))
    (root / "ost-releases.txt").write_text(
        f"v9.0.0 {'0' * 64} {digest(b'host')} {digest(b'old')} -\n"
        f"9.1.0 {'0' * 64} {digest(b'host')} {digest(b'one')} {digest(b'two')}\n")
    receipt = data / "installed.sha256"
    loader = data / "loader.log"
    host = data / "host.log"
    loader.write_text("ts_unix_ms=1999 pid=12345 proxy=dwmapi event=host_load ok=1 restored=none win_err=0\n")
    host.write_text('ts_unix_ms=2500 session=stt-12345-1500-1 message="status=init complete"\n'
                    'ts_unix_ms=2500 session=stt-12346-2100-1 message="status=init complete"\n')

    def check(*markers):
        def snapshot():
            return {p: p.read_bytes() if p.is_file() else None for p in root.rglob("*")}
        before = snapshot()
        result = subprocess.run([shell, "-NoProfile", "-Command", COMMAND], cwd=root,
                                capture_output=True, check=True, timeout=15)
        report = result.stdout.decode("ascii")
        assert before == snapshot()
        assert not any(value in report for value in (root.name, "12345", "private-fixture", *hashes))
        for marker in markers:
            assert marker in report, (marker, report)

    check("steamtools_release=v8.0.0", "receipt=absent", "loader [not_observed]", "host [not_observed]")
    receipt.write_text("\n".join(hashes + ["-"] * 3) + "\n")
    (root / "OpenSteamTool.dll").write_bytes(b"host")
    (root / CORE[1]).write_bytes(b"one")
    loader.write_text("ts_unix_ms=2300 pid=12345 proxy=xinput1_4 event=host_load ok=0 restored=none win_err=126\n")
    host.write_text('ts_unix_ms=2500 session=stt-12345-2100-1 message="host_init=failed private-fixture"\n')
    check("ost_release=no_match", "ost_data=True", "receipt=present", "host [host_init=failed]",
          "dwmapi.dll=present known_ost=True receipt_match=False package_match=False", "ok=0 restored=none win_err=126")
    (root / CORE[2]).write_bytes(b"two")
    check("ost_release=9.1.0", "steamtools_release=no_match")
    (root / CORE[1]).write_bytes(b"old")
    (root / CORE[2]).rename(root / (CORE[2] + ".stt-paused"))
    receipt.write_text("invalid")
    check("ost_release=v9.0.0", "saved_slots=1", "xinput1_4.dll=missing", "receipt=invalid")
    print("PASS", shell, "4 read-only checks: stale logs, mixed files, full OST, old OST with saved file")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to enable test assertions")
    for command in ("powershell.exe", "pwsh"):
        if shutil.which(command):
            with tempfile.TemporaryDirectory(prefix="verify-install-") as folder:
                exercise(Path(folder), command)
