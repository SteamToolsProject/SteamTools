"""Run the installer against inert files under a disposable sandbox."""

import hashlib
import json
from functools import cache
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import time
import zipfile


SOURCE = Path(__file__).resolve().parents[1]
ISCC = Path(os.environ["LOCALAPPDATA"]) / "Programs/Inno Setup 6/ISCC.exe"
CORE = ("stbase.dll", "dwmapi.dll", "xinput1_4.dll")
FLAGS = ["/VERYSILENT", "/NORESTART", "/SUPPRESSMSGBOXES"]


@cache
def maintenance_program():
    build_result = subprocess.run([
        "cargo", "build", "--locked", "--offline", "--release", "-p", "stt-update",
        "--bin", "stt-maintenance", "--message-format=json-render-diagnostics",
    ], cwd=SOURCE.parent, stdout=subprocess.PIPE, check=True, timeout=180)
    return next(Path(item["executable"]) for item in map(json.loads, build_result.stdout.splitlines())
                if item.get("executable") and item["target"]["name"] == "stt-maintenance")


def payload(version, name):
    return f"fixture-{version}-{name}".encode()


def build(root, version, *, script="steamtools.iss"):
    for name in (*CORE, "stt-connect-helper.exe"):
        (root / "target/release" / name).write_bytes(payload(version, name))
    subprocess.run(
        [ISCC, "/Q", "/DCOEXIST_TEST", f"/DVERSION={version}", script],
        cwd=root / "installer", check=True, timeout=45,
    )
    return root / f"dist/SteamTools-Setup-{version}.exe"


def wait_for_lock(path, *, present):
    deadline = time.monotonic() + 6
    while path.exists() != present:
        if time.monotonic() >= deadline:
            raise AssertionError(f"expected update.lock present={present}")
        time.sleep(0.03)


def run(exe, expected=0, *args):
    result = subprocess.run([exe, *FLAGS, *args], cwd=exe.parent, timeout=30)
    if result.returncode == 0 and exe.name.startswith("unins"):
        wait_for_lock(exe.parent / "update.lock", present=False)
    assert result.returncode == expected, (exe.name, result.returncode, expected)


def check_install(dest, version):
    lines = (dest / "steamtools/installed.sha256").read_text(encoding="ascii").splitlines()
    assert len(lines) == 6
    for i, name in enumerate(CORE):
        body = (dest / name).read_bytes()
        assert body == payload(version, name)
        assert hashlib.sha256(body).hexdigest() == lines[i].lower()


def switch_lab(root, setup, upgrade):
    """Exercise reversible handoff with two fixed, non-executable test profiles."""
    dest = root / "dist/sandbox"
    original = {name: payload("ost", name) for name in CORE[1:]}
    saved = root / "inactive"
    saved.mkdir()
    marker = dest / "OpenSteamTool.dll"
    marker.write_bytes(b"fixture-marker")
    for name, content in original.items():
        (dest / name).write_bytes(content)

    def suspend(interrupt=False):
        # 测试夹具只接受预定的纯文本, 快照放在卸载器管理范围外.
        if any((dest / n).read_bytes() != body for n, body in original.items()):
            raise ValueError("unknown profile")
        for name in original:
            shutil.copyfile(dest / name, saved / name)
        if any((saved / n).read_bytes() != body for n, body in original.items()):
            raise ValueError("invalid snapshot")
        for name in original:
            (dest / name).unlink()
            if interrupt:
                raise InterruptedError

    def resume():
        if (dest / CORE[0]).exists():
            return False
        for name, body in original.items():
            if (saved / name).read_bytes() != body:
                return False
            if (dest / name).exists() and (dest / name).read_bytes() != body:
                return False
        for name in original:
            if not (dest / name).exists():
                with (dest / name).open("xb") as output:
                    output.write((saved / name).read_bytes())
        return all((dest / n).read_bytes() == data for n, data in original.items())

    try:
        suspend(interrupt=True)
    except InterruptedError:
        assert resume() and resume()
    else:
        raise AssertionError("expected interruption")
    print("PASS interrupted handoff and repeated recovery")
    suspend()
    run(setup)
    check_install(dest, "1.0")
    assert not resume()
    run(upgrade)
    check_install(dest, "2.0")
    run(next((dest / "steamtools").glob("unins*.exe")))
    assert marker.read_bytes() == b"fixture-marker" and resume()
    print("PASS OST fixture -> install -> upgrade -> uninstall -> original bytes")
    suspend()
    (saved / CORE[2]).write_bytes(b"corrupt")
    assert not resume() and not (dest / CORE[1]).exists()
    (saved / CORE[2]).write_bytes(original[CORE[2]])
    (dest / CORE[2]).write_bytes(b"third-party")
    assert not resume() and not (dest / CORE[1]).exists()
    assert (dest / CORE[2]).read_bytes() == b"third-party"
    (dest / CORE[2]).unlink()
    assert resume()
    print("PASS damaged snapshot and intervening file both stop recovery")
    for name in (*original, marker.name):
        (dest / name).unlink()


