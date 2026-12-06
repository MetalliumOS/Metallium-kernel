#!/usr/bin/env python3
"""Touch test under QEMU (`make touch-test`): a virtio multitouch device replaces the tablet; this script touches through QMP (`mtt` events) and checks that the input driver
turned each change into a TOUCH word that reached a client waiting in INPUT_WAIT (`opt/metallium/only=10`: the client prints `[wait] touch <id> <phase> <x> <y> pressure <p>`).
Usage: touch-test.py '<qemu command line>' (it must not already have a -qmp option)."""
import json, os, re, shlex, socket, subprocess, sys, time

SOCK, LOG = "build-touch.sock", "build-touch.log"


def wait_for(text, timeout):
    end = time.time() + timeout
    while time.time() < end:
        if text in open(LOG, errors="replace").read():
            return True
        time.sleep(0.3)
    return False


def main():
    cmd = shlex.split(sys.argv[1]) + ["-qmp", f"unix:{SOCK},server,nowait"]
    if os.path.exists(SOCK):
        os.remove(SOCK)
    qemu = subprocess.Popen(cmd, stdout=open(LOG, "w"), stderr=subprocess.STDOUT)
    try:
        sys.exit(run())
    finally:
        qemu.kill()
        qemu.wait()


def run():
    if not wait_for("[wait] nothing after", 120):
        print("== TOUCH: FAILED (the client never started waiting for input) ==")
        print(open(LOG, errors="replace").read()[-1500:])
        return 1
    s = socket.socket(socket.AF_UNIX)
    s.connect(SOCK)
    f = s.makefile("r")
    f.readline()

    def qmp(obj):
        s.sendall((json.dumps(obj) + "\n").encode())
        while True:
            m = json.loads(f.readline())
            if "return" in m or "error" in m:
                return m

    qmp({"execute": "qmp_capabilities"})

    def mtt(kind, slot, tid=None, x=None, y=None):
        """One frame: a begin/end/update of one finger, with its position."""
        # (the position events carry no slot: the begin / update / end event first selects the finger, as QEMU's own windows send it)
        ev = [{"type": "mtt", "data": {"type": kind, "slot": slot, "tracking-id": tid, "axis": "x", "value": x or 0}}]
        for axis, v in (("x", x), ("y", y)):
            if v is not None:
                ev.append({"type": "mtt", "data": {"type": "data", "slot": slot, "tracking-id": tid, "axis": axis, "value": v}})
        r = qmp({"execute": "input-send-event", "arguments": {"events": ev}})
        if "error" in r:
            raise RuntimeError(r)
        time.sleep(0.4)

    time.sleep(1.0)
    mtt("begin", 0, 100, 16384, 8192)  # finger 1 down
    mtt("update", 0, 100, 20000, 9000)  # moves
    mtt("begin", 1, 101, 5000, 30000)  # finger 2 down (two at once)
    mtt("update", 0, 100, 22000, 9500)
    mtt("end", 0, -1)  # finger 1 up (an end carries tracking id -1, as the Linux protocol and QEMU's own windows have it)
    mtt("update", 1, 101, 6000, 30500)
    mtt("end", 1, -1)  # finger 2 up
    time.sleep(1.0)
    out = open(LOG, errors="replace").read()
    seen = [(int(a), b, int(c), int(d)) for a, b, c, d in re.findall(r"\[wait\] touch (\d+) (\w+) (\d+) (\d+) pressure", out)]
    print("[touch-test] events seen:", seen)
    checks = [
        ("finger 1 goes down where it touched (id 1)", (1, "down", 16384, 8192) in seen or (1, "down", 16383, 8191) in seen),
        ("finger 1 moves (id 1)", any(e[0] == 1 and e[1] == "move" and e[2] in (20000, 22000) for e in seen)),
        ("finger 2 goes down as a second contact (id 2) while finger 1 is down", any(e[0] == 2 and e[1] == "down" for e in seen)),
        ("finger 2 moves independently", any(e[0] == 2 and e[1] == "move" for e in seen)),
        ("finger 1 lifts and so does finger 2, each once", [e[0] for e in seen if e[1] == "up"] == [1, 2]),
        ("each finger's events are in order (down before moves before up)", all(
            [e[1] for e in seen if e[0] == i][:1] == ["down"] and [e[1] for e in seen if e[0] == i][-1:] == ["up"] for i in (1, 2))),
        ("the touch device is not taken for a pointer: no pointer words arrived", "pointer at" not in out),
    ]
    ok = True
    for what, good in checks:
        print(f"[touch-test] TEST {what}: {'PASS' if good else 'FAIL'}")
        ok &= good
    if "PANIC" in out:
        print("[touch-test] the kernel panicked")
        ok = False
    print("== TOUCH: ALL PASS ==" if ok else "== TOUCH: FAILED ==")
    return 0 if ok else 1


main()
