"""Exercise the visible Inno wizard using only disposable COEXIST_TEST packages."""

from contextlib import contextmanager
import ctypes as ct
from ctypes import wintypes as win
import hashlib
from pathlib import Path
import subprocess
import tempfile
import time

from coexist import CORE, build, check_install, prepare_fixture, run, wait_for_lock


user = ct.WinDLL("user32", use_last_error=True)
enum_proc = ct.WINFUNCTYPE(win.BOOL, win.HWND, win.LPARAM)
user.FindWindowW.argtypes = [win.LPCWSTR, win.LPCWSTR]
user.FindWindowW.restype = win.HWND
user.GetLastActivePopup.argtypes = [win.HWND]
user.GetLastActivePopup.restype = win.HWND
user.EnumChildWindows.argtypes = [win.HWND, enum_proc, win.LPARAM]
user.IsWindowVisible.argtypes = user.IsWindowEnabled.argtypes = [win.HWND]
user.GetClassNameW.argtypes = [win.HWND, win.LPWSTR, ct.c_int]
user.SendMessageTimeoutW.argtypes = [win.HWND, win.UINT, win.WPARAM, ct.c_void_p, win.UINT, win.UINT,
                                     ct.c_void_p]
user.PostMessageW.argtypes = [win.HWND, win.UINT, win.WPARAM, win.LPARAM]
WM_GETTEXT = 0x000D
SMTO_ABORTIFHUNG = 0x0002
BM_CLICK = 0x00F5
FILES = (*CORE, *(name + ".old" for name in CORE))
OST_PROFILES = {"old": (b"old", b"one", None), "new": (b"new", b"two", b"three")}


def controls(window):
    items = []

    @enum_proc
    def collect(hwnd, _):
        if user.IsWindowVisible(hwnd):
            name = ct.create_unicode_buffer(64)
            caption = ct.create_unicode_buffer(1024)
            user.GetClassNameW(hwnd, name, len(name))
            user.SendMessageTimeoutW(hwnd, WM_GETTEXT, len(caption), caption, SMTO_ABORTIFHUNG, 500, None)
            if caption.value:
                items.append((hwnd, name.value, caption.value))
        return True

    user.EnumChildWindows(window, collect, 0)
    return items


def wait_for(read, expected):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        result = read()
        if result:
            return result
        time.sleep(0.04)
    raise AssertionError(f"wizard timeout waiting for {expected}")


