"""PTY smoke tests for screen updates, keyboard cancellation and restoration."""
import fcntl
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import termios
import time
import unittest

PENGUIN = Path(__file__).resolve().parents[1] / "target/debug/penguin"
ESC = bytes([27])


def demo(rows, columns, cancel=False):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
    initial = termios.tcgetattr(slave)
    process = subprocess.Popen([str(PENGUIN), "demo"], stdin=slave, stdout=slave, stderr=slave)
    data = bytearray()
    until = time.monotonic() + 25
    sent = False
    try:
        while time.monotonic() < until:
            if select.select([master], [], [], 0.1)[0]:
                try:
                    data.extend(os.read(master, 65536))
                except OSError:
                    break
            if cancel and not sent and b"live status" in data:
                os.write(master, b"q")
                sent = True
            if process.poll() is not None:
                # One last read captures the alternate-screen restoration and summary.
                while select.select([master], [], [], 0)[0]:
                    data.extend(os.read(master, 65536))
                break
        process.wait(timeout=3)
        restored = termios.tcgetattr(slave) == initial
        return process.returncode, bytes(data), restored
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)
        os.close(slave)


class TerminalTests(unittest.TestCase):
    def test_animated_demo_restores_terminal(self):
        status, data, restored = demo(32, 130)
        self.assertEqual(status, 0)
        self.assertIn(ESC + b"[?1049h", data)
        self.assertIn(ESC + b"[?1049l", data)
        self.assertIn(b"live status", data)
        self.assertIn(b"build-image", data)
        self.assertIn(b"sandbox-west", data)
        self.assertTrue(restored)

    def test_keyboard_cancel_restores_terminal(self):
        status, data, restored = demo(24, 100, cancel=True)
        self.assertEqual(status, 1)
        self.assertIn(ESC + b"[?1049l", data)
        self.assertTrue(restored)

    def test_small_terminal_does_not_panic(self):
        status, data, restored = demo(10, 30)
        self.assertEqual(status, 0)
        self.assertNotIn(b"panicked", data)
        self.assertTrue(restored)


if __name__ == "__main__":
    unittest.main(verbosity=2)
