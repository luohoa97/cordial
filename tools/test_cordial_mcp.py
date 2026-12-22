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
