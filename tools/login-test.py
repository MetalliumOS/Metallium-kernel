#!/usr/bin/env python3
"""Logging in at the desktop's own lock screen, end to end under QEMU (`make login-test DESKTOP=<Metallium-window-service>`): the interactive boot, the window service
in the screen task with its login screen (docs/DESKTOP-INTERFACE.md, *Logging in*), and this script typing at it through QMP. No other login screen runs in any of it.

  * first boot on a blank data partition (a machine secret: an encrypted volume, no account): the setup screen; passphrases that differ make nothing; the
    passphrase twice makes the administrator (the account is always `computer`: no name is asked for) and logs them in; the session has its own program manager and the desktop starts; no passphrase is on the disk in the clear
  * second boot on the same disk: the login screen under its cover (the first key sends the cover off and is typed); a wrong passphrase does not log in,
    the right one does
  * a locked volume (a passphrase set under one machine secret, booted under another): its passphrase is asked for first; a wrong one does not open it, the right one
    does, and the setup screen follows
  * a damaged volume (its store zeroed behind the header): it says so, and nothing else happens (no login, nothing formatted over)

Usage: login-test.py '<qemu command line of the usual tests>'."""
import json, os, re, shlex, socket, subprocess, sys, time
import testdisk

cmd = sys.argv[1]
DISK = "build-login.img"
SOCK = "build-login.sock"
RAM_MIB = 256  # (the window service and the session's desktop)
HEADER = 4096  # (metallium_crypt::HEADER_LEN: the volume's header, before its store)
NAME, PASS = "computer", "correct-horse-1"  # (the owner's account: the screens ask for no name)
VOLUME_PHRASE = "hunter2-correct horse"  # (what `opt/metallium/only=11` sets: user/src/vfs.rs)
for n, s in (("1", bytes(range(32))), ("2", bytes(range(32, 64)))):
    open(f"build-login-secret{n}.bin", "wb").write(s)
results = []


def check(what, ok):
    results.append(ok)
    print(f"[login-test] TEST {what}: {'PASS' if ok else 'FAIL'}", flush=True)


