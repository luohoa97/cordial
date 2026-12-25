"""Unit tests for what traffic_recorder.py writes down, with no network or mitmproxy needed."""

import argparse
import io
import json
import os
import random
import string
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest import mock

import traffic_recorder as tr


class Redaction(unittest.TestCase):
    def test_no_planted_secret_reaches_the_output(self):
        self.assertEqual(tr.self_check(), [])

    def test_the_self_check_notices_each_part_of_the_redaction_missing(self):
        for part, broken in (
                ("readable", lambda text, limit=40: text),
                ("shape", lambda value, depth=0: value),
                ("body", lambda message: message.get_content().decode()),
                ("headers", lambda message: message.headers.items()),
                ("path_of", lambda path: path),
                ("signed_in", lambda flow: False)):
            with self.subTest(part), mock.patch.object(tr, part, broken):
                self.assertTrue(tr.self_check())

    def test_names_somebody_chose_are_kept(self):
        for name in ("password", "ctype", "GuestData", "RBXEventTrackerV2", "rbx-ip2", "_px3", ".ROBLOSECURITY",
                     "hybrid-return-token", "credentialsValue", "x-csrf-token", "v2", ""):
            self.assertEqual(tr.readable(name), name)

    def test_random_tokens_are_not_taken_for_names(self):
        pick = random.Random(1).choice
        tokens = ["".join(pick(string.ascii_letters + string.digits + "-_") for _ in range(32)) for _ in range(2000)]
        self.assertLess(sum(tr.readable(token) == token for token in tokens), 10)


class SignedIn(unittest.TestCase):
    def flow(self, sent, given):
        request, response = (argparse.Namespace(headers=tr.FakeHeaders(pairs)) for pairs in (sent, given))
        return argparse.Namespace(request=request, response=response)

    def test_a_session_cookie_either_way_counts_and_an_emptied_one_does_not(self):
        full, empty = f"{tr.SESSION_COOKIE}=x", f"{tr.SESSION_COOKIE}=; Max-Age=0"
        self.assertTrue(tr.signed_in(self.flow([("Cookie", f"a=b; {full}")], [])))
        self.assertTrue(tr.signed_in(self.flow([], [("Set-Cookie", f"{full}; path=/")])))
        self.assertFalse(tr.signed_in(self.flow([("Cookie", "a=b")], [("Set-Cookie", empty)])))

    def test_it_is_written_down_even_before_the_recording_begins(self):
        with tempfile.TemporaryDirectory() as folder:
            recorder = tr.Recorder(f"{folder}/out", f"{folder}/begun")
            recorder.write({"kind": "tls"})
            recorder.write({"kind": "signed in"})
            recorder.out.close()
            with open(f"{folder}/out") as out:
                self.assertEqual(out.read(), '{"kind": "signed in"}\n')


class Record(unittest.TestCase):
    def refusal(self, label="x"):
        with mock.patch.object(tr.subprocess, "Popen", side_effect=AssertionError("started something")), \
                self.assertRaises(SystemExit) as caught:
            tr.record(argparse.Namespace(label=label, client="cordial"))
        return str(caught.exception)

    def test_a_label_cannot_leave_the_recordings_folder(self):
        for label in ("../x", "/x", "", ".x", "a b"):
            self.assertIn("label", self.refusal(label))

    def test_nothing_is_recorded_when_the_self_check_fails(self):
        with mock.patch.object(tr, "self_check", return_value=["leak"]):
            self.assertIn("nothing is recorded", self.refusal())

    def test_a_missing_program_is_named_with_its_package(self):
        with mock.patch.object(tr.shutil, "which", return_value=None):
            self.assertIn("mitmdump is not installed (package: mitmproxy)", self.refusal())

    def test_addresses_the_engine_refused_the_certificate_for_are_named_without_their_query(self):
        with tempfile.TemporaryDirectory() as profile:
            os.makedirs(f"{profile}/data/files/appData/logs")
            with open(f"{profile}/data/files/appData/logs/2.1_x_Player_y_last.log", "w") as log:
                log.write('a HttpError: TlsVerificationFail url:{ "https://apis.roblox.com/v1/login?ticket=abc" } ip\n'
                          'b HttpError: ConnectFail url:{ "https://other.roblox.com/" } ip\n')
            self.assertEqual(tr.refused_by_engine(profile), ["apis.roblox.com/v1/login"])
            with open(f"{profile}/data/files/appData/logs/2.1_x_Player_y_last.log", "w") as log:
                log.write("a healthy launch\n")
            self.assertEqual(tr.refused_by_engine(profile), [])


class Compare(unittest.TestCase):
    def test_it_names_the_header_that_differs_and_the_request_only_one_made(self):
        def request(path, agent, *extra):
            return {"kind": "request", "method": "GET", "host": "h", "path": path, "query": [], "http": "HTTP/2.0",
                    "request": [["User-Agent", agent], *extra], "body": None, "status": 200}

        with tempfile.TemporaryDirectory() as folder, mock.patch.object(tr, "CACHE", folder):
            for label, lines in (("a", [request("/", "one", ["Accept", "x"]), request("/only", "one")]),
                                 ("b", [request("/", "two", ["Accept", "y"])])):
                with open(f"{folder}/{label}.jsonl", "w") as out:
                    out.writelines(json.dumps(line) + "\n" for line in lines)
            shown = io.StringIO()
            with redirect_stdout(shown):
                tr.compare(argparse.Namespace(first="a", second="b", page=False))
        self.assertIn("differs GET h /\n      accept: x | y\n", shown.getvalue())
        self.assertIn("only in a GET h /only", shown.getvalue())


if __name__ == "__main__":
    unittest.main()
