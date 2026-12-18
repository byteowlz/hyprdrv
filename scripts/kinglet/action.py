"""Opt-in local Kinglet action classifier. No execution or desktop access.

The base supplies Transformers model code. Verify it and the tensors before
loading the pinned OpenDive implementation. Liquid's LFM Open License v1.0
applies to the base and action adapter. No weights are bundled here.
"""

from contextlib import redirect_stdout
import hashlib
import io
import math
import os
from pathlib import Path

from gate import KINGLET, ROLES


BASE = "LiquidAI/d1-2B", "8d1a2371d74692795ed438fef5c425f2978c80f0"
BASE_DIGEST = "4eda534578834e4a3f82daad1e6ae4704a1a1176a0390bb50373ac11a2c5ce96"
ACTION_DIGEST = "bae7e24d5f78c51c05f6f05e936d8cbcdd12cd4a71dd4a80cdd210f10e0c377b"
MIN_PROBABILITY = 0.85


def _snapshot(repo, revision, subdir, expected, fetch):
    """SHA-256 over sorted (relative name, NUL, binary SHA-256) records."""
    if not fetch:
        os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ["HF_HUB_DISABLE_TELEMETRY"] = "1"
    from huggingface_hub import constants, snapshot_download

    if not fetch and not constants.HF_HUB_OFFLINE:
        raise RuntimeError("Start a fresh offline process after installation.")
    suffixes = (".py", ".json", ".jinja", ".safetensors")
    root = Path(snapshot_download(
        repo, revision=revision, token=False, local_files_only=not fetch,
        # The offline OpenDive loader asks for the complete base snapshot.
        allow_patterns=["action/*"] if subdir else None,
    ))
    digest = hashlib.sha256()
    for file in sorted((root / subdir).iterdir()):
        if file.suffix in {".pt", ".bin", ".pkl", ".pth"}:
            raise ValueError(f"Unexpected serialized weights for {repo}.")
        if file.suffix not in suffixes:
            continue
        digest.update(file.relative_to(root).as_posix().encode() + b"\x00")
        with file.open("rb") as source:
            content = hashlib.sha256()
            for chunk in iter(lambda: source.read(1024 * 1024), b""):
                content.update(chunk)
            digest.update(content.digest())
    if digest.hexdigest() != expected:
        raise ValueError(f"Unverified or incomplete {repo} snapshot.")
    return root / subdir


def _assets(fetch):
    _snapshot(*BASE, "", BASE_DIGEST, fetch)
    return _snapshot(*KINGLET, "action", ACTION_DIGEST, fetch)


def install():
    _assets(fetch=True)


def decision(row, count):
    """Use the raw winner. Never force a choice after wait, handoff or none."""
    choice = row["choice"]
    p = row["best_cand_score"]
    if (choice == row["best_cand"] and choice in {str(i) for i in range(count)}
            and type(p) in (float, int) and math.isfinite(p) and MIN_PROBABILITY <= p <= 1.0):
        return {"index": int(choice), "probability": p}
    return {"index": None, "probability": 0.0}


class ActionModel:
    def __init__(self):
        folder = _assets(fetch=False)
        import torch
        from fastcu.live.brain import D1Which
        from fastcu.models.d1_2b import D1TwoBPicker

        if not torch.backends.mps.is_available():
            raise RuntimeError("Kinglet action inference requires Apple Metal.")
        # OpenDive loads the same pinned D1 revision, then strictly checks all
        # LoRA tensors. This uses only its model layer, never its app or driver.
        base = D1TwoBPicker(device="mps")
        if (base.repo, base.revision) != BASE:
            raise RuntimeError("The OpenDive loader requires a different D1 revision.")
        # Transformers prints model-source paths when generating docstrings.
        with redirect_stdout(io.StringIO()):
            self.model = D1Which(path=str(folder), device="mps").load()
            self.model.warm_up()

    def choose(self, goal, app, labels):
        from fastcu.schema import Candidate, Context

        if not 1 <= len(labels) <= 16:
            raise ValueError
        candidates = []
        names = set()
        for index, label in enumerate(labels):
            role, _, text = label.partition(" ")
            name = " ".join(text.casefold().split())
            if role not in ROLES or not name or name in names:
                raise ValueError
            names.add(name)
            candidates.append(Candidate(id=str(index), kind="element", text=text,
                                        app=app, detail=ROLES[role]))
        context = Context(id="shortlist", front_app=app, candidates=candidates)
        row = self.model.score(context, goal, None)
        return decision(row, len(labels))