class Wizard:
    def __init__(self, setup, lang, process):
        self.dest = setup.parent / "sandbox"
        self.zh = lang == "chinesesimplified"
        self.process = process
        title = f"SteamTools fixture {setup.parent.parent.name}"
        self.window = wait_for(lambda: user.FindWindowW("TWizardForm", title), "test window")
        self.directory()

    def ui(self, zh, en):
        return zh if self.zh else en

    def page(self, heading, action, *, path=True, note=None):
        def current():
            items = controls(self.window)
            labels = [text for _, cls, text in items if cls == "TNewStaticText"]
            if heading not in labels or (note and note not in labels):
                return None
            if not any(cls == "TNewButton" and text == action and user.IsWindowEnabled(h)
                       for h, cls, text in items):
                return None
            if not any(cls == "TPanel" and text == action for _, cls, text in items):
                return None
            if path and [text for _, cls, text in items if cls.endswith("Edit")] != [str(self.dest)]:
                return None
            return labels

        return wait_for(current, f"{heading} / {action} / {note}")

    def directory(self):
        self.page(self.ui("选择 Steam 目录", "Choose your Steam folder"), self.ui("下一步", "Continue"))

    def click(self, zh, en, *, window=None):
        caption = self.ui(zh, en)

        def button():
            return next((h for h, cls, text in controls(window or self.window)
                         if cls == "TNewButton" and text == caption and user.IsWindowEnabled(h)), None)

        hwnd = wait_for(button, caption)
        if not user.PostMessageW(hwnd, BM_CLICK, 0, 0):
            raise ct.WinError(ct.get_last_error())

    def cancel(self, *, confirm):
        self.click("取消", "Cancel")
        dialog = wait_for(lambda: (h := user.GetLastActivePopup(self.window)) != self.window and h,
                          "exit confirmation")
        if confirm:
            self.click("是(&Y)", "&Yes", window=dialog)
            assert self.process.wait(timeout=8) == 2
        else:
            self.click("否(&N)", "&No", window=dialog)
            wait_for(lambda: user.IsWindowEnabled(self.window), "return to setup")

    def conflict(self, files, *, ost, rescanned=False):
        heading = (self.ui("重新检测完成，仍有同名文件冲突", "Scan complete · File conflict remains")
                   if rescanned else self.ui("同名文件冲突，安装已暂停", "File conflict · Setup paused"))
        labels = self.page(heading, self.ui("重新检测", "Scan again"), note=", ".join(files))
        assert any("OpenSteamTool" in label for label in labels) == ost
        assert any(self.ui("原文件已保留", "Files kept") in label for label in labels)

    def ready(self, *, ost, rescanned=False):
        heading = (self.ui("冲突已解除，请确认安装", "Conflict cleared · Ready to install")
                   if rescanned else self.ui("确认安装", "Ready to install"))
        labels = self.page(heading, self.ui("安装", "Install"))
        if ost:
            assert self.ui("发现 OpenSteamTool 数据，没有同名文件冲突。",
                           "OpenSteamTool data found. No conflicting files.") in labels
        else:
            assert self.ui("没有需要替换的同名核心文件。", "No existing core files to replace.") in labels

    def paused(self, files):
        labels = self.page(self.ui("暂时无法安装", "Installation paused"), self.ui("返回", "Back"),
                           path=False, note=", ".join(files))
        assert self.ui("确认后发现同名文件冲突。原文件已保留，请点击「返回」核对。",
                       "Setup found a new conflict and kept the files. Click Back to review.") in labels

    def management(self, *, restore, confirm=True, before_confirm=None):
        if restore:
            self.click("恢复 SteamTools", "Restore SteamTools")
        else:
            self.click("暂停 SteamTools", "Pause SteamTools")
        dialog = wait_for(lambda: (h := user.GetLastActivePopup(self.window)) != self.window and h,
                          "management confirmation")
        if before_confirm:
            before_confirm()
        if confirm:
            self.click("是(&Y)", "&Yes", window=dialog)
        else:
            self.click("否(&N)", "&No", window=dialog)
        wait_for(lambda: user.IsWindowEnabled(self.window), "return to setup")

    def management_result(self, *, restored):
        title = (self.ui("SteamTools 文件已恢复", "SteamTools files restored") if restored
                 else self.ui("SteamTools 已暂停", "SteamTools is paused"))
        self.page(title, self.ui("关闭", "Close"))
        self.page(title, self.ui("重新检测", "Scan again"))
        self.click("关闭", "Close")
        # 没有执行安装步骤, Inno 用取消退出码结束向导.
        assert self.process.wait(timeout=8) == 2

    def no_management(self):
        assert not any(cls == "TNewButton" and "SteamTools" in text for _, cls, text in controls(self.window))


@contextmanager
def wizard(setup, lang):
    with subprocess.Popen(
        [setup, "/CURRENTUSER", "/NORESTART", f"/LANG={lang}"], cwd=setup.parent
    ) as process:
        try:
            yield Wizard(setup, lang, process)
        finally:
            if process.poll() is None:
                # 超时时只关闭本次启动的测试包及其子进程.
                subprocess.run(["taskkill", "/PID", str(process.pid), "/T", "/F"],
                               stdout=subprocess.DEVNULL, timeout=5)
                process.wait(timeout=5)
                time.sleep(0.3)


def snapshot(dest):
    return {p.relative_to(dest): p.read_bytes() if p.is_file() else None for p in dest.rglob("*")}


