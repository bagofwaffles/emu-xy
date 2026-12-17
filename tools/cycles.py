#!/usr/bin/env python3
"""cycles.py CMD...: run CMD, then print its retired instructions and CPU cycles (macOS).

The counts come from proc_pid_rusage (RUSAGE_INFO_V4) on the exited child before it is reaped,
so they work inside the sandbox where `/usr/bin/time -l` cannot read sysctl. Cycles are much
less sensitive to host load than wall time: use them to compare the speed of two builds.
Prints one line to stderr: `cycles: instructions N cycles M wall S` and exits with CMD's status.
"""
import ctypes, os, subprocess, sys, time

t = time.time()
p = subprocess.Popen(sys.argv[1:])
os.waitid(os.P_PID, p.pid, os.WEXITED | os.WNOWAIT)
buf = (ctypes.c_uint64 * 64)()
r = ctypes.CDLL("/usr/lib/libproc.dylib").proc_pid_rusage(p.pid, 4, buf)
rc = p.wait()
# rusage_info_v4: ri_instructions and ri_cycles are the 32nd and 33rd 64-bit words.
print(f"cycles: instructions {buf[31] if r == 0 else -1} cycles {buf[32] if r == 0 else -1} "
      f"wall {time.time() - t:.2f}", file=sys.stderr)
sys.exit(rc)
