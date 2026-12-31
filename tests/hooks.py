#!/usr/bin/env python3
"""Drive a running Cinevale through its test hooks (a build with `--features test-hooks`).

    from hooks import Hooks
    app = Hooks("/path/to/scratch/home")      # waits for the app's hooks.json
    app.call("click", "header-settings")
    app.call("wait", "page==settings", "5s")
    app.call("screenshot", "/abs/path/shot.png")
    app.quit()

Or from a shell:  python3 tests/hooks.py <home> <command> [args...]   (prints the answer as JSON)

Each call returns the answer's value, or raises HookError with the app's message.
"""

import json
import os
import socket
import sys
import time


class HookError(Exception):
    """The app answered with an error."""


class Hooks:
    def __init__(self, home, wait=30.0):
        deadline = time.monotonic() + wait
        while True:
            try:
                self._connect(home)
                return
            except (OSError, ValueError, HookError) as e:
                # Not ready yet, or a file left by a crash: try again until the deadline.
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"the app's hooks aren't ready: {e}") from e
                time.sleep(0.025)

    def _connect(self, home):
        with open(os.path.join(home, "hooks.json"), encoding="utf-8") as f:
            info = json.load(f)
        self.info = info
        self._sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        # Longer than the longest wait (300 s), so a wait's answer always arrives.
        self._sock.settimeout(330)
        self._sock.connect(info["socket"])
        self._file = self._sock.makefile("rwb")
        self._file.write(info["token"].encode() + b"\n")
        self.call("ping")

    def call(self, cmd, *args):
        line = json.dumps({"cmd": cmd, "args": [str(a) for a in args]}).encode() + b"\n"
        self._file.write(line)
        self._file.flush()
        answer = self._file.readline()
        if not answer:
            raise ConnectionError("the app closed the connection")
        answer = json.loads(answer)
        if "error" in answer:
            raise HookError(answer["error"])
        return answer["ok"]

    def quit(self):
        """Asks the app to quit. The answer may not arrive before it does."""
        try:
            return self.call("quit")
        except (ConnectionError, OSError):
            return "quitting"


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    try:
        print(json.dumps(Hooks(sys.argv[1]).call(sys.argv[2], *sys.argv[3:]), indent=2))
    except HookError as e:
        sys.exit(f"error: {e}")