def exercise_management(root, lang):
    dest = prepare_fixture(root)
    setup = build(root, "1.0")
    run(setup)
    (dest / "opensteamtool.toml").write_bytes(b"ost-user-data")
    (dest / "config/lua").mkdir(parents=True)
    (dest / "config/lua/user.lua").write_bytes(b"user-data")
    before = snapshot(dest)
    shared = [dest / name for name in CORE[1:]]
    saved = [dest / (name + ".stt-paused") for name in CORE[1:]]
    receipt = dest / "steamtools/installed.sha256"
    lock = dest / "steamtools/update.lock"

    def installed(w):
        w.page(w.ui("更新 SteamTools", "Update SteamTools"), w.ui("继续安装", "Install"))

    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        installed(w)
        w.management(restore=False, confirm=False)
        installed(w)
        assert snapshot(dest) == before
        w.management(restore=False)
        w.management_result(restored=False)
    paused = snapshot(dest)
    assert all(not p.exists() for p in shared)
    assert all(p.read_bytes() == before[Path(name)] for name, p in zip(CORE[1:], saved))
    assert not lock.exists() and not (dest / "steamtools/stt-maintenance.exe").exists()
    run(setup, 7)
    assert snapshot(dest) == paused
    print("PASS", lang, "cancel keeps bytes, pause frees both names, silent setup blocked")

    shared[0].write_bytes(b"other-framework")
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.page(w.ui("原位置已有同名文件", "Original file names are in use"),
               w.ui("重新检测", "Scan again"), note=shared[0].name)
        w.no_management()
        assert shared[0].read_bytes() == b"other-framework"
        shared[0].unlink()
        w.click("重新检测", "Scan again")
        w.page(w.ui("SteamTools 已暂停", "SteamTools is paused"), w.ui("恢复 SteamTools", "Restore SteamTools"))
        assert snapshot(dest) == paused
        w.management(restore=True)
        w.management_result(restored=True)
    assert snapshot(dest) == before
    print("PASS", lang, "foreign file blocks restore, round trip preserves all bytes")

    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        installed(w)
        w.management(restore=False, before_confirm=lock.touch)
        w.page(w.ui("安装、卸载或更新正在进行", "Another operation is in progress"), w.ui("重新检测", "Scan again"))
        lock.unlink()
        assert snapshot(dest) == before
        w.click("重新检测", "Scan again")
        installed(w)
        w.management(restore=False, before_confirm=lambda: shared[1].write_bytes(b"external"))
        w.page(w.ui("目录或文件已变化", "Folder or files changed"), w.ui("重新检测", "Scan again"))
        assert shared[1].read_bytes() == b"external" and not any(p.exists() for p in saved)
        shared[1].write_bytes(before[Path(shared[1].name)])
        w.cancel(confirm=True)
    assert snapshot(dest) == before
    print("PASS", lang, "lock and change during confirmation block pause")

    # 只完成第一个改名就中断. 重开后只恢复暂存件, 不重新安装.
    shared[0].rename(saved[0])
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.page(w.ui("上次操作未完成", "An earlier change was interrupted"),
               w.ui("恢复 SteamTools", "Restore SteamTools"))
        w.management(restore=True)
        w.management_result(restored=True)
    assert snapshot(dest) == before
    print("PASS", lang, "partial handoff restored without reinstalling")

    # 伪造本地记录, 文件和记录虽吻合但不属于内置版本.
    shared[0].write_bytes(b"external")
    entries = receipt.read_text(encoding="ascii").splitlines()
    entries[1] = hashlib.sha256(b"external").hexdigest()
    receipt.write_text("\n".join(entries) + "\n", encoding="ascii")
    forged = snapshot(dest)
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        installed(w)
        w.no_management()
        w.cancel(confirm=True)
    assert snapshot(dest) == forged
    receipt.write_bytes(before[receipt.relative_to(dest)])
    shared[0].write_bytes(before[Path(shared[0].name)])
    print("PASS", lang, "matching local receipt alone cannot authorize pause")

    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        installed(w)
        w.management(restore=False)
        w.management_result(restored=False)
    saved[0].write_bytes(b"corrupt")
    uninstaller = next(receipt.parent.glob("unins*.exe"))
    damaged = snapshot(dest)
    run(uninstaller, 1)
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.page(w.ui("暂存文件需要核对", "Saved files need review"), w.ui("重新检测", "Scan again"))
        w.no_management()
        w.cancel(confirm=True)
    assert snapshot(dest) == damaged
    saved[0].write_bytes(before[Path(shared[0].name)])
    # 同内容的新文件也要保留, 不能根据摘要同时删除两份.
    shared[0].write_bytes(b"external")
    shared[1].write_bytes(saved[1].read_bytes())
    intact = snapshot(dest)
    with saved[1].open("rb"):
        run(uninstaller, 1)
        assert snapshot(dest) == intact
    print("PASS", lang, "locked saved file blocks uninstall before removing any file")
    run(uninstaller)
    assert shared[0].read_bytes() == b"external" and shared[1].read_bytes() == before[Path(shared[1].name)]
    assert all(not p.exists() for p in saved)
    assert not receipt.exists() and not (dest / CORE[0]).exists()
    assert (dest / "config/lua/user.lua").read_bytes() == b"user-data"
    assert (dest / "opensteamtool.toml").read_bytes() == b"ost-user-data"
    print("PASS", lang, "damaged file retained, paused uninstall preserves foreign files")