class Boot:
    def __init__(self, tag, secret, extra=""):
        self.logname = f"build-login-{tag}.log"
        c = testdisk.on_disk(cmd, DISK)
        c = c.replace("-nographic", f"-display none -serial file:{self.logname} -monitor none -qmp unix:{SOCK},server,nowait")
        c = re.sub(r"-m \d+M", f"-m {RAM_MIB}M", c)
        c = re.sub(r"ram-bytes,string=\d+", f"ram-bytes,string={RAM_MIB * 1048576}", c)
        c += f" -fw_cfg name=opt/metallium/device-secret,file=build-login-secret{secret}.bin {extra}"
        if os.path.exists(SOCK):
            os.remove(SOCK)
        open(self.logname, "w").close()
        self.p = subprocess.Popen(shlex.split(c), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for _ in range(100):
            if os.path.exists(SOCK):
                break
            time.sleep(0.1)
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(SOCK)
        self.f = self.s.makefile("r")
        self.f.readline()
        self.q({"execute": "qmp_capabilities"})

    def q(self, o):
        self.s.sendall((json.dumps(o) + "\n").encode())
        while True:
            m = json.loads(self.f.readline())
            if "return" in m or "error" in m:
                return m

    def log(self):
        return open(self.logname, errors="replace").read()

    def wait(self, text, timeout=240):
        end = time.time() + timeout
        while time.time() < end:
            if text in self.log():
                return True
            time.sleep(0.5)
        return False

    def key(self, qcode, shift=False):
        mods = ["shift"] if shift else []
        ev = lambda k, d: {"type": "key", "data": {"down": d, "key": {"type": "qcode", "data": k}}}
        self.q({"execute": "input-send-event", "arguments": {"events": [ev(m, True) for m in mods] + [ev(qcode, True)]}})
        time.sleep(0.08)
        self.q({"execute": "input-send-event", "arguments": {"events": [ev(qcode, False)] + [ev(m, False) for m in reversed(mods)]}})
        time.sleep(0.08)

    def line(self, text):
        for c in text:
            self.key({" ": "spc", "-": "minus"}.get(c, c.lower()), shift=c.isupper())
        self.key("ret")

    def shot(self, name):
        path = os.path.abspath(f"build-login-{name}.ppm")
        self.q({"execute": "screendump", "arguments": {"filename": path}})
        time.sleep(1)
        try:
            from PIL import Image
            Image.open(path).save(f"build-login-{name}.png")
            os.remove(path)
        except Exception:
            pass

    def stop(self):
        self.p.kill()
        self.p.wait()

    def no_other_login(self):
        """No other login screen ran: the screen task's plain prompt (an image without a desktop) did not."""
        return "[login] the data volume is locked: asking" not in self.log()


def conductor_boot(tag, secret):
    """A boot in the conductor's volume test mode (`only=11`): it makes the volume (or opens it), writes a file and sets the volume's passphrase."""
    b = Boot(tag, secret, "-fw_cfg name=opt/metallium/only,string=11")
    ok = b.wait("[vol] done", 300) and "set passphrase: 0" in b.log()
    time.sleep(2)  # (the last writes reach the disk)
    b.stop()
    return ok


INTERACTIVE = "-fw_cfg name=opt/metallium/interactive,string=1"

# ---- first boot: no account
testdisk.blank_copy(DISK, cmd)
b = Boot("first", "1", INTERACTIVE)
check("a blank machine starts at the window service's setup screen", b.wait("[window-service] the setup screen is up"))
time.sleep(3)
b.shot("1-setup")
b.line(PASS)
b.line("something-else")
time.sleep(3)
check("passphrases that differ make no account", f"account {NAME} created" not in b.log())
# (the passphrase is the field typed in: both again)
b.line(PASS)
b.line(PASS)
check("the passphrase twice makes the administrator", b.wait(f"[sessiond] account {NAME} created (uid 1, the administrator)", 60))
check("and log them in", b.wait("[window-service] logged in at the login screen", 60))
check("the screen task learns whose session has the screen", b.wait("session 1 has the screen", 60))
check("the session has its own program manager", b.wait("[progmgr] starting", 120))
check("the session's desktop starts on the same screen", b.wait("[window-service] the session's desktop starts", 120))
time.sleep(5)
b.shot("2-desktop")
check("no other login screen ran", b.no_other_login())
b.stop()
disk = open(DISK, "rb").read()
check("no passphrase is on the disk in the clear", PASS.encode() not in disk)

# ---- second boot: the same disk, the account exists
b = Boot("second", "1", INTERACTIVE)
check("with an account it starts at the login screen", b.wait("[window-service] the login screen is up"))
time.sleep(3)
b.shot("3-login")
# (the cover is up: the first key sends it off, and is typed)
b.line("not-the-passphrase")
time.sleep(6)
check("a wrong passphrase does not log in", "logged in at the login screen" not in b.log())
b.shot("4-wrong")
b.shot("4b-after-wrong")
b.line(PASS)
check("the right one does", b.wait("[window-service] logged in at the login screen", 60) and b.wait(f"[sessiond] {NAME} logged in", 30))
check("no other login screen ran", b.no_other_login())
b.stop()

# ---- a locked volume: its passphrase set under secret 1, the machine now has secret 2
testdisk.blank_copy(DISK, cmd)
check("the conductor makes a volume and gives it a passphrase", conductor_boot("vol", "1"))
b = Boot("locked", "2", INTERACTIVE)
check("a locked volume's passphrase is asked for first", b.wait("[window-service] the data volume is locked"))
time.sleep(3)
b.shot("5-locked")
b.line("not-it")
time.sleep(5)
check("a wrong one does not open it", "the data volume is open" not in b.log())
b.line(VOLUME_PHRASE)
check("the right one does", b.wait("[window-service] the data volume is open", 60))
check("then the setup screen (the volume has no account)", b.wait("[window-service] the setup screen is up", 120))
check("no other login screen ran", b.no_other_login())
b.stop()

# ---- a damaged volume: made under secret 1, its store zeroed behind the header (the key opens it; nothing mounts)
testdisk.blank_copy(DISK, cmd)
check("the conductor makes a volume", conductor_boot("vol2", "1"))
size = os.path.getsize(DISK)
LFS_BASE = testdisk.data_base(DISK)
with open(DISK, "r+b") as f:
    f.seek(LFS_BASE + HEADER)
    f.write(bytes(size - LFS_BASE - HEADER))
b = Boot("damaged", "1", INTERACTIVE)
check("a damaged volume is said to be", b.wait("[window-service] the data volume is damaged"))
time.sleep(3)
b.line("anything")
time.sleep(4)
b.shot("6-damaged")
log = b.log()
after = log.split("the data volume is damaged", 1)[-1]
check("and nothing else happens (no login screen, no other prompt)", "screen is up" not in after and b.no_other_login())
check("nothing was formatted over", "made an encrypted volume" not in log)
b.stop()

for n in ("1", "2"):
    os.remove(f"build-login-secret{n}.bin")
ok = bool(results) and all(results)
print("== LOGIN: ALL PASS ==" if ok else "== LOGIN: FAILED ==")
sys.exit(0 if ok else 1)