def legacy_row(version):
    return " ".join([f"v{version}", *(hashlib.sha256(payload(version, n)).hexdigest() for n in CORE)])


def concurrent_install(dest, setup, upgrade, uninstaller):
    hold = dest / "hold.fixture"
    lock = dest / "steamtools/update.lock"
    hold.touch()
    with subprocess.Popen([upgrade, *FLAGS], cwd=upgrade.parent) as first:
        try:
            wait_for_lock(lock, present=True)
            run(setup, 7)
            run(uninstaller, 1)
            try:
                lock.unlink()
            except PermissionError:
                pass
            else:
                raise AssertionError("live lock was removable")
            check_install(dest, "1.0")
            # 在第二次核对前模拟一个不遵守锁约定的其他安装器.
            (dest / CORE[1]).write_bytes(b"foreign")
        finally:
            hold.unlink()
        assert first.wait(timeout=20) == 7
    assert not lock.exists() and (dest / CORE[1]).read_bytes() == b"foreign"
    (dest / CORE[1]).write_bytes(payload("1.0", CORE[1]))
    check_install(dest, "1.0")
    print("PASS concurrent install and uninstall blocked, changed destination preserved")


def legacy_upgrade(root, upgrade):
    dest = root / "dist/sandbox"
    receipt = dest / "steamtools/installed.sha256"
    old = build(root, "0.9", script="legacy.iss")
    run(old)
    assert not receipt.exists()
    note = dest / "steamtools/user.txt"
    note.write_bytes(b"keep")
    backup = dest / (CORE[2] + ".old")
    backup.write_bytes(payload("0.8", CORE[2]))
    run(upgrade)
    check_install(dest, "2.0")
    assert receipt.read_text().splitlines()[5].lower() == hashlib.sha256(backup.read_bytes()).hexdigest()
    shared = dest / CORE[1]
    shared.write_bytes(b"other framework")
    assert len(list(receipt.parent.glob("unins*.exe"))) == 1
    run(next(receipt.parent.glob("unins*.exe")))
    assert note.read_bytes() == b"keep" and shared.read_bytes() == b"other framework"
    assert not backup.exists() and not (dest / CORE[0]).exists()
    print("PASS old uninstall log replaced without deleting foreign files or user data")

    for name in CORE:
        (dest / name).write_bytes(payload("0.8", name))
    shared.write_bytes(payload("0.9", shared.name))
    local_list = dest / "checksums.sha256"
    local_list.write_text("".join(
        f"{hashlib.sha256((dest / n).read_bytes()).hexdigest()}  {n}\n" for n in CORE
    ), encoding="ascii")
    run(upgrade, 7)
    assert not receipt.exists() and shared.read_bytes() == payload("0.9", shared.name)
    shared.write_bytes(payload("0.8", shared.name))
    backup.write_bytes(payload("0.8", CORE[1]))
    run(upgrade, 7)
    assert not receipt.exists() and backup.read_bytes() == payload("0.8", CORE[1])
    backup.unlink()
    print("PASS mixed releases, local checksums and wrong backup slot rejected")
    run(upgrade, 0, "/LANG=english")
    check_install(dest, "2.0")
    assert local_list.exists() and note.read_bytes() == b"keep"
    print("PASS intact portable release upgraded without a receipt")