def exercise_ost_protection(dest, setup, lang):
    host = dest / "OpenSteamTool.dll"
    shared = [dest / name for name in CORE[1:]]
    record = dest / "steamtools/installed.sha256"
    host.write_bytes(OST_PROFILES["old"][0])
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.page(w.ui("更新 SteamTools", "Update SteamTools"), w.ui("继续安装", "Install"))
        # 文件名, 长度和 OST 存在标志都不变, 只有主文件内容变化.
        host.write_bytes(OST_PROFILES["new"][0])
        changed = snapshot(dest)
        w.click("继续安装", "Install")
        labels = w.page(w.ui("暂时无法安装", "Installation paused"), w.ui("返回", "Back"), path=False)
        assert w.ui("目录或文件内容有变化，请返回确认。",
                    "The destination changed. Go back and review it again.") in labels
        w.click("取消", "Cancel")
        assert w.process.wait(timeout=8) == 7
    assert snapshot(dest) == changed
    print("PASS", lang, "changing only the OST host after review blocks installation")

    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.management(restore=False)
        w.management_result(restored=False)
    paused = snapshot(dest)
    for version, (body, first, second) in OST_PROFILES.items():
        host.write_bytes(body)
        shared[0].write_bytes(first)
        if second is not None:
            shared[1].write_bytes(second)
        occupied = snapshot(dest)
        with wizard(setup, lang) as w:
            w.click("下一步", "Continue")
            conflicts = CORE[1:2] if second is None else CORE[1:]
            labels = w.page(w.ui("原位置已有同名文件", "Original file names are in use"),
                            w.ui("重新检测", "Scan again"), note=", ".join(conflicts))
            assert any(f"OpenSteamTool {version}" in label for label in labels)
            w.no_management()
            w.cancel(confirm=True)
        assert snapshot(dest) == occupied
        for file in shared:
            file.unlink(missing_ok=True)
    host.write_bytes(changed[host.relative_to(dest)])
    assert snapshot(dest) == paused
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.management(restore=True)
        w.management_result(restored=True)
    assert snapshot(dest) == changed
    print("PASS", lang, "paused setup identifies both OST profiles and refuses to overwrite them")

    # 模拟错误的本地记录. 卸载时即使摘要吻合, 也要保留 OST 的原件和备份.
    entries = record.read_text(encoding="ascii").splitlines()
    protected = {host: OST_PROFILES["new"][0]}
    for i, path in enumerate(shared, 1):
        protected[path] = OST_PROFILES["new"][i]
        protected[dest / FILES[i + 3]] = protected[path]
        entries[i] = entries[i + 3] = hashlib.sha256(protected[path]).hexdigest()
    for path, body in protected.items():
        path.write_bytes(body)
    record.write_text("\n".join(entries) + "\n", encoding="ascii")
    run(next(record.parent.glob("unins*.exe")))
    assert all(path.read_bytes() == body for path, body in protected.items())
    assert not record.exists() and not (dest / CORE[0]).exists()
    print("PASS", lang, "uninstall keeps recognized OST files and backups despite a matching receipt")


