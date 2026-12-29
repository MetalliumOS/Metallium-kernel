"""A suite's own copy of disk.img with a blank data partition.

The suites of one `make test` share disk.img, and an earlier one may have left a volume on it that this suite cannot open: `qemu-test-encrypted`
leaves an encrypted volume whose machine secret it then deletes, so a later boot of disk.img waits forever for a passphrase. A suite that needs a
fresh /data boots its own copy instead."""
import os, re, shutil



def data_base(path):
    """The data partition's first byte, as the disk's first sector says (tools/mkdisk.py)."""
    with open(path, "rb") as f:
        f.seek(48)
        return int.from_bytes(f.read(8), "little") * 512


def source_of(cmd):
    """The raw drive file of the QEMU command line `cmd` (`make DISK=...` points it somewhere else than disk.img)."""
    m = re.search(r"file=(\S+?),format=raw", cmd)
    return m.group(1) if m else "disk.img"


def blank_copy(path, cmd=None, src="disk.img"):
    """Copy the image the QEMU command line `cmd` boots (else `src`) to `path` and zero its data partition (sparse: truncated away and back)."""
    if cmd is not None:
        src = source_of(cmd)
    shutil.copy(src, path)
    size = os.path.getsize(path)
    with open(path, "r+b") as f:
        f.truncate(data_base(src))
        f.truncate(size)


def on_disk(cmd, path):
    """The QEMU command line `cmd` with its raw drive pointed at `path`."""
    out, n = re.subn(r"file=\S+?,format=raw", f"file={path},format=raw", cmd)
    if n != 1:
        raise SystemExit(f"testdisk: expected one raw drive in the QEMU command line, found {n}")
    return out