def portable_upgrade(dest, upgrade):
    # 新便携包尚不在历史清单中, 从打包脚本获取安装记录.
    package = dest.parent / "portable"
    package.mkdir()
    for name in CORE:
        (package / name).write_bytes(payload("portable", name))
    shell = shutil.which("pwsh") or "powershell.exe"
    subprocess.run([
        shell, "-NoProfile", "-File",
        SOURCE.parent / "tools/write-release-checksums.ps1", "-Dist", package,
    ], check=True, timeout=20)
    subprocess.run([
        shell, "-NoProfile", "-Command",
        "Compress-Archive -Path portable/* -DestinationPath portable.zip -ErrorAction Stop",
    ], cwd=dest.parent, check=True, timeout=30)
    with zipfile.ZipFile(dest.parent / "portable.zip") as archive:
        archive.extractall(dest)
    check_install(dest, "portable")
    entries = (dest / "steamtools/installed.sha256").read_text(encoding="ascii").splitlines()
    assert entries[3:] == ["-"] * 3
    assert (dest / "checksums.sha256").read_text(encoding="ascii").splitlines() == [
        f"{entries[i]}  {name}" for i, name in enumerate(CORE)
    ]
    run(upgrade, 0, "/LANG=chinesesimplified")
    check_install(dest, "2.0")
    print("PASS portable package receipt matches release checksums and upgrades")


def prepare_fixture(root):
    for name in ("installer", "assets", "target/release", "dist/sandbox"):
        (root / name).mkdir(parents=True)
    shutil.copyfile(maintenance_program(), root / "target/release/stt-maintenance.exe")
    shutil.copyfile(SOURCE / "ost-releases.txt", root / "installer/ost-releases.txt")
    for name in ("steamtools.iss", "wizard.iss", "ownership.iss", "rail.png", "rail.ico"):
        shutil.copyfile(SOURCE / name, root / "installer" / name)
    shutil.copyfile(SOURCE / "tests/legacy.iss", root / "installer/legacy.iss")
    # 仅向隔离包增加测试摘要. 正式分支编译时使用原始历史清单.
    history = root / "installer/legacy-releases.txt"
    published = (SOURCE / history.name).read_text(encoding="ascii")
    history.write_text(published.rstrip() + "\n" + legacy_row("0.8") + "\n" + legacy_row("0.9") + "\n",
                       encoding="ascii")
    for name in ("assets/steam_api64.dll", "assets/wintun.dll", "README.md", "LICENSE"):
        (root / name).write_bytes(b"fixture")
    dest = root / "dist/sandbox"
    for name in ("fixture.txt", "steam.exe"):
        (dest / name).write_bytes(b"fixture")
    return dest