def exercise(root, lang):
    dest = prepare_fixture(root)
    # 仅给这次夹具加两条测试摘要. 不接触任何真实第三方程序.
    host = dest / "OpenSteamTool.dll"
    rows = root / "installer/ost-releases.txt"
    with rows.open("a", encoding="ascii") as out:
        for tag, bodies in OST_PROFILES.items():
            digests = [hashlib.sha256(b).hexdigest() if b else "-" for b in bodies]
            out.write("\n" + " ".join([tag, "0" * 64, *digests]) + "\n")
    setup = build(root, "1.0")
    first, second = [dest / n for n in CORE[1:]]
    host.write_bytes(b"old")
    first.write_bytes(b"one")
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        for index, version in enumerate(["old", None, "new", None]):
            if index == 1:
                second.write_bytes(b"three")
            if index == 2:
                host.write_bytes(b"new")
                first.write_bytes(b"two")
            if index == 3:
                host.write_bytes(b"bad")
            if index:
                w.click("重新检测", "Scan again")
            heading = (w.ui("重新检测完成，仍有同名文件冲突", "Scan complete · File conflict remains")
                       if index else w.ui("同名文件冲突，安装已暂停", "File conflict · Setup paused"))
            expected = f"OpenSteamTool {version}" if version else w.ui("无法确认", "may belong")
            def matched():
                labels = w.page(heading, w.ui("重新检测", "Scan again"))
                return any(expected in label for label in labels)
            wait_for(matched, expected)
            w.no_management()
        w.cancel(confirm=True)
    print("PASS", lang, "single and dual OST profiles, mixed files and changed host")
    host.write_bytes(b"new")
    record = dest / "steamtools/installed.sha256"
    record.parent.mkdir()
    values = [hashlib.sha256(body).hexdigest() for body in (b"stub", b"two", b"three")]
    record.write_text("\n".join(values + ["-"] * 3) + "\n", encoding="ascii")
    before = snapshot(dest)
    run(setup, 7)
    assert snapshot(dest) == before
    print("PASS", lang, "local receipt cannot authorize overwriting OST files")
    record.unlink()
    record.parent.rmdir()
    for p in [host, first, second]:
        p.unlink()
    marker = dest / "opensteamtool.toml"
    for name in FILES:
        (dest / name).write_bytes(f"other-{name}".encode())
    before = snapshot(dest)
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.conflict(FILES, ost=False)
        w.click("返回", "Back")
        w.directory()
        assert snapshot(dest) == before
        marker.write_bytes(b"fixture")
        before = snapshot(dest)
        w.click("下一步", "Continue")
        w.conflict(FILES, ost=True)
        w.click("重新检测", "Scan again")
        w.conflict(FILES, ost=True, rescanned=True)
        w.cancel(confirm=False)
        w.conflict(FILES, ost=True, rescanned=True)
        w.cancel(confirm=True)
    assert snapshot(dest) == before
    print("PASS", lang, "six conflicts with and without OST, back and both cancel choices")

    for name in FILES:
        (dest / name).unlink()
    marker.unlink()
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.ready(ost=False)
        (dest / FILES[-1]).write_bytes(b"unexpected")
        before = snapshot(dest)
        w.click("安装", "Install")
        w.paused([FILES[-1]])
        w.click("返回", "Back")
        w.conflict([FILES[-1]], ost=False)
        w.cancel(confirm=True)
    assert snapshot(dest) == before
    print("PASS", lang, "unexpected file after review blocks installation")

    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.conflict([FILES[-1]], ost=False)
        marker.write_bytes(b"fixture")
        (dest / FILES[0]).write_bytes(b"external")
        before = snapshot(dest)
        w.click("重新检测", "Scan again")
        w.conflict([FILES[0], FILES[-1]], ost=True, rescanned=True)
        assert snapshot(dest) == before
        (dest / FILES[0]).unlink()
        (dest / FILES[-1]).unlink()
        before = snapshot(dest)
        w.click("重新检测", "Scan again")
        w.ready(ost=True, rescanned=True)
        assert snapshot(dest) == before
        w.click("安装", "Install")
        w.page(w.ui("文件已安装", "Files installed"), w.ui("关闭", "Close"))
        w.click("关闭", "Close")
        assert w.process.wait(timeout=8) == 0
    check_install(dest, "1.0")
    assert marker.read_bytes() == b"fixture"
    print("PASS", lang, "rescan refreshes conflicts and requires a separate install click")

    backup = dest / FILES[-1]
    backup.write_bytes(b"external")
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.conflict([backup.name], ost=True)
        backup.unlink()
        before = snapshot(dest)
        w.click("重新检测", "Scan again")
        w.page(w.ui("冲突已解除，请确认更新", "Conflict cleared · Ready to update"),
               w.ui("继续安装", "Install"), note=", ".join(CORE))
        assert snapshot(dest) == before
        w.click("返回", "Back")
        w.directory()
        w.click("下一步", "Continue")
        w.page(w.ui("更新 SteamTools", "Update SteamTools"), w.ui("继续安装", "Install"))
        w.cancel(confirm=True)
    assert snapshot(dest) == before
    print("PASS", lang, "verified update re-confirmation and reset after Back")

    # 模拟确认后有其他工具改写文件, 并验证返回后下一次错误不再列出之前的文件.
    lock = dest / "steamtools/update.lock"
    hold = dest / "hold.fixture"
    target = dest / CORE[1]
    original = target.read_bytes()
    with wizard(setup, lang) as w:
        w.click("下一步", "Continue")
        w.page(w.ui("更新 SteamTools", "Update SteamTools"), w.ui("继续安装", "Install"))
        hold.touch()
        try:
            w.click("继续安装", "Install")
            wait_for_lock(lock, present=True)
            target.write_bytes(b"X" * len(original))
        finally:
            hold.unlink()
        w.paused([target.name])
        assert not lock.exists() and target.read_bytes() == b"X" * len(original)
        w.click("返回", "Back")
        w.conflict([target.name], ost=True)
        target.write_bytes(original)
        w.click("重新检测", "Scan again")
        w.page(w.ui("冲突已解除，请确认更新", "Conflict cleared · Ready to update"), w.ui("继续安装", "Install"))
        marker.unlink()
        before = snapshot(dest)
        w.click("继续安装", "Install")
        labels = w.page(w.ui("暂时无法安装", "Installation paused"), w.ui("返回", "Back"), path=False)
        assert w.ui("目录或文件内容有变化，请返回确认。",
                    "The destination changed. Go back and review it again.") in labels
        assert target.name not in labels
        # 准备失败页的取消直接返回 7, 不再弹出确认框.
        w.click("取消", "Cancel")
        assert w.process.wait(timeout=8) == 7
    assert snapshot(dest) == before
    print("PASS", lang, "late replacement detected, lock released and stale warning cleared")
    exercise_ost_protection(dest, setup, lang)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to enable test assertions")
    for language in ("chinesesimplified", "english"):
        with tempfile.TemporaryDirectory(prefix="wizard-manage 测试-") as folder:
            exercise_management(Path(folder), language)
        with tempfile.TemporaryDirectory(prefix="wizard-fixture-") as folder:
            exercise(Path(folder), language)
