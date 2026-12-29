#!/usr/bin/env python3
"""Create the raw test disk (14 MiB while the system image fits in 8).

  sector 0            magic string; byte 40 "layout=5"; byte 48 the data partition's first sector (u64, little endian)
  sectors 100..107    scratch (raw block-driver test writes here)
  sectors 1024..      system partition: read-only EROFS image, as big as it needs (whole MiB, at least 8)
  then                data partition: log-structured store (formatted by its server)

The system partition has no fixed size: it is measured here and the data partition starts right after it; the storage server (user/src/storage.rs) and the board's block driver
read where from sector 0. On the phone the system partition is the boot image's RAM disk (the only limit there is the size of the boot partition, which the board's build checks)
and the data partition is on the flash, addressed from its own start, so moving the line changes nothing in the user's data.
SYSTEM_MIB raises the minimum (to test a layout other than the usual one).
"""
import os
import sys

sys.path.insert(0, os.path.dirname(__file__))
import mkerofs

ROFS_BASE = 1024
ROFS_MIN_SECTORS = int(os.environ.get("SYSTEM_MIB", "8")) * 2048  # (8 MiB or more: an older disk's data partition starts at sector 17408)
LAYOUT = b"layout=5"
# The data partition is the rest of the disk, and the guest uses all of it (the storage server asks the block driver how big the disk is). The test
# disks keep the small default (5.5 MiB: the cleaner test of the QEMU suite writes far past the end of it); a disk for real use asks for more, and the
# file is sparse, so 32 GiB costs nothing until it is written: DATA_MIB=32768 python3 tools/mkdisk.py disk.img
DATA_MIB = float(os.environ.get("DATA_MIB", "5.5"))
DATA_SECTORS = int(DATA_MIB * 2048) // 8 * 8
assert DATA_SECTORS >= 4096, "the data partition must be at least 2 MiB"

import shutil
import subprocess
import tempfile

tree = mkerofs.system_tree()
if shutil.which("mkfs.erofs"):
    # the reference tool, with fixed timestamps so the image is reproducible.
    # EROFS_OPTS selects the compression (default: ZSTD with 16 KiB big physical clusters).
    import shlex
    opts = shlex.split(os.environ.get("EROFS_OPTS", "-zzstd,level=19 -C16384"))
    with tempfile.TemporaryDirectory() as tmp:
        mkerofs.write_tree(tree, tmp + "/root")
        subprocess.run(["mkfs.erofs", *opts, "-T0", "-U", "00000000-0000-0000-0000-000000000000",
                        tmp + "/img.erofs", tmp + "/root"], check=True, capture_output=True)
        img = open(tmp + "/img.erofs", "rb").read()
    print(f"system image: mkfs.erofs {' '.join(opts)}, {len(img)} bytes", file=sys.stderr)
else:
    img = mkerofs.build(tree)
    print(f"system image: built-in uncompressed builder, {len(img)} bytes (mkfs.erofs not found)", file=sys.stderr)
assert ROFS_MIN_SECTORS >= 16384, "SYSTEM_MIB is at least 8"
ROFS_SECTORS = max(ROFS_MIN_SECTORS, (len(img) + 0xFFFFF) // 0x100000 * 2048)
DATA_BASE = ROFS_BASE + ROFS_SECTORS  # the data partition starts right after the system partition
SECTORS = DATA_BASE + DATA_SECTORS
print(f"system partition: {ROFS_SECTORS // 2048} MiB, data partition from sector {DATA_BASE}", file=sys.stderr)
d = bytearray(DATA_BASE * 512)  # (everything before the data partition; the data partition itself is left to the guest to format)
d[0:64] = b"METAL-OS-DISK v1 sector 0".ljust(64, b".")
d[40:40 + len(LAYOUT)] = LAYOUT
d[48:56] = DATA_BASE.to_bytes(8, "little")
d[ROFS_BASE * 512:ROFS_BASE * 512 + len(img)] = img
if len(sys.argv) > 2:
    open(sys.argv[2], "wb").write(img)  # standalone copy for `make erofs-check`
# An interactive run keeps what is on the data partition (the saved colours and settings, installed programs) from the last run: KEEP_DATA=1.
out = sys.argv[1]
if os.environ.get("KEEP_DATA") == "1" and os.path.exists(out):
    with open(out, "rb") as f:
        old_head = f.read(64)
    # (a disk from before byte 48 was written has padding there: its data partition started at 17408)
    old_base = int.from_bytes(old_head[48:56], "little")
    if not 17408 <= old_base < 1 << 32:
        old_base = 17408
    if old_head[40:40 + len(LAYOUT)] == LAYOUT and os.path.getsize(out) == (old_base + DATA_SECTORS) * 512:
        if old_base == DATA_BASE:
            with open(out, "r+b") as f:  # (only what is before the data partition is rewritten)
                f.write(d)
        else:  # the system partition changed size: the data moves with the line (zeros stay holes)
            new = out + ".new"
            with open(out, "rb") as f, open(new, "wb") as g:
                g.write(d)
                f.seek(old_base * 512)
                while chunk := f.read(1 << 20):
                    if chunk.count(0) == len(chunk):
                        g.seek(len(chunk), 1)
                    else:
                        g.write(chunk)
                g.truncate(SECTORS * 512)
            os.replace(new, out)
        print("kept the data partition of the existing disk", file=sys.stderr)
        sys.exit(0)
    print("the existing disk has another layout or size: its data partition is not kept", file=sys.stderr)
with open(out, "wb") as f:
    f.write(d)
    f.truncate(SECTORS * 512)  # a sparse file: the data partition reads as zeros
