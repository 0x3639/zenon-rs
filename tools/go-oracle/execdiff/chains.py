"""Runs the chains of batch.py, mutate.py and selftest.py and leaves no process behind."""
import contextlib
import os
import signal
import subprocess
import sys
import tempfile
import threading
import traceback
from concurrent.futures import ThreadPoolExecutor

GRACE = 10  # seconds a command has to end by itself after SIGTERM


class Stopped(Exception):
    """A signal ended the script."""


class Chains:
    """Runs commands in parallel, each in a process group of its own. When the block is left, be it by
    a signal, all of them have ended."""

    def __init__(self, jobs):
        self.pool = ThreadPoolExecutor(jobs)
        self.lock = threading.Lock()
        self.running = set()
        self.closed = False
        self.before = {}  # what the signals did outside the block
        self.stopped_by = None  # name of the signal that came

    def __enter__(self):
        for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            if signal.getsignal(number) is not signal.SIG_IGN:
                self.before[number] = signal.signal(number, self.stop)
        return self

    def stop(self, number, frame):
        if self.stopped_by:
            return  # nothing may interrupt the clean-up
        self.stopped_by = signal.Signals(number).name
        while frame:
            if frame.f_code is Chains.__exit__.__code__:
                return  # it cleans up already, and exits when it has finished
            frame = frame.f_back
        raise Stopped

    def __exit__(self, kind, error, trace):
        with self.lock:
            self.closed = True
            running = list(self.running)
        for process in running:
            self.end(process)
        self.pool.shutdown(cancel_futures=True)
        if not self.stopped_by:
            for number, action in self.before.items():
                signal.signal(number, action)
        if self.stopped_by:
            if kind not in (None, Stopped):
                traceback.print_exception(kind, error, trace)
            print(f"stopped by {self.stopped_by}")
            sys.exit(2)

    def map(self, function, items):
        return self.pool.map(function, items)

    def run(self, command, timeout=None, meanwhile=None, **options):
        """Returns the exit code, stdout and stderr of command. The exit code is None if it did not end
        within timeout seconds. meanwhile(process) is called while it runs. It is for the workers of the
        pool: a signal interrupts the main thread, which would lose the process and leave it behind."""
        if threading.current_thread() is threading.main_thread():
            raise RuntimeError("Chains.run needs a worker of the pool")
        # Files and no pipes: a process that a command leaves behind would keep a pipe open.
        with tempfile.TemporaryFile("w+") as out, tempfile.TemporaryFile("w+") as err:
            with self.lock:
                if self.closed:
                    raise Stopped
                process = subprocess.Popen(command, stdout=out, stderr=err, start_new_session=True, **options)
                self.running.add(process)
            try:
                if meanwhile:
                    meanwhile(process)
                code = process.wait(timeout)
            except subprocess.TimeoutExpired:
                self.end(process)
                code = None
            finally:
                with self.lock:
                    self.running.discard(process)
            out.seek(0)
            err.seek(0)
            return code, out.read(), err.read()

    @staticmethod
    def end(process):
        """Ends the process group. The driver has its Rust node in another one and stops it on SIGTERM;
        SIGKILL is for a driver that does not even do that."""
        for number in (signal.SIGTERM, signal.SIGKILL):
            with contextlib.suppress(ProcessLookupError, PermissionError):  # it has just ended
                os.killpg(process.pid, number)
            with contextlib.suppress(subprocess.TimeoutExpired):
                process.wait(GRACE)
                return
