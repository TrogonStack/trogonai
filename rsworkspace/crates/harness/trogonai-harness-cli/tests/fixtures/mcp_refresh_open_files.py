"""Avoid lsof delays inside the fixture's five-second observation."""

import ctypes
import errno
import sys


class ProcFdInfo(ctypes.Structure):
    _fields_ = [("proc_fd", ctypes.c_int32), ("proc_fdtype", ctypes.c_uint32)]


class ProcFileInfo(ctypes.Structure):
    _fields_ = [
        ("fi_openflags", ctypes.c_uint32),
        ("fi_status", ctypes.c_uint32),
        ("fi_offset", ctypes.c_int64),
        ("fi_type", ctypes.c_int32),
        ("fi_guardflags", ctypes.c_uint32),
    ]


class VinfoStat(ctypes.Structure):
    _fields_ = [
        ("vst_dev", ctypes.c_uint32),
        ("vst_mode", ctypes.c_uint16),
        ("vst_nlink", ctypes.c_uint16),
        ("vst_ino", ctypes.c_uint64),
        ("vst_uid", ctypes.c_uint32),
        ("vst_gid", ctypes.c_uint32),
        *[(name, ctypes.c_int64) for name in (
            "vst_atime", "vst_atimensec", "vst_mtime", "vst_mtimensec",
            "vst_ctime", "vst_ctimensec", "vst_birthtime", "vst_birthtimensec",
            "vst_size", "vst_blocks",
        )],
        ("vst_blksize", ctypes.c_int32),
        ("vst_flags", ctypes.c_uint32),
        ("vst_gen", ctypes.c_uint32),
        ("vst_rdev", ctypes.c_uint32),
        ("vst_qspare", ctypes.c_int64 * 2),
    ]


class VnodeInfo(ctypes.Structure):
    _fields_ = [
        ("vi_stat", VinfoStat),
        ("vi_type", ctypes.c_int32),
        ("vi_pad", ctypes.c_int32),
        ("vi_fsid", ctypes.c_int32 * 2),
    ]


class VnodeInfoPath(ctypes.Structure):
    _fields_ = [("vip_vi", VnodeInfo), ("vip_path", ctypes.c_char * 1024)]


class VnodeFdInfoWithPath(ctypes.Structure):
    _fields_ = [("pfi", ProcFileInfo), ("pvip", VnodeInfoPath)]


# sys/proc_info.h defines these flavors and the structures above.
PROC_PIDLISTFDS = 1
PROX_FDTYPE_VNODE = 1
PROC_PIDFDVNODEPATHINFO = 2


def refresh_paths(pid):
    library = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    library.proc_pidinfo.argtypes = [
        ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int,
    ]
    library.proc_pidinfo.restype = ctypes.c_int
    library.proc_pidfdinfo.argtypes = [
        ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_void_p, ctypes.c_int,
    ]
    library.proc_pidfdinfo.restype = ctypes.c_int
    if ctypes.sizeof(VnodeFdInfoWithPath) != 1200:
        raise RuntimeError("unsupported vnode_fdinfowithpath layout")
    if VnodeFdInfoWithPath.pvip.offset + VnodeInfoPath.vip_path.offset != 176:
        raise RuntimeError("unsupported vip_path offset")

    size = ctypes.sizeof(ProcFdInfo)
    needed = library.proc_pidinfo(pid, PROC_PIDLISTFDS, 0, None, 0)
    if needed <= 0:
        raise OSError(ctypes.get_errno(), "cannot size contender fd list")
    capacity = needed // size + 16
    for _ in range(4):
        entries = (ProcFdInfo * capacity)()
        written = library.proc_pidinfo(
            pid, PROC_PIDLISTFDS, 0, entries, ctypes.sizeof(entries)
        )
        if written <= 0:
            raise OSError(ctypes.get_errno(), "cannot read contender fd list")
        if written > ctypes.sizeof(entries) or written % size:
            raise RuntimeError("invalid contender fd list length")
        if written < ctypes.sizeof(entries):
            break
        capacity *= 2
    else:
        raise RuntimeError("contender fd list kept growing")

    for entry in entries[:written // size]:
        if entry.proc_fdtype != PROX_FDTYPE_VNODE:
            continue
        vnode = VnodeFdInfoWithPath()
        ctypes.set_errno(0)
        count = library.proc_pidfdinfo(
            pid, entry.proc_fd, PROC_PIDFDVNODEPATHINFO,
            ctypes.byref(vnode), ctypes.sizeof(vnode),
        )
        if count <= 0:
            code = ctypes.get_errno()
            # Startup can close a descriptor after the list was captured.
            if code in (errno.EBADF, errno.ENOENT):
                continue
            raise OSError(code, "cannot read contender vnode path")
        if count != ctypes.sizeof(vnode):
            raise RuntimeError("incomplete contender vnode path")
        path = bytes(vnode.pvip.vip_path)
        if b"/refresh-" in path and path.endswith(b".lock"):
            yield path


if __name__ == "__main__":
    try:
        for path in refresh_paths(int(sys.argv[1])):
            sys.stdout.buffer.write(path + b"\n")
    except (OSError, RuntimeError, ValueError) as error:
        sys.exit(str(error))
