"""Unit tests for cordial-mcp.py."""
import importlib.util
import os
import pathlib
import socket
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("cordial_mcp", pathlib.Path(__file__).with_name("cordial-mcp.py"))
mcp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mcp)


LLDB_STUCK = """* thread #1, name = 'Main', stop reason = signal SIGSTOP
  * frame #0: 0x00007f libc.so.6`__syscall_cancel_arch_end
  thread #2, name = 'pool'
    frame #0: 0x00007f libc.so.6`__syscall_cancel_arch_end
  thread #3, name = 'audio'
    frame #0: 0x00007f libc.so.6`__syscall_cancel_arch_end
"""
GDB_WALKED = """Thread 2 (Thread 0x7f (LWP 12) "pool"):
#0  0x00007f in __syscall_cancel_arch () from /usr/lib/libc.so.6
#1  0x00007f in start_thread () from /usr/lib/libc.so.6

Thread 1 (Thread 0x7f (LWP 11) "Main"):
#0  0x00007f in epoll_wait () from /usr/lib/libc.so.6
#1  0x000055 in main ()
"""


class Backtrace(unittest.TestCase):
    def test_one_frame_in_each_of_three_threads_is_not_a_walk(self):
        self.assertEqual(mcp.stuck_threads(LLDB_STUCK), 3)
        self.assertEqual(mcp.stuck_threads(GDB_WALKED), 0)
        self.assertGreater(mcp.stuck_threads("ptrace: Operation not permitted."), 3)


class Text(unittest.TestCase):
    def test_a_second_line_is_refused_and_not_sent_as_a_command(self):
        class Client:
            def send(self, line):
                raise AssertionError(f"sent {line!r}")

        with self.assertRaises(RuntimeError):
            mcp.tool_text(Client(), {"text": "hello\nclick 1 1 1"})


class TempFiles(unittest.TestCase):
    def test_pasted_text_is_on_disk_for_the_client_and_gone_afterwards(self):
        class Client:
            def send(self, line, timeout):
                self.path = line.split(" ", 1)[1]
                self.read = pathlib.Path(self.path).read_text()
                return "ok"

        c = Client()
        mcp.tool_paste(c, {"text": "one\ntwo"})
        self.assertEqual(c.read, "one\ntwo")
        self.assertFalse(os.path.exists(c.path))

    def test_a_screenshot_goes_to_a_file_only_this_user_can_open(self):
        class Client:
            def send(self, line, timeout):
                self.path = line.split(" ", 1)[1]
                self.mode = os.stat(self.path).st_mode & 0o777
                return "ok"

        c = Client()
        mcp.tool_screenshot(c, {"inline": False})
        os.unlink(c.path)
        self.assertEqual(c.mode, 0o600)


class Pid(unittest.TestCase):
    def test_the_pid_is_the_kernels_and_not_what_the_client_says(self):
        with tempfile.TemporaryDirectory() as d, socket.socket(socket.AF_UNIX) as server:
            path = os.path.join(d, "devctl.sock")
            server.bind(path)
            server.listen()
            # Nothing answers `info` here, so a pid read from it would time out.
            self.assertEqual(mcp.Cordial(path).pid(), os.getpid())


if __name__ == "__main__":
    unittest.main()
