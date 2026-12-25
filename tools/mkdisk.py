#!/usr/bin/env python3
"""Create the 14 MiB raw test disk.

  sector 0            magic string
  sectors 100..107    scratch (raw block-driver test writes here)
  sectors 1024..17407 system partition: read-only EROFS image (8 MiB)
  sectors 17408..28671 data partition: log-structured store (formatted by its server)
(Layout 5: the system partition grew from 6 to 8 MiB (the phone's image was full: TLS, the camera, the Net test app), the disk from 12 to 14 MiB. On the phone the system partition is the boot image's RAM disk and the data partition is on the flash, addressed from LFS_BASE on, so moving the line changes nothing in the user's data there. Layout 4: the system partition grew from 4 to 6 MiB for the JavaScript engine (Kataan, about 1.3 MB compressed), and the disk from 10 to 12 MiB so the data
partition kept its size. Layout 3: the system partition grew from 2 to 4 MiB when TLS and the root certificates outgrew it, and the disk from 8 to 10 MiB so the
data partition kept its size. Layout 2 had grown it from 1.5 to 2 MiB. Byte 40 of sector 0 says "layout=5"; an older disk is not kept.)
"""
import os
import sys

sys.path.insert(0, os.path.dirname(__file__))
import mkerofs

ROFS_BASE, ROFS_SECTORS = 1024, 16384
DATA_BASE = 17408  # the data partition starts right after the system partition
LAYOUT = b"layout=5"
# The data partition is the rest of the disk, and the guest uses all of it (the storage server asks the block driver how big the disk is). The test
# disks keep the small default (5.5 MiB: the cleaner test of the QEMU suite writes far past the end of it); a disk for real use asks for more, and the
# file is sparse, so 32 GiB costs nothing until it is written: DATA_MIB=32768 python3 tools/mkdisk.py disk.img
DATA_MIB = float(os.environ.get("DATA_MIB", "5.5"))
DATA_SECTORS = int(DATA_MIB * 2048) // 8 * 8
assert DATA_SECTORS >= 4096, "the data partition must be at least 2 MiB"
SECTORS = DATA_BASE + DATA_SECTORS

d = bytearray(DATA_BASE * 512)  # (everything before the data partition; the data partition itself is left to the guest to format)
d[0:64] = b"METAL-OS-DISK v1 sector 0".ljust(64, b".")
d[40:40 + len(LAYOUT)] = LAYOUT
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
assert len(img) <= ROFS_SECTORS * 512, "system image too large for its partition"
d[ROFS_BASE * 512:ROFS_BASE * 512 + len(img)] = img
if len(sys.argv) > 2:
    open(sys.argv[2], "wb").write(img)  # standalone copy for `make erofs-check`
# An interactive run keeps what is on the data partition (the saved colours and settings, installed programs) from the last run: KEEP_DATA=1.
out = sys.argv[1]
if os.environ.get("KEEP_DATA") == "1" and os.path.exists(out) and os.path.getsize(out) == SECTORS * 512:
    with open(out, "rb") as f:
        old_head = f.read(64)
    if old_head[40:40 + len(LAYOUT)] == LAYOUT:
        with open(out, "r+b") as f:  # (only what is before the data partition is rewritten)
            f.write(d)
        print("kept the data partition of the existing disk", file=sys.stderr)
        sys.exit(0)
    print("the existing disk has an older layout: its data partition is not kept", file=sys.stderr)
with open(out, "wb") as f:
    f.write(d)
    f.truncate(SECTORS * 512)  # a sparse file: the data partition reads as zeros
