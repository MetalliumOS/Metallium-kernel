"""A suite's own copy of disk.img with a blank data partition.

The suites of one `make test` share disk.img, and an earlier one may have left a volume on it that this suite cannot open: `qemu-test-encrypted`
leaves an encrypted volume whose machine secret it then deletes, so a later boot of disk.img waits forever for a passphrase. A suite that needs a
fresh /data boots its own copy instead."""
import os, re, shutil

DATA_BASE = 13312 * 512  # (the data partition's first byte: user/src/storage.rs, tools/mkdisk.py)


def blank_copy(path, src="disk.img"):
    """Copy `src` to `path` and zero its data partition (sparse: truncated away and back)."""
    shutil.copy(src, path)
    size = os.path.getsize(path)
    with open(path, "r+b") as f:
        f.truncate(DATA_BASE)
        f.truncate(size)


def on_disk(cmd, path):
    """The QEMU command line `cmd` with its raw drive pointed at `path`."""
    out, n = re.subn(r"file=\S+?,format=raw", f"file={path},format=raw", cmd)
    if n != 1:
        raise SystemExit(f"testdisk: expected one raw drive in the QEMU command line, found {n}")
    return out
