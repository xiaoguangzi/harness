#!/usr/bin/env python3
"""Report macOS process resource usage via proc_pid_rusage(RUSAGE_INFO_V4).

Usage: macos_rusage.py PID [PID ...]
Output: one JSON object per line, or {"pid": N, "error": "..."} when the
process has exited or does not exist.

Fields are the raw kernel counters (no interpretation):
  user_ns, system_ns          CPU time in nanoseconds
  disk_read_bytes             ri_diskio_bytesread
  disk_written_bytes          ri_diskio_byteswritten (process logical bytes)
  logical_writes              ri_logical_writes
  phys_footprint              current physical footprint in bytes
  lifetime_max_phys_footprint peak physical footprint observed by the kernel
  resident_bytes              resident set size in bytes
  pageins                     page faults
"""
import ctypes
import json
import sys


class MachTimebaseInfo(ctypes.Structure):
    _fields_ = [
        ("numer", ctypes.c_uint32),
        ("denom", ctypes.c_uint32),
    ]


class RusageInfoV4(ctypes.Structure):
    _fields_ = [
        ("ri_uuid", ctypes.c_ubyte * 16),
        ("ri_user_time", ctypes.c_uint64),
        ("ri_system_time", ctypes.c_uint64),
        ("ri_pkg_idle_wkups", ctypes.c_uint64),
        ("ri_interrupt_wkups", ctypes.c_uint64),
        ("ri_pageins", ctypes.c_uint64),
        ("ri_wired_size", ctypes.c_uint64),
        ("ri_resident_size", ctypes.c_uint64),
        ("ri_phys_footprint", ctypes.c_uint64),
        ("ri_proc_start_abstime", ctypes.c_uint64),
        ("ri_proc_exit_abstime", ctypes.c_uint64),
        ("ri_child_user_time", ctypes.c_uint64),
        ("ri_child_system_time", ctypes.c_uint64),
        ("ri_child_pkg_idle_wkups", ctypes.c_uint64),
        ("ri_child_interrupt_wkups", ctypes.c_uint64),
        ("ri_child_pageins", ctypes.c_uint64),
        ("ri_child_elapsed_abstime", ctypes.c_uint64),
        ("ri_diskio_bytesread", ctypes.c_uint64),
        ("ri_diskio_byteswritten", ctypes.c_uint64),
        ("ri_cpu_time_qos_default", ctypes.c_uint64),
        ("ri_cpu_time_qos_maintenance", ctypes.c_uint64),
        ("ri_cpu_time_qos_background", ctypes.c_uint64),
        ("ri_cpu_time_qos_utility", ctypes.c_uint64),
        ("ri_cpu_time_qos_legacy", ctypes.c_uint64),
        ("ri_cpu_time_qos_user_initiated", ctypes.c_uint64),
        ("ri_cpu_time_qos_user_interactive", ctypes.c_uint64),
        ("ri_billed_system_time", ctypes.c_uint64),
        ("ri_serviced_system_time", ctypes.c_uint64),
        ("ri_logical_writes", ctypes.c_uint64),
        ("ri_lifetime_max_phys_footprint", ctypes.c_uint64),
        ("ri_instructions", ctypes.c_uint64),
        ("ri_cycles", ctypes.c_uint64),
        ("ri_billed_energy", ctypes.c_uint64),
        ("ri_serviced_energy", ctypes.c_uint64),
        ("ri_interval_max_phys_footprint", ctypes.c_uint64),
        ("ri_runnable_time", ctypes.c_uint64),
    ]


RUSAGE_INFO_V4 = 4


def main(argv):
    if sys.platform != "darwin":
        print(json.dumps({"error": "proc_pid_rusage is macOS only"}))
        return 1
    lib = ctypes.CDLL("/usr/lib/libSystem.B.dylib")
    lib.proc_pid_rusage.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
    lib.proc_pid_rusage.restype = ctypes.c_int
    # On Apple silicon proc_pid_rusage CPU times are mach absolute ticks
    # (commonly 24 MHz), not nanoseconds; convert with the kernel timebase.
    timebase = MachTimebaseInfo()
    if lib.mach_timebase_info(ctypes.byref(timebase)) != 0 or timebase.denom == 0:
        timebase.numer, timebase.denom = 1, 1

    def to_ns(ticks):
        # Keep integer precision: ticks * numer / denom.
        return (ticks * timebase.numer) // timebase.denom

    for raw in argv:
        try:
            pid = int(raw)
        except ValueError:
            continue
        buf = RusageInfoV4()
        rc = lib.proc_pid_rusage(pid, RUSAGE_INFO_V4, ctypes.byref(buf))
        if rc != 0:
            err = ctypes.get_errno()
            print(json.dumps({"pid": pid, "error": f"proc_pid_rusage failed: errno {err}"}))
            continue
        user_ns = to_ns(buf.ri_user_time)
        system_ns = to_ns(buf.ri_system_time)
        print(json.dumps({
            "pid": pid,
            "user_ns": user_ns,
            "system_ns": system_ns,
            "cpu_ns": user_ns + system_ns,
            "disk_read_bytes": buf.ri_diskio_bytesread,
            "disk_written_bytes": buf.ri_diskio_byteswritten,
            "logical_writes": buf.ri_logical_writes,
            "phys_footprint": buf.ri_phys_footprint,
            "lifetime_max_phys_footprint": buf.ri_lifetime_max_phys_footprint,
            "resident_bytes": buf.ri_resident_size,
            "pageins": buf.ri_pageins,
        }))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
