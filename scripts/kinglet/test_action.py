"""Model-free tests for the optional action adapter. No network or host access."""

import hashlib
import math
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import action


class Tests(unittest.TestCase):
    def test_only_a_strong_raw_winner_can_select(self):
        row = dict(choice="1", best_cand="1", best_cand_score=0.85)
        self.assertEqual(action.decision(row, 2), {"index": 1, "probability": 0.85})
        null = {"index": None, "probability": 0.0}
        for score in [0.8499, 1.001, True, None, math.nan, math.inf, "1"]:
            self.assertEqual(action.decision({**row, "best_cand_score": score}, 2), null)
        for choice in ["0", "@not_yet", "@handoff", "@none"]:
            self.assertEqual(action.decision({**row, "choice": choice}, 2), null)
        self.assertEqual(action.decision(row, 1), null)

    def test_screen_order_role_and_ambiguity(self):
        model = action.ActionModel.__new__(action.ActionModel)
        model.model = Mock()
        model.model.score.return_value = dict(choice="0", best_cand="0", best_cand_score=0.92)
        schema = SimpleNamespace(Candidate=SimpleNamespace, Context=SimpleNamespace)
        with patch.dict(sys.modules, {"fastcu.schema": schema}):
            for labels in [[], ["AXLink Mail"] * 17, ["AXLink"], ["AXImage Info"],
                           ["AXLink Drafts", "AXButton  drafts"]]:
                with self.assertRaises(ValueError):
                    model.choose("show drafts", "Mail", labels)
            model.model.score.assert_not_called()
            self.assertEqual(model.choose("open inbox", "Mail", ["AXTab Inbox", "AXLink Drafts"]),
                             {"index": 0, "probability": 0.92})
            context, goal, shortlist = model.model.score.call_args.args
            self.assertEqual((goal, shortlist), ("open inbox", None))
            self.assertEqual([(c.id, c.text, c.app, c.detail) for c in context.candidates],
                             [("0", "Inbox", "Mail", "tab"), ("1", "Drafts", "Mail", "link")])

    def test_offline_snapshot_rejects_modified_source_and_extra_weights(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ):
            hub = SimpleNamespace(constants=SimpleNamespace(HF_HUB_OFFLINE=True),
                                  snapshot_download=Mock(return_value=tmp))
            with patch.dict(sys.modules, {"huggingface_hub": hub}):
                file = Path(tmp, "model.py")
                file.write_bytes(b"pass")
                expected = hashlib.sha256(b"model.py\0" + hashlib.sha256(b"pass").digest()).hexdigest()
                args = ("test", "pinned", "", expected, False)
                self.assertEqual(action._snapshot(*args), Path(tmp))
                self.assertTrue(hub.snapshot_download.call_args.kwargs["local_files_only"])
                file.write_bytes(b"changed")
                with self.assertRaises(ValueError):
                    action._snapshot(*args)
                file.write_bytes(b"pass")
                Path(tmp, "extra.bin").touch()
                with self.assertRaises(ValueError):
                    action._snapshot(*args)
                hub.constants.HF_HUB_OFFLINE = False
                with self.assertRaises(RuntimeError):
                    action._snapshot(*args)


if __name__ == "__main__":
    unittest.main()
