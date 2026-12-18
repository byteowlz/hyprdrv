"""Synthetic tests without downloads. Run python3 -B scripts/kinglet/test_gate.py."""

import http.client
import json
import os
import signal
import sys
import threading
import unittest

import gate


class Tests(unittest.TestCase):
    def test_role_rendering_and_bounds(self):
        goal, app, labels = gate.validate({
            "goal": "open Inbox",
            "labels": ["AXLink Inbox", "AXTab Drafts", "Sent"],
            "app": "Mail",
        })
        self.assertEqual(goal, "open Inbox")
        self.assertEqual([gate.element(label, app) for label in labels], [
            "On screen: Inbox [Mail] (link)",
            "On screen: Drafts [Mail] (tab)",
            "On screen: Sent [Mail]",
        ])
        for bad in [
            {"goal": ""}, {"goal": "what\nnow"}, {"goal": "x" * 513},
            {"labels": ["ü" * 129]}, {"labels": ["x"] * 257},
            {"labels": []}, {"labels": [None]}, {"app": 1}, {"token": "ignored"},
        ]:
            with self.subTest(field=next(iter(bad))), self.assertRaises(ValueError):
                gate.validate({"goal": goal, "labels": labels, **bad})

    def test_duplicate_fields_rejected(self):
        with self.assertRaises(ValueError):
            gate.unique_fields([("labels", ["Inbox"]), ("labels", ["Drafts"])])

    def test_wait_threshold_and_order(self):
        self.assertTrue(gate.shortlist([0.0], gate.THETA)["ready"])
        self.assertFalse(gate.shortlist([0.0], gate.THETA + 1)["ready"])
        self.assertEqual(gate.shortlist([1, 2, 1], 0)["indices"], [1, 0, 2])
        self.assertEqual(gate.shortlist(range(18), 4)["indices"], list(range(17, 1, -1)))
        for scores in [[], [float("inf")], [float("nan")]]:
            with self.assertRaises(ValueError):
                gate.shortlist(scores, 0.0)

    def test_bounded_action_replies(self):
        for index, probability in [(-1, .9), (2, .5), (True, 1), (None, float("nan")), (0, 1.1)]:
            with self.assertRaises(ValueError):
                gate.checked_choice({"index": index, "probability": probability}, 2)
        wait = {"index": None, "probability": 0.8}
        self.assertEqual(gate.checked_choice(wait, 2), wait)
        with self.assertRaises(ValueError):
            gate.validate({"goal": "open", "labels": ["x"] * 17}, limit=16)

    def test_launch_scopes_port_and_returns_child_exit_code(self):
        script = """
import os, http.client, sys
port = int(os.environ["HYPRDRV_KINGLET_PORT"])
assert port == int(sys.argv[1])
assert os.environ["HYPRDRV_KINGLET_ACTION"] == "0"
client = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
client.request("GET", "/health")
assert client.getresponse().status == 200
sys.exit(7)
"""
        with gate.Server((gate.HOST, 0), gate.Handler) as server:
            server.gate = type("Fake", (), {"last_use": 0})()
            command = [sys.executable, "-c", script, str(server.server_port)]
            self.assertEqual(gate.launch(server, command, os.environ.copy()), 7)

    def test_interrupt_stops_foreground_child(self):
        # Deliver Ctrl+C in this launcher only, with a temporary child.
        with gate.Server((gate.HOST, 0), gate.Handler) as server:
            server.gate = type("Fake", (), {"last_use": 0})()
            server.handle_request = lambda: signal.raise_signal(signal.SIGINT)
            command = [sys.executable, "-c", "import time; time.sleep(3)"]
            self.assertEqual(gate.launch(server, command, os.environ.copy()), 130)

    def test_local_requests_only(self):
        class Fake:
            last_use = 0
            calls = 0

            def rank(self, goal, app, labels):
                self.calls += 1
                return gate.shortlist([2, 3], 10)

        data = json.dumps({"goal": "open", "labels": ["Inbox", "Invoices"]})
        with gate.Server((gate.HOST, 0), gate.Handler) as server:
            server.gate = Fake()
            thread = threading.Thread(target=server.serve_forever)
            thread.start()
            try:
                for headers, status in [
                    ({"Origin": "https://example.org"}, 400),
                    ({"Host": "example.org"}, 400),
                    ({"Content-Type": "text/plain"}, 400),
                    ({"Content-Length": str(gate.LIMIT + 1)}, 400),
                    ({}, 200),
                ]:
                    client = http.client.HTTPConnection(gate.HOST, server.server_port, timeout=2)
                    try:
                        headers = {"Content-Type": "application/json", **headers}
                        client.request("POST", "/rank", data, headers)
                        response = client.getresponse()
                        self.assertEqual(response.status, status)
                        expected = {} if status == 400 else gate.shortlist([2, 3], 10)
                        self.assertEqual(json.loads(response.read()), expected)
                    finally:
                        client.close()
                self.assertEqual(server.gate.calls, 1)
                class Action:
                    def choose(self, goal, app, labels):
                        return {"index": 1, "probability": .95}

                for model, code in [(None, 503), (Action(), 200)]:
                    server.action = model
                    client = http.client.HTTPConnection(gate.HOST, server.server_port, timeout=2)
                    try:
                        client.request("POST", "/choose", data, {"Content-Type": "application/json"})
                        response = client.getresponse()
                        self.assertEqual(response.status, code)
                        if model:
                            self.assertEqual(json.loads(response.read()), {"index": 1, "probability": .95})
                    finally:
                        client.close()
            finally:
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    unittest.main()
