#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Run a command under an overall deadline: wait-deadline.py SECONDS COMMAND [ARG...].

wait-for-pr-stable.sh re-executes itself through this supervisor so the deadline covers
setup, sleeps and in-flight `gh` processes, not only loop iterations. The command runs in
its own process group; expiry or termination kills the whole group, so a held request or
a descendant keeping an output pipe open can't outlive the deadline.
"""

import math
import os
import signal
import subprocess
import sys


def main(argv):
    try:
        seconds = float(argv[0])
    except (IndexError, ValueError):
        seconds = math.nan
    if not math.isfinite(seconds) or seconds <= 0 or len(argv) < 2:
        print("max-wait-seconds must be a positive number", file=sys.stderr)
        return 1
    # The child gets its own session, so a termination that arrives before the handlers are
    # installed would leave its group running. Hold SIGTERM/SIGINT until they are; the child
    # unblocks them for itself before exec.
    managed = {signal.SIGTERM, signal.SIGINT}
    signal.pthread_sigmask(signal.SIG_BLOCK, managed)
    try:
        child = subprocess.Popen(
            argv[1:],
            start_new_session=True,
            preexec_fn=lambda: signal.pthread_sigmask(signal.SIG_UNBLOCK, managed),
        )

        def kill_group():
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()

        def stop(signum, _frame):
            kill_group()
            sys.exit(128 + signum)

        signal.signal(signal.SIGTERM, stop)
        signal.signal(signal.SIGINT, stop)
    finally:
        signal.pthread_sigmask(signal.SIG_UNBLOCK, managed)
    try:
        return child.wait(timeout=seconds)
    except subprocess.TimeoutExpired:
        kill_group()
        # In protocol mode stdout carries only progress lines; the result goes to stderr.
        stream = sys.stderr if os.environ.get("HARNX_TOOL_PROTOCOL") == "jsonl" else sys.stdout
        print("PR_PENDING\nreason=max_wait_exceeded\nstate=pending", file=stream, flush=True)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