def exercise(root, scenario):
    dest = prepare_fixture(root)
    setup = build(root, "1.0")
    upgrade = build(root, "2.0")
    shutil.copyfile(SOURCE / "legacy-releases.txt", root / "installer/legacy-releases.txt")
    # 只编译正式分支, 不运行或注册此包.
    subprocess.run(
        [ISCC, "/Q", "/DVERSION=compile-only", "steamtools.iss"],
        cwd=root / "installer", check=True, timeout=45,
    )
    if scenario == "switch":
        switch_lab(root, setup, upgrade)
        return
    if scenario == "legacy":
        legacy_upgrade(root, upgrade)
        return
    if scenario == "portable":
        portable_upgrade(dest, upgrade)
        return
    shared = dest / CORE[1]
    other = payload("ost", shared.name)
    shared.write_bytes(other)
    run(setup, 7)
    assert shared.read_bytes() == other and not (dest / "steamtools").exists()
    print("PASS unknown file without OST marker")
    marker = dest / "OpenSteamTool.dll"
    marker.write_bytes(b"fixture-marker")
    run(setup, 7)
    assert shared.read_bytes() == other and not (dest / CORE[0]).exists()
    print("PASS unknown file with OST marker")
    shared.unlink()
    run(setup)
    check_install(dest, "1.0")
    run(upgrade)
    check_install(dest, "2.0")
    print("PASS residual OST data and verified upgrade")
    shared.write_bytes(other)
    run(upgrade, 7)
    assert shared.read_bytes() == other
    print("PASS same-length replacement")
    backup = dest / (CORE[2] + ".old")
    backup.write_bytes(b"external backup")
    user_data = dest / "steamtools/user.txt"
    user_data.write_bytes(b"user settings")
    run(next((dest / "steamtools").glob("unins*.exe")))
    assert shared.read_bytes() == other and marker.read_bytes() == b"fixture-marker"
    assert user_data.read_bytes() == b"user settings"
    assert backup.read_bytes() == b"external backup"
    assert not (dest / CORE[0]).exists() and not (dest / CORE[2]).exists()
    print("PASS selective uninstall and preserved user data")
    shared.unlink()
    run(setup, 7)
    assert backup.read_bytes() == b"external backup"
    print("PASS unknown backup")
    backup.unlink()
    run(setup)
    check_install(dest, "1.0")
    (dest / "steamtools/installed.sha256").write_bytes(b"broken")
    run(upgrade, 7)
    uninstaller = next((dest / "steamtools").glob("unins*.exe"))
    run(uninstaller, 1)
    assert uninstaller.exists()
    assert all((dest / name).read_bytes() == payload("1.0", name) for name in CORE)
    print("PASS invalid receipt never authorizes deletion or upgrade")
    run(setup)
    check_install(dest, "1.0")
    lock = dest / "steamtools/update.lock"
    lock.touch()
    run(upgrade, 7)
    run(uninstaller, 1)
    check_install(dest, "1.0")
    lock.unlink()
    concurrent_install(dest, setup, upgrade, uninstaller)
    receipt = dest / "steamtools/installed.sha256"
    receipt.chmod(stat.S_IREAD)
    try:
        run(upgrade, 7)
        run(uninstaller, 1)
        check_install(dest, "1.0")
    finally:
        receipt.chmod(stat.S_IWRITE | stat.S_IREAD)
    with receipt.open("rb"):
        run(upgrade, 7)
        check_install(dest, "1.0")
    print("PASS read-only or locked receipt prevents changes before copying files")
    entries = receipt.read_text(encoding="ascii").splitlines()
    entries[4] = entries[1]
    entries[1] = hashlib.sha256(b"planned").hexdigest()
    receipt.write_bytes(("\n".join(entries) + "\n").encode("ascii"))
    run(upgrade)
    check_install(dest, "2.0")
    assert receipt.read_text().splitlines()[4] == "-"
    print("PASS setup recognizes prewritten update record after interruption")
    # 模拟更新器的 LF 记录, 新文件和旧备份都要能在卸载时被识别.
    entries = receipt.read_text(encoding="ascii").splitlines()
    previous = dest / (CORE[1] + ".old")
    shared.rename(previous)
    shared.write_bytes(payload("3.0", CORE[1]))
    entries[4] = entries[1]
    entries[1] = hashlib.sha256(shared.read_bytes()).hexdigest()
    receipt.write_bytes(("\n".join(entries) + "\n").encode("ascii"))
    run(uninstaller)
    assert all(not (dest / name).exists() for name in CORE)
    assert not previous.exists()
    print("PASS receipt repair, update lock and LF-delimited update receipt")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to enable test assertions")
    for lab in ("portable", "legacy", "switch", "ownership"):
        with tempfile.TemporaryDirectory(prefix="ownership-fixture-") as folder:
            exercise(Path(folder), lab)
